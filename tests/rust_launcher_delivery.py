"""Exercise the Rust launcher channel on loopback with disposable releases and an in-memory signer."""
import argparse
from base64 import b64encode
from contextlib import closing, contextmanager
from hashlib import sha256
from http.client import HTTPConnection, HTTPSConnection
import json
import os
from pathlib import Path
import socket
import sqlite3
import sys
from tempfile import TemporaryDirectory
import time

from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import padding, rsa

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "crates/gateway/tests"))
from mod_public_tls import certificate, running

BLOCK = 8 << 20
CURRENT = "/mod/v1/realms/ofsf/channels/{}/current"
LAUNCHER = CURRENT.format("windows-launcher")
OBJECT = "/mod/v1/objects/"


def b64(raw):
    return b64encode(raw).decode("ascii")


def encode(doc):
    return json.dumps(doc, separators=(",", ":")).encode("utf-8")


def content(binary, root):
    return running([binary, "content", "--release-root", root, "--listen", "off",
                    "--http-listen", "127.0.0.1:0"], "of-mod-service content HTTP listening ")


@contextmanager
def gateway(binary, openssl, root, target):
    key, cert, context = certificate(openssl, root)
    with closing(sqlite3.connect(root / "identity.sqlite3")) as db, db:
        db.execute("CREATE TABLE realm_gateway_key(id INTEGER PRIMARY KEY, key BLOB NOT NULL)")
        db.execute("INSERT INTO realm_gateway_key VALUES(1, zeroblob(32))")
    env = dict(os.environ, OFSF_MOD_PUBLIC_CONTENT_TARGET=f"127.0.0.1:{target}",
               OFSF_MOD_PUBLIC_REALTIME_TARGET="")
    command = [binary, "--state", root, "--cert", cert, "--key", key, "--listen", "127.0.0.1:0"]
    with running(command, "Gateway listening on ", env) as port:
        def connect():
            # Connect directly to the loopback address and verify the fixture's localhost SAN.
            conn = HTTPSConnection("localhost", port, timeout=12, context=context)
            conn.sock = context.wrap_socket(socket.create_connection(("127.0.0.1", port), timeout=12),
                                            server_hostname="localhost")
            return conn
        yield connect


def fetch(connect, path, method="GET", **headers):
    with closing(connect()) as conn:
        conn.request(method, path, headers=headers)
        response = conn.getresponse()
        return response.status, response.headers, response.read()


