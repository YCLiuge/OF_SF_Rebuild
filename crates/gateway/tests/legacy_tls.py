"""Run the original native player-gateway suite against the external Rust binary.

Use the hydrated realm's bundled Python. All account data and certs are temporary.
The forwarding tap captures the real first frame received by the gameplay backend
so the original suite can compare the full frame including its sanitized fields.
"""
import argparse
import contextlib
from pathlib import Path
import select
import socket
import socketserver
import subprocess
import sys
import tempfile
import threading
from queue import Queue
from unittest.mock import patch


def exact(sock, n):
    data = bytearray()
    while len(data) < n:
        chunk = sock.recv(n - len(data))
        if not chunk:
            raise EOFError
        data.extend(chunk)
    return bytes(data)


def run(binary, server, rebuilt=False, build_dir=None):
    platform = "win64" if sys.platform == "win32" else "linux-x86_64"
    sys.path[:0] = [str(server / p) for p in ("app", "app/upstream", "vendor/common",
                                               f"vendor/{platform}", "tests")]
    import test_native_player_gateway as suite

    @contextlib.contextmanager
    def gateway(http_port, game_port, certs, observed, state):
        class InspectLogin(socketserver.BaseRequestHandler):
            def handle(self):
                with socket.create_connection(("127.0.0.1", game_port), timeout=8) as backend:
                    client = self.request
                    client.settimeout(8)
                    prefix = exact(client, 2)
                    head = exact(client, int.from_bytes(prefix, "big"))
                    length = suite.pb.PacketHead.FromString(head).body_len
                    frame = prefix + head + exact(client, length)
                    observed.append(frame)
                    backend.sendall(frame)
                    while True:
                        ready, _, _ = select.select([client, backend], [], [], 20)
                        if not ready:
                            return
                        for source in ready:
                            data = source.recv(65536)
                            if not data:
                                return
                            if source is client:
                                observed.append(data)
                                backend.sendall(data)
                            else:
                                client.sendall(data)

        with socketserver.ThreadingTCPServer(("127.0.0.1", 0), InspectLogin) as tap:
            tap.daemon_threads = True
            worker = threading.Thread(target=tap.serve_forever)
            worker.start()
            try:
                args = [str(binary), "--listen", "127.0.0.1:0",
                        "--game", f"127.0.0.1:{tap.server_address[1]}",
                        "--http", f"127.0.0.1:{http_port}", "--state", str(state),
                        "--cert", str(certs / "server.pem"), "--key", str(certs / "server.key")]
                with subprocess.Popen(args, stdout=subprocess.PIPE, text=True) as proc:
                    try:
                        first = Queue()
                        threading.Thread(target=lambda: first.put(proc.stdout.readline()), daemon=True).start()
                        line = first.get(timeout=15).strip()
                        if not line.startswith("Gateway listening on 127.0.0.1:"):
                            raise RuntimeError(f"Gateway failed to start: {line}")
                        yield int(line.rpartition(":")[2])
                    finally:
                        proc.terminate()
                        proc.wait(timeout=10)
            finally:
                tap.shutdown()
                worker.join()

    with tempfile.TemporaryDirectory(prefix="of-rebuild-tls-") as tmp:
        root = Path(tmp)
        certs = suite.certificates(root)
        if not certs:
            raise RuntimeError("OpenSSL is required to generate the temporary test CA")
        if rebuilt:
            # The embedded runtime's isolated search path excludes sibling scripts.
            sys.path.insert(0, str(Path(__file__).parent))
            from rebuilt_network import exercise
            exercise(root, certs, server, build_dir or binary.parent, gateway)
        else:
            with patch.object(suite, "gateway", gateway):
                suite.run(root, server / "resources", certs)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--server", type=Path, required=True)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--rebuilt", action="store_true",
                        help="Exercise the shared-input supervisor and PostgreSQL preferences over TLS")
    parser.add_argument("--build-dir", type=Path, help="Rebuilt DLL/SO directory, defaults to the gateway's directory")
    args = parser.parse_args()
    run(args.binary.resolve(strict=True), args.server.resolve(strict=True), args.rebuilt,
        args.build_dir.resolve(strict=True) if args.build_dir else None)
