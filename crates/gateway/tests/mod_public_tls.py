"""Check the standalone TLS gateway against isolated native and Mod origins."""

import argparse
from contextlib import closing, contextmanager, ExitStack
from hashlib import sha256
from http.client import HTTPResponse, HTTPConnection
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
from queue import Queue
import socket
from socketserver import BaseRequestHandler, ThreadingTCPServer
import sqlite3
import ssl
import struct
import subprocess
import sys
from tempfile import TemporaryDirectory
from threading import Thread
import uuid


PROTOCOL = "ofsf.mod.player.v1"
MANIFEST = "/mod/v1/realms/fixture/channels/stable/current"


def address(server):
    return f"127.0.0.1:{server.server_address[1]}"


@contextmanager
def running(args, prefix, env=None):
    with subprocess.Popen(args, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                          text=True, encoding="utf-8", errors="replace") as process:
        lines = Queue()

        def gather():
            for line in process.stdout:
                lines.put(line.strip())

        Thread(target=gather, daemon=True).start()
        try:
            while True:
                line = lines.get(timeout=15)
                if line.startswith(prefix):
                    break
            yield int(line.rpartition(":")[2])
        finally:
            if process.poll() is None:
                process.terminate()
            process.wait(timeout=10)


@contextmanager
def serving(backend):
    with backend:
        worker = Thread(target=backend.serve_forever, daemon=True)
        worker.start()
        try:
            yield backend
        finally:
            backend.shutdown()
            worker.join()


def certificate(openssl, folder):
    key, cert = folder / "server.key", folder / "server.pem"
    cfg = folder / "openssl.cnf"
    cfg.write_text("[req]\ndistinguished_name=dn\n[dn]\n", encoding="ascii")
    subprocess.run([openssl, "req", "-config", cfg, "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
                    "-subj", "/CN=localhost", "-addext", "subjectAltName=DNS:localhost",
                    "-keyout", key, "-out", cert], check=True, capture_output=True)
    return key, cert, ssl.create_default_context(cafile=cert)


def publish(root, payload):
    digest = sha256(payload).hexdigest()
    objects = root / "objects"
    channel = root / "manifests/fixture/stable"
    channel.mkdir(parents=True)
    objects.mkdir()
    (objects / digest).write_bytes(payload)
    doc = json.dumps({"schema": 1, "realm": "fixture", "channel": "stable", "sequence": 1,
                      "release_id": "fixture", "host_abi": "fixture", "issued_at": 1, "expires_at": 2147483647,
                      "objects": [{"sha256": digest, "size": len(payload), "type": "data", "path": "payload"}]}).encode()
    (channel / "current.json").write_bytes(doc)
    (channel / "current.sig").write_text("ab" * 64, encoding="ascii")
    return doc, digest