def exercise(binary, gateway_binary, openssl, root):
    # A same-named static Mod must not be exposed when game delivery is absent or unhealthy.
    for channel in ("stable", "windows-launcher"):
        destination = root / "manifests/ofsf" / channel
        destination.mkdir(parents=True)
        (destination / "current.json").write_bytes(encode(dict(
            schema=1, realm="ofsf", channel=channel, sequence=1, issued_at=1, expires_at=2,
            release_id="fixture", host_abi="fixture", objects=[])))
        (destination / "current.sig").write_text("00" * 64, encoding="ascii")

    def origin():
        return HTTPConnection("127.0.0.1", port, timeout=5)

    with content(binary, root) as port:
        assert fetch(origin, LAUNCHER)[0] == 404
        assert fetch(origin, CURRENT.format("stable"))[0] == 200

    store = root / "store"
    objects = store / "objects"
    objects.mkdir(parents=True)
    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    public = key.public_key().public_bytes(serialization.Encoding.DER, serialization.PublicFormat.PKCS1)
    (root / "delivery.json").write_bytes(encode(dict(
        store=str(store), public_key=b64(public), bytes_per_second=4 << 20, parallel=1)))

    def sign(doc):
        payload = encode(doc)
        sig = key.sign(payload, padding.PKCS1v15(), hashes.SHA256())
        return encode(dict(payload=b64(payload), signature=b64(sig)))

    def item(data):
        digest = sha256(data).hexdigest()
        (objects / digest).write_bytes(data)
        chunks = [sha256(data[i:i + BLOCK]).hexdigest() for i in range(0, len(data), BLOCK)]
        return dict(sha256=digest, size=len(data), chunks=chunks)

    games = {}
    for name, scope, fields in (
        ("android", "ofsf.android.v1", ("base", "resources", "ui", "bootstrap")),
        ("windows-taptap", "ofsf.windows.taptap.v1", ("pack", "index")),
    ):
        files = {field: item(field.encode()) for field in fields}
        raw = sign(dict(schema=1, channel=scope, sequence=1, block=BLOCK, **files))
        (store / (name + ".json")).write_bytes(raw)
        games[CURRENT.format(name)] = (raw, OBJECT + files[fields[-1]]["sha256"])

    def check_games(connect, mods=True):
        for path, (raw, obj) in games.items():
            assert fetch(connect, path)[2] == raw
            assert sha256(fetch(connect, obj)[2]).hexdigest() == obj.rsplit("/", 1)[1]
        assert fetch(connect, CURRENT.format("stable"))[0] == (200 if mods else 404)

    def release(seq, data):
        return dict(schema=1, channel="ofsf.windows.launcher.v1", sequence=seq,
                    block=BLOCK, product="OFLauncher-win-x64", version=f"0.7.{19 + seq}",
                    launcher=item(data))

    manifest = store / "windows-launcher.json"

    def publish(raw):
        staged = store / "next.tmp"
        staged.write_bytes(raw)
        staged.replace(manifest)

    initial = b"a" * BLOCK + b"last"
    first, second, third = release(1, initial), release(2, b"second"), release(3, b"third")
    a, b, c = [OBJECT + doc["launcher"]["sha256"] for doc in (first, second, third)]
    damaged = release(4, b"broken")
    (objects / damaged["launcher"]["sha256"]).write_bytes(b"XXXXXX")
    # Valid per-block hashes must not hide a mismatched whole-file hash.
    forged = release(5, b"incorrect name")
    forged["launcher"]["sha256"] = "f" * 64
    (objects / forged["launcher"]["sha256"]).write_bytes(b"incorrect name")
    limit = dict(release(6, b"m" * (4 * BLOCK)), sequence=(1 << 53) - 1, version="65535.0.0.1")
    bad = [
        None, b"{", games[CURRENT.format("android")][0], sign(damaged), sign(forged),
        sign(release(7, b"z" * (4 * BLOCK + 1))), sign(release(8, b"")),
        sign(dict(first, sequence=0)), sign(dict(first, sequence=1 << 53)),
        sign(dict(first, version="0.7.020")), sign(dict(first, schema=2)),
        sign(dict(first, block=BLOCK // 2)), sign(dict(first, pack=first["launcher"])),
        sign(dict(first, launcher=dict(first["launcher"], path="alt.exe"))),
        sign(dict(first, launcher=dict(first["launcher"], sha256="0" * 64))),
        sign(dict(first, launcher=dict(first["launcher"], size=len(initial) + 1))),
        sign(first) + b" " * (16 << 10),
        sign(dict(first, product="other")), sign(dict(first, channel="ofsf.windows.taptap.v1")),
        sign(dict(first, launcher=dict(first["launcher"], chunks=["0" * 64] * 2))),
        encode(dict(payload=b64(encode(first)), signature=b64(bytes(256)))),
    ]
    for number, raw in enumerate(bad):
        if raw is not None:
            publish(raw)
        with content(binary, root) as port:
            assert fetch(origin, LAUNCHER)[0] == 404, f"accepted invalid candidate {number}"
            assert fetch(origin, a)[0] == 404
            check_games(origin)
    print("PASS absent, malformed, mismatched and corrupt releases isolated from games and Mods", flush=True)

    standalone = root / "standalone"
    standalone.mkdir()
    (standalone / "delivery.json").write_bytes((root / "delivery.json").read_bytes())
    for raw, expected in ((sign(damaged), 404), (sign(limit), 200)):
        publish(raw)
        with content(binary, standalone) as port:
            assert fetch(origin, LAUNCHER)[0] == expected
            check_games(origin, mods=False)
    print("PASS delivery-only startup with both valid and damaged launcher releases", flush=True)

    publish(sign(first))
    with content(binary, root) as port, gateway(gateway_binary, openssl, root, port) as connect:
        check_games(connect)
        assert fetch(connect, LAUNCHER)[2] == sign(first)
        status, fields, body = fetch(connect, LAUNCHER, "HEAD")
        assert status == 200 and fields["Cache-Control"] == "no-cache" and not body
        status, fields, body = fetch(connect, a, "HEAD")
        assert status == 200 and int(fields["Content-Length"]) == len(initial) and not body
        assert fetch(connect, a, Range="bytes=0-1", **{"If-None-Match": fields["ETag"]})[0] == 304
        assert fetch(connect, a)[0] == 416
        assert fetch(connect, a, Range=f"bytes=0-{BLOCK}")[0] == 416
        status, headers, body = fetch(connect, a, Range=f"bytes={BLOCK}-", **{"If-Range": fields["ETag"]})
        assert status == 206 and body == initial[BLOCK:]
        assert headers["Content-Range"] == f"bytes {BLOCK}-{len(initial)-1}/{len(initial)}"
        with closing(connect()) as conn:
            start = time.monotonic()
            conn.request("GET", a, headers={"Range": f"bytes=0-{BLOCK-1}"})
            response = conn.getresponse()
            assert response.status == 206
            for path, (_, obj) in games.items():
                assert fetch(connect, obj)[0] == 429
                assert fetch(connect, obj, "HEAD")[0] == 200
                assert fetch(connect, path)[0] == 200
            assert response.read() == initial[:BLOCK]
            assert time.monotonic() - start >= 1.85
        print("PASS TLS, signed envelope, HEAD, ranges, 304/416/429 and shared rate", flush=True)

        def activate(doc):
            expected = sign(doc)
            publish(expected)
            until = time.monotonic() + 25
            while fetch(connect, LAUNCHER)[2] != expected:
                assert time.monotonic() < until, "launcher reload timeout"
                time.sleep(0.25)

        activate(second)
        assert fetch(connect, a, Range="bytes=0-1")[2] == initial[:2]
        assert fetch(connect, b)[2] == b"second"
        for invalid in (damaged, first, dict(third, sequence=2)):
            publish(sign(invalid))
            time.sleep(16)  # Exercise one full production polling interval for each rejected release.
            assert fetch(connect, LAUNCHER)[2] == sign(second)
            assert fetch(connect, a, "HEAD")[0] == 200
            assert fetch(connect, c)[0] == 404
            check_games(connect)
        activate(third)
        assert fetch(connect, a, "HEAD")[0] == 404
        assert fetch(connect, b)[2] == b"second" and fetch(connect, c)[2] == b"third"
        check_games(connect)
    with content(binary, root) as port:
        assert fetch(origin, LAUNCHER)[2] == sign(third)
        assert fetch(origin, b)[0] == 404 and fetch(origin, c)[2] == b"third"
        check_games(origin)
    print("PASS bad refresh, sequence conflict, two-generation retention, eviction and cold restart")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for flag in ("mod-service", "gateway", "openssl"):
        parser.add_argument("--" + flag, type=lambda path: Path(path).resolve(strict=True), required=True)
    options = parser.parse_args()
    with TemporaryDirectory(prefix="of-launcher-delivery-") as folder:
        exercise(options.mod_service, options.gateway, options.openssl, Path(folder).resolve())
