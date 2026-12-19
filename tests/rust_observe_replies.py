"""Count application replies read by one isolated regression client.

The game fixtures also connect to old SQLite reference servers. Accept frames
only from loopback endpoints of the exact Rust build started in this process.
Never save request or reply bodies, player identifiers, ports or credentials.
"""
from collections import Counter
from contextlib import contextmanager
from hashlib import file_digest
import json
from pathlib import Path
import runpy
import subprocess
import sys
from threading import Lock
from unittest.mock import patch


def digest(path):
    with path.open('rb') as stream:
        return file_digest(stream, "sha256").digest()


def endpoints(command, binary):
    if not isinstance(command, (tuple, list)) or not command or "--game" not in command:
        return set()
    path = Path(command[0])
    if path.name != binary.name or (path.resolve() != binary and digest(path) != digest(binary)):
        return set()
    ports = set()
    for flag, value in zip(command, command[1:]):
        if flag in ("--game", "--tls-listen"):
            host, _, port = str(value).rpartition(":")
            if host == "127.0.0.1" and port.isdigit():
                ports.add(int(port))
    return ports


@contextmanager
def observe(binary, wire, ids, pb):
    import tls_game_stream
    names = {value: name for name, value in vars(ids).items() if name.endswith(("Rsp", "Notice"))}
    running = []
    bridges = set()
    counts = Counter()
    lock = Lock()
    original_read = wire._receive
    original_bridge = tls_game_stream.game_stream

    class FixtureProcess(subprocess.Popen):
        def __init__(self, args, *a, **kw):
            ports = endpoints(args, binary)
            super().__init__(args, *a, **kw)
            if ports:
                running.append((self, ports))

    def direct(stream):
        raw = getattr(stream, "raw", stream)
        try:
            host, port = getattr(raw, "_sock", raw).getpeername()[:2]
        except (AttributeError, OSError, ValueError):
            return False
        return host == "127.0.0.1" and any(port in ports and proc.returncode is None
                                         for proc, ports in running)

    @contextmanager
    def bridge(secured):
        # The compatibility client reads through a local socket pair. Check the
        # real TLS peer before accepting its inner endpoint.
        with original_bridge(secured) as stream:
            if direct(secured):
                bridges.add(stream)
            try:
                yield stream
            finally:
                bridges.discard(stream)

    def read(stream, reader):
        head, data = original_read(stream, reader)
        name = names.get(head.msg_id)
        if name and (stream in bridges or direct(stream)):
            message = getattr(pb, name).FromString(data)
            status = message.status if name.endswith("Rsp") else None
            with lock:
                counts[(head.msg_id, name, status)] += 1
        return head, data

    with patch.object(subprocess, "Popen", FixtureProcess), patch.object(wire, "_receive", read), \
         patch.object(tls_game_stream, "game_stream", bridge):
        yield counts


def main():
    out = Path(sys.argv[1])
    sys.argv = sys.argv[2:]
    script = Path(sys.argv[0]).resolve(strict=True)
    if script.parent != Path(__file__).resolve().parent or not script.name.startswith("rust_"):
        raise ValueError("Expected a local Rust fixture")
    binary = Path(sys.argv[2]).resolve(strict=True)
    legacy = Path(sys.argv[sys.argv.index("--legacy") + 1]).resolve(strict=True)
    import archive_roundtrip
    archive_roundtrip.of_rebuild.load_legacy(legacy)
    import local_game_wire
    from network.msg_id import MsgId
    from proto import net_pb2

    with observe(binary, local_game_wire, MsgId, net_pb2) as counts:
        runpy.run_path(str(script), run_name="__main__")
    rows = [dict(id=number, name=name, status=code, frames=count)
            for (number, name, code), count in sorted(counts.items())]
    out.write_text(json.dumps(rows), encoding="utf-8")


if __name__ == "__main__":
    main()
