"""Verify the Windows ZIP from a clean extraction using a disposable OFSF_DATABASE_URL."""
import argparse
from contextlib import ExitStack, closing, contextmanager
import hashlib
import http.client
import json
import os
from pathlib import Path, PureWindowsPath
import re
import secrets
import socket
import sqlite3
import stat
import subprocess
from tempfile import TemporaryDirectory, TemporaryFile
from time import monotonic, sleep
from urllib.parse import unquote, urlsplit
from zipfile import ZipFile


PRIVATE_PEM = re.compile(rb"-----BEGIN (?:RSA |EC |OPENSSH |ENCRYPTED )?PRIVATE KEY-----\r?\n[A-Za-z0-9+/=\r\n]{64}")


def extract(archive, destination, dsn):
    needles = [dsn.encode()]
    password = unquote(urlsplit(dsn).password or "")
    if len(password) >= 12:
        needles.append(password.encode())
    overlap = max(256, *(len(item) for item in needles))
    with ZipFile(archive) as package:
        entries = {}
        folded = set()
        for entry in package.infolist():
            name = entry.filename.removesuffix("/")
            parts = name.split("/")
            if (not name or any(p in ("", ".", "..") or p.endswith((" ", ".")) or
                                any(ch in p for ch in '\\:*?"<>|') or PureWindowsPath(p).is_reserved() for p in parts)
                    or stat.S_ISLNK(entry.external_attr >> 16) or name.casefold() in folded):
                raise ValueError(f"Invalid or duplicate ZIP path: {name!r}")
            folded.add(name.casefold())
            if entry.is_dir():
                continue
            path = [p.casefold() for p in parts]
            if (set(path) & {".local", ".git", "pg-data", ".env", "pg-secret"}
                    or path[:2] == ["of_sf_rebuild", "state"] or path[:3] == ["of_sf", "overfield-server", "state"]
                    or path[-1].startswith(".env.") or path[-1].endswith((".sqlite", ".sqlite3", "-wal", "-shm", ".pfx", ".key"))):
                raise ValueError(f"Local credentials or mutable state path in release: {name}")
            entries[name] = entry
        hashes = {}
        for line in package.read(entries["SHA256SUMS"]).decode("utf-8").splitlines():
            match = re.fullmatch(r"([0-9a-f]{64})  (.+)", line)
            if match is None or match[2] in hashes:
                raise ValueError("Malformed or duplicate SHA256SUMS entry")
            hashes[match[2]] = match[1]
        if set(hashes) != set(entries) - {"SHA256SUMS"}:
            raise ValueError("SHA256SUMS does not cover exactly the shipped files")
        for name, entry in entries.items():
            target = destination.joinpath(*name.split("/"))
            target.parent.mkdir(parents=True, exist_ok=True)
            digest, tail = hashlib.sha256(), b""
            with package.open(entry) as src, target.open("xb") as dst:
                while chunk := src.read(1024 * 1024):
                    data = tail + chunk
                    if any(s in data for s in needles) or PRIVATE_PEM.search(data):
                        raise ValueError(f"Embedded test credential or PEM private key in {name}")
                    tail = data[-overlap:]
                    digest.update(chunk)
                    dst.write(chunk)
            if name in hashes and digest.hexdigest() != hashes[name]:
                raise ValueError(f"SHA256SUMS mismatch: {name}")
        return len(hashes)


# The probe runs under the extracted embedded interpreter. It imports only the
# runtime distributed under that interpreter's sibling app / vendor directories.
CLIENT = """
import json, socket, sys
from pathlib import Path
original = Path(sys.executable).resolve().parents[1]
sys.path.insert(0, str(original.parent.parent / 'OF_SF_Rebuild'))
import of_rebuild
of_rebuild.load_legacy(original)
from local_game_service import MsgId, pb
from local_game_wire import encode, receive
request = json.load(sys.stdin)
with socket.create_connection(('127.0.0.1', request['port']), timeout=12) as client:
    def call(name, packet, **fields):
        body = getattr(pb, name + 'Req')(**fields).SerializeToString()
        client.sendall(encode(getattr(MsgId, name + 'Req'), body, packet))
        for _ in range(512):
            head, raw = receive(client)
            if (head.msg_id, head.packet_id) == (getattr(MsgId, name + 'Rsp'), packet):
                reply = getattr(pb, name + 'Rsp').FromString(raw)
                assert reply.status == pb.StatusCode_OK, (name, reply.status)
                return reply
        raise AssertionError(name)
    uid = call('VerifyLoginToken', 1, login_token=request['ticket']).user_id
    assert uid and call('PlayerLogin', 2, resource_version='5000-01-01-00-00-00').player_name == request['nickname']
    assert call('PlayerMainData', 3).player_name == request['nickname']
    if request['write']:
        assert call('SetArchiveInfo', 4, key=request['key'], value=request['value']).value == request['value']
    assert call('GetArchiveInfo', 5, key=request['key']).value == request['value']
    assert call('PlayerPing', 6, client_time_ms=417).client_time_ms == 417
    print(uid)
"""


def available_ports():
    with ExitStack() as stack:
        sockets = [stack.enter_context(socket.socket()) for _ in range(2)]
        for sock in sockets:
            sock.bind(("127.0.0.1", 0))
        return tuple(sock.getsockname()[1] for sock in sockets)