def verify(gateway, mod_service, openssl, root, legacy=None):
    key, cert, context = certificate(openssl, root)
    with closing(sqlite3.connect(root / "identity.sqlite3")) as db, db:
        db.execute("CREATE TABLE realm_gateway_key(id INTEGER PRIMARY KEY, key BLOB NOT NULL)")
        db.execute("INSERT INTO realm_gateway_key VALUES(1, zeroblob(32))")
    payload = b"actual Rust byte range"
    publish_dir = root / "publication"
    doc, digest = publish(publish_dir, payload)
    asset = f"/mod/v1/objects/{digest}"
    content_headers = []

    class HttpOrigin(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_HEAD(self):
            self.do_GET()

        def do_GET(self):
            if self.path.startswith("/mod/"):
                content_headers.append(dict(self.headers))
                conn = HTTPConnection(content, timeout=4)
                try:
                    conn.request(self.command, self.path, headers=dict(self.headers))
                    reply = conn.getresponse()
                    self.send_response(reply.status)
                    for name, value in reply.getheaders():
                        self.send_header(name, value)
                    self.end_headers()
                    self.wfile.write(reply.read())
                finally:
                    conn.close()
            else:
                reply = b"native routes work"
                self.send_response(200)
                self.send_header("Content-Length", str(len(reply)))
                self.end_headers()
                self.wfile.write(reply)

    ticket = b"oft_" + b"a" * 43
    body = b"\x1a" + bytes([len(ticket)]) + ticket
    packet = b"\x08\x07\x10\xe9\x07\x20" + bytes([len(body)])
    frame = struct.pack(">H", len(packet)) + packet + body

    class GameOrigin(BaseRequestHandler):
        def handle(self):
            self.request.settimeout(3)
            with self.request.makefile("rb") as incoming:
                assert incoming.read(len(frame)) == frame
                assert incoming.read(4) == b"next"
            self.request.sendall(b"game-ok")

    env = os.environ.copy()
    env.update(OFSF_MOD_PIPE=rf"\\.\pipe\ofsf-proxy-test-{uuid.uuid4().hex}", OFSF_MOD_REALM="fixture",
               OFSF_MOD_MODULE="fixture", OFSF_MOD_GAME_SID="S-1-5-18")
    with ExitStack() as services:
        content_port = services.enter_context(running(
            [mod_service, "content", "--release-root", publish_dir, "--listen", "off", "--http-listen", "127.0.0.1:0"],
            "of-mod-service content HTTP listening "))
        content = f"127.0.0.1:{content_port}"
        realtime_port = services.enter_context(running(
            [mod_service, "realtime", "--listen", "127.0.0.1:0", "--ws-listen", "127.0.0.1:0"],
            "of-mod-service managed player WebSocket listening ", env))
        realtime = f"127.0.0.1:{realtime_port}"
        http = services.enter_context(serving(ThreadingHTTPServer(("127.0.0.1", 0), HttpOrigin)))
        game = services.enter_context(serving(ThreadingTCPServer(("127.0.0.1", 0), GameOrigin)))
        env.update(OFSF_MOD_PUBLIC_CONTENT_TARGET=address(http), OFSF_MOD_PUBLIC_REALTIME_TARGET=realtime)
        # Give the native account route an independent address from the content proxy.
        account = services.enter_context(serving(ThreadingHTTPServer(("127.0.0.1", 0), HttpOrigin)))
        command = [gateway, "--state", root, "--cert", cert, "--key", key, "--http", address(account),
                   "--game", address(game), "--listen", "127.0.0.1:0", "--max-connections", "4"]
        prefix = "Gateway listening on "
        if legacy:
            ingress, source, dependencies = legacy
            ingress_port = services.enter_context(running([ingress, "--listen", "127.0.0.1:0"],
                                                          "Mod ingress listening on ", env))
            env["OFSF_MOD_PUBLIC_INGRESS"] = f"127.0.0.1:{ingress_port}"
            mod = Path(__file__).resolve().parents[3] / "compat/mod-ingress"
            sys.path.insert(0, str(mod))
            from stage_player_gateway import stage
            (root / "player_gateway.py").write_bytes(stage(source.read_bytes()))
            for filename in ("player_gateway_mod.py",):
                (root / filename).write_bytes((mod / filename).read_bytes())
            boot = root / "test_python_gateway.py"
            boot.write_text('''import asyncio, sys
from pathlib import Path
base, host, game, cert, key = sys.argv[1:]
paths = ("app", "app/upstream", "vendor/common", "vendor/win64")
sys.path[1:1] = [str(Path(base) / folder) for folder in paths]
from player_gateway import Gate, listen, tls
async def main():
    gate = Gate(int(host), int(game), 4, bytes(32))
    async with await listen(gate, "127.0.0.1", 0, tls(cert, key)) as server:
        print(f"Gateway listening on 127.0.0.1:{server.sockets[0].getsockname()[1]}", flush=True)
        await server.serve_forever()
asyncio.run(main())
''', encoding="utf-8")
            command = [sys.executable, "-B", boot, dependencies, account.server_address[1], game.server_address[1], cert, key]
            command = list(map(str, command))
        port = services.enter_context(running(command, prefix, env))

        def tls():
            return context.wrap_socket(socket.create_connection(("127.0.0.1", port), timeout=4), server_hostname="localhost")

        def request(path, method="GET", fields=None, account=False):
            with tls() as sock:
                if account:
                    sock.sendall(b"OF-SF/1 ACCOUNT\n")
                head = f"{method} {path} HTTP/1.1\r\nHost: localhost\r\n"
                for name, value in (fields or {}).items():
                    head += f"{name}: {value}\r\n"
                sock.sendall((head + "\r\n").encode())
                reply = HTTPResponse(sock, method=method)
                reply.begin()
                return reply.status, reply.headers, reply.read()

        status, headers, body = request(MANIFEST, fields={"Authorization": "Bearer fixture", "Cookie": "fixture=ignored"})
        assert status == 200 and body == doc and headers["X-OF-Signature"] == "ab" * 64
        assert not {"authorization", "cookie"}.intersection(name.lower() for name in content_headers[-1])
        assert request(MANIFEST, fields={"If-None-Match": headers["ETag"]})[0] == 304
        partial, fields, part = request(asset, fields={"Range": "bytes=2-6", "If-Range": f'"{digest}"'})
        assert partial == 206 and part == payload[2:7] and fields["Content-Range"] == f"bytes 2-6/{len(payload)}"
        status, fields, body = request(asset, "HEAD")
        assert status == 200 and not body and int(fields["Content-Length"]) == len(payload)
        assert request(asset, fields={"Range": "bytes=999-"})[0] == 416
        observed = len(content_headers)
        for path in ("/admin/v1/health", "/mod/v1/realms/../channels/stable/current", MANIFEST + "?other",
                     asset.replace(digest, digest.upper()), "/mod/v1/session/other"):
            assert request(path)[0] == 404
        assert request(MANIFEST, "POST")[0] == 404
        assert request(MANIFEST, fields={"Content-Length": "1"})[0] == 400
        assert len(content_headers) == observed

        upgrade = (f"GET /mod/v1/session HTTP/1.1\r\nHost: localhost\r\nConnection: Upgrade\r\n"
                   f"Upgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Protocol: {PROTOCOL}\r\n"
                   "Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n")
        with tls() as sock:
            sock.sendall((upgrade + "Origin: https://localhost\r\n\r\n").encode())
            reply = HTTPResponse(sock)
            reply.begin()
            assert reply.status == 400

        with ExitStack() as downloads:
            for _ in range(32):
                pending = downloads.enter_context(tls())
                pending.sendall(f"GET {MANIFEST} HTTP/1.1\r\n".encode())
            assert request(MANIFEST)[0] == 429
            with tls() as sock, sock.makefile("rb") as wire:
                # Pipeline a masked ping in the same record as the request head.
                sock.sendall((upgrade + "Cookie: fixture=ignored\r\n\r\n").encode() + b"\x89\x81abcd\x0e")
                assert wire.readline().startswith(b"HTTP/1.1 101 ")
                response_headers = bytearray()
                while header := wire.readline():
                    if header == b"\r\n":
                        break
                    response_headers.extend(header)
                assert b"Sec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=" in response_headers
                assert wire.read(3) == b"\x8a\x01o"
            assert request("/local/v1/region", account=True)[0] == 200
            assert request("/of-contracts/v1/realm")[0] == 200
            with tls() as sock, sock.makefile("rb") as wire:
                sock.sendall(b"OF-SF/1 GAME\n" + frame + b"next")
                assert wire.read(7) == b"game-ok"

        invalid = dict(env, OFSF_MOD_PUBLIC_CONTENT_TARGET="192.0.2.1:19001", OFSF_MOD_PUBLIC_REALTIME_TARGET="",
                       OFSF_MOD_PUBLIC_INGRESS="")
        port = services.enter_context(running(command, prefix, invalid))
        assert request(MANIFEST)[0] == 404
        assert request("/mod/v1/session")[0] == 404
        assert request("/local/v1/region", account=True)[0] == 200
    print("PASS: Mod manifest, HEAD, Range, filters, WSS ping and isolated quota across native TLS routes.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("gateway", "mod-service", "openssl"):
        parser.add_argument("--" + name, required=True, type=Path)
    parser.add_argument("--legacy", nargs=3, type=Path, metavar=("INGRESS", "PYTHON_GATEWAY_SOURCE", "PLAYER_RUNTIME"))
    settings = parser.parse_args()
    with TemporaryDirectory(prefix="ofsf-public-mod-") as root:
        verify(settings.gateway.resolve(strict=True), settings.mod_service.resolve(strict=True),
               settings.openssl.resolve(strict=True), Path(root),
               tuple(path.resolve(strict=True) for path in settings.legacy) if settings.legacy else None)