def account(http_port, operation, body):
    with closing(http.client.HTTPConnection("127.0.0.1", http_port, timeout=8)) as conn:
        conn.request("POST", "/local/v1/" + operation, json.dumps(body), {"Content-Type": "application/json"})
        response = conn.getresponse()
        if response.status not in (200, 201):
            raise RuntimeError(f"Account {operation} failed with HTTP {response.status}")
        return json.load(response)


def verify(archive):
    dsn = os.environ.get("OFSF_DATABASE_URL")
    if not dsn:
        raise ValueError("Set OFSF_DATABASE_URL to a disposable PostgreSQL database")
    with TemporaryDirectory(prefix="OF portable test ") as tmp:
        root = Path(tmp) / "unpacked"
        cwd = Path(tmp) / "outside"
        root.mkdir()
        cwd.mkdir()
        count = extract(archive, root, dsn)
        runtime = root / "OverField-Server" / "runtime-win64" / "python.exe"
        rebuild = root / "OF_SF_Rebuild"
        if not (root / "OF-Server.cmd").is_file() or not runtime.is_file():
            raise ValueError("Missing portable command or embedded runtime")
        command = [str(runtime), "-I", "-B", str(rebuild / "of_rebuild.py")]
        state = rebuild / "state" / "realm"
        game_port, http_port = available_ports()
        env = {k: v for k, v in os.environ.items() if not k.upper().startswith(("OF_", "OFSF_", "PYTHON"))}
        env.update(OFSF_DATABASE_URL=dsn, OF_GAME_PORT=str(game_port), OF_HTTP_PORT=str(http_port),
                   OF_BIND="127.0.0.1", OF_GAME_HOST="127.0.0.1", OF_REGISTRATION="open", NO_PROXY="127.0.0.1,localhost")
        help_result = subprocess.run([os.environ.get("COMSPEC", "cmd.exe"), "/d", "/c", "OF-Server.cmd", "--help"],
                                     cwd=root, env=env, timeout=20, check=True, capture_output=True)
        if b"export-archive" not in help_result.stdout:
            raise ValueError("Portable OF-Server.cmd did not display the supervisor commands")
        key = "portable/" + secrets.token_hex(8)
        value = "原生设置 " + secrets.token_hex(16)
        nickname = "便携测试"

        def invoke(*args):
            subprocess.run(command + list(args), cwd=cwd, env=env, check=True, timeout=75, stdout=subprocess.DEVNULL)

        @contextmanager
        def online():
            with TemporaryFile() as log:
                proc = subprocess.Popen(command + ["start", "--storage", "postgresql"], cwd=cwd, env=env,
                                        stdout=log, stderr=subprocess.STDOUT)
                ready = False
                try:
                    deadline = monotonic() + 60
                    while not (state.parent / ".realm.active.endpoints.json").is_file():
                        if proc.poll() is not None or monotonic() > deadline:
                            log.seek(max(0, log.tell() - 4096))
                            tail = log.read().decode(errors="replace")
                            for credential in (dsn, unquote(urlsplit(dsn).password or "")):
                                if credential:
                                    tail = tail.replace(credential, "<redacted>")
                            raise RuntimeError(f"Portable server failed to start (exit {proc.poll()})\n{tail}")
                        sleep(0.05)
                    ready = True
                    invoke("health")
                    yield
                finally:
                    if proc.poll() is None:
                        try:
                            if ready:
                                invoke("stop")
                            else:
                                proc.terminate()
                            proc.wait(timeout=25)
                        finally:
                            if proc.poll() is None:
                                proc.kill()
                                proc.wait()
                    if ready and proc.returncode:
                        raise RuntimeError(f"Portable server failed to stop cleanly (exit {proc.returncode})")

        def connect(profile, write):
            ticket = account(http_port, "sessions", profile)["ticket"]
            payload = dict(port=game_port, ticket=ticket, key=key, value=value, write=write, nickname=nickname)
            completed = subprocess.run([str(runtime), "-I", "-B", "-c", CLIENT], cwd=cwd, env=env, timeout=30,
                                       input=json.dumps(payload).encode(), stdout=subprocess.PIPE, check=True)
            return int(completed.stdout.strip())

        with online():
            registered = account(http_port, "profiles", {"nickname": nickname})
            profile = {k: registered[k] for k in ("slot", "profile_key")}
            uid = connect(profile, True)
        database = (state / "game.sqlite").as_uri() + "?mode=ro"
        with closing(sqlite3.connect(database, uri=True)) as db:
            assert db.execute("SELECT ready FROM rebuild_archive WHERE id=1").fetchone() == (1,)
            assert db.execute("SELECT 1 FROM private_archive WHERE key=?", (key,)).fetchone() is None
        with online():
            assert connect(profile, False) == uid
        invoke("export-archive")
        with closing(sqlite3.connect(database, uri=True)) as db:
            assert db.execute("SELECT 1 FROM rebuild_archive").fetchone() is None
            row = db.execute("SELECT a.value FROM private_archive a JOIN private_slots s USING(player_id) "
                             "WHERE s.slot=? AND a.key=?", (profile["slot"], key)).fetchone()
            assert row == (value,)
        print(f"PASS {count} manifest hashes, private data checks, clean Windows extraction, packaged PG start, "
              "health, HTTP profile, native login and preferences, restart, graceful stop and SQLite export.")


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--archive", type=Path, required=True)
    verify(cli.parse_args().archive.resolve(strict=True))
