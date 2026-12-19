"""Release, verify and download signed test content using the native service."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
from hashlib import sha256
from http.client import HTTPConnection
import json
import os
from pathlib import Path
import secrets
import shutil
import socket
import struct
import subprocess
import sys
from tempfile import TemporaryDirectory, TemporaryFile
import time

from cryptography.hazmat.primitives import hashes
from cryptography.hazmat.primitives.asymmetric import ec, utils


PUBLISHER = Path(__file__).resolve().parents[1] / "tools/publish_mod_content.py"
MANIFEST = "/mod/v1/realms/fixture/channels/stable/current"


@contextmanager
def serving(exe, root, legacy=False):
    with socket.socket() as reservation:
        reservation.bind(("127.0.0.1", 0))
        port = reservation.getsockname()[1]
    addr = f"127.0.0.1:{port}"
    args = ["--listen", addr] if legacy else ["--listen", "off", "--http-listen", addr]
    with TemporaryFile() as log:
        proc = subprocess.Popen([exe, "content", "--release-root", root, *args],
                                stdout=log, stderr=subprocess.STDOUT)
        try:
            until = time.monotonic() + 12
            while True:
                try:
                    with socket.create_connection(("127.0.0.1", port), timeout=.25):
                        break
                except OSError:
                    if proc.poll() is not None or time.monotonic() >= until:
                        log.seek(0)
                        raise RuntimeError(log.read().decode(errors="replace"))
                    time.sleep(.05)
            yield port
        finally:
            if proc.poll() is None:
                proc.terminate()
                proc.wait(timeout=10)


def fetch(port, path, method="GET", headers=None):
    connection = HTTPConnection("127.0.0.1", port, timeout=5)
    try:
        connection.request(method, path, headers=headers or {})
        response = connection.getresponse()
        return response.status, response.headers, response.read()
    finally:
        connection.close()


def fetch_legacy(port, filename):
    with socket.create_connection(("127.0.0.1", port), timeout=5) as stream:
        encoded = filename.encode()
        stream.sendall(struct.pack(">I", len(encoded)) + encoded)
        with stream.makefile("rb") as data:
            status, size = struct.unpack(">BI", data.read(5))
            assert status == 0
            return data.read(size)


def run(exe, base, managed_source=None):
    source = base / "reviewed"
    source.mkdir()
    archive = base / "archive"
    keys = base / "keys"
    keys.mkdir()
    private, public = keys / "signing-private.pem", keys / "signing-public.hex"
    env = dict(os.environ, OFSF_TEST_SIGNING_PASSWORD=secrets.token_urlsafe(30))
    common = ["--private-key", private, "--publish-root", archive, "--passphrase-env", "OFSF_TEST_SIGNING_PASSWORD"]

    def invoke(arguments, ok=True, message=None):
        result = subprocess.run([sys.executable, PUBLISHER, *arguments], env=env,
                                capture_output=True, text=True, timeout=45)
        assert (result.returncode == 0) == ok, (result.stdout, result.stderr)
        if message:
            assert message in result.stderr, result.stderr
        assert "PRIVATE KEY-----" not in result.stdout + result.stderr
        return result

    invoke(["--generate-key", *common, "--public-key", public])
    private_bytes = private.read_bytes()
    assert private_bytes.startswith(b"-----BEGIN ENCRYPTED PRIVATE KEY-----")
    invoke(["--generate-key", *common, "--public-key", public], False, "already exists")
    assert private.read_bytes() == private_bytes
    point = bytes.fromhex(public.read_text().strip())
    key = ec.EllipticCurvePublicKey.from_encoded_point(ec.SECP256R1(), point)

    artifact = b"reviewed native content bytes"
    digest = sha256(artifact).hexdigest()
    (source / "logic-fixture.dll").write_bytes(artifact)
    (source / "unlisted.txt").write_bytes(b"must never be published")
    stable = base / "legacy-stable"
    (stable / "legacy").mkdir(parents=True)
    legacy_bytes = b'{"version":"unchanged-legacy-release"}'
    (stable / "legacy/version.json").write_bytes(legacy_bytes)
    subprocess.run([exe, "index-legacy", "--release-root", stable], check=True, capture_output=True)
    old_index = (stable / "legacy-index.json").read_bytes()
    row = {"source": "logic-fixture.dll", "path": "mod/Logic.dll", "type": "module", "sha256": digest}
    spec = dict(schema=1, realm="fixture", channel="stable", sequence=1, generation="first",
                host_abi="fixture-v1", expires_at=int(time.time()) + 600,
                files=[row, dict(row, path="media/fixture.bin", type="media")])

    def publish(data, label, ok=True, message=None, extra=()):
        path = base / (label + ".json")
        path.write_text(json.dumps(data), encoding="utf-8")
        return invoke(["publish", *common, "--source-root", source, "--spec", path, *extra], ok, message)

    def check_http(port, release, sequence):
        status, headers, data = fetch(port, MANIFEST)
        assert status == 200
        manifest_folder = release / "manifests/fixture/stable"
        assert data == (manifest_folder / "current.json").read_bytes()
        signature = headers["X-OF-Signature"]
        assert signature == (manifest_folder / "current.sig").read_text()
        r, s = int(signature[:64], 16), int(signature[64:], 16)
        key.verify(utils.encode_dss_signature(r, s), data, ec.ECDSA(hashes.SHA256()))
        assert headers["ETag"] == f'"{sha256(data).hexdigest()}"'
        assert fetch(port, MANIFEST, headers={"If-None-Match": headers["ETag"]})[0] == 304
        manifest = json.loads(data)
        assert manifest["sequence"] == sequence and len(manifest["objects"]) == 2
        object_path = "/mod/v1/objects/" + digest
        status, headers, body = fetch(port, object_path, "HEAD")
        assert status == 200 and int(headers["Content-Length"]) == len(artifact) and not body
        status, headers, body = fetch(port, object_path, headers={"Range": "bytes=1-5"})
        assert status == 206 and headers["Content-Range"] == f"bytes 1-5/{len(artifact)}" and body == artifact[1:6]
        status, _, body = fetch(port, object_path)
        assert status == 200 and body == artifact
        assert fetch(port, "/mod/v1/objects/" + "0" * 64)[0] == 404

    with serving(exe, stable, legacy=True) as legacy_port:
        assert fetch_legacy(legacy_port, "version.json") == legacy_bytes
        publish(spec, "one")
        first = archive / "fixture/stable/1-first"
        assert [f.name for f in (first / "objects").iterdir()] == [digest]
        invoke(["verify", "--release-root", first, "--public-key", public])
        with serving(exe, first) as first_port:
            check_http(first_port, first, 1)
            publish(dict(spec, generation="sequence-reuse"), "reused-sequence", False, "sequence")
            publish(dict(spec, sequence=2), "generation-reuse", False, "generation already exists")
            for i, path in enumerate(("../run.dll", "mods/CON.txt", "mods/a.dll.", "C:/Logic.dll", "mods/Foo:bar")):
                bad = dict(spec, sequence=2, generation="invalid", files=[dict(row, path=path)])
                publish(bad, f"unsafe-{i}", False, "unsafe install path")
            bad = dict(spec, sequence=2, generation="conflicting", files=[row, dict(row, path="MOD/logic.dll")])
            publish(bad, "conflict", False, "duplicate install path")
            bad = dict(spec, sequence=2, generation="parent", files=[row, dict(row, path="MOD/Logic.dll/other")])
            publish(bad, "prefix-conflict", False, "file and directory share")
            bad = dict(spec, sequence=2, generation="outside", files=[dict(row, source="../signing-private.pem")])
            publish(bad, "escape", False, "unsafe source path")
            bad = dict(spec, sequence=2, generation="bad-digest", files=[dict(row, sha256="0" * 64)])
            publish(bad, "bad-digest", False, "reviewed digest does not match")
            publish(dict(spec, sequence=2, generation="old-root"), "old-root", False, "existing content service root",
                    extra=("--publish-root", stable / "nested"))
            assert not (stable / "nested").exists()
            assert not list(first.parent.glob(".staging-*"))
            publish(dict(spec, sequence=2, generation="rollback"), "two")
            second = archive / "fixture/stable/2-rollback"
            with serving(exe, second) as second_port:
                check_http(second_port, second, 2)
            check_http(first_port, first, 1)
            assert fetch_legacy(legacy_port, "version.json") == legacy_bytes
            assert (stable / "legacy-index.json").read_bytes() == old_index

    candidates = []
    for name in ("left", "right"):
        path = base / f"{name}.json"
        path.write_text(json.dumps(dict(spec, sequence=3, generation=name)), encoding="utf-8")
        candidates.append(path)
    with ThreadPoolExecutor(2) as workers:
        attempts = list(workers.map(lambda path: subprocess.run(
            [sys.executable, PUBLISHER, "publish", *common, "--source-root", source, "--spec", path],
            env=env, capture_output=True, timeout=45
        ), candidates))
    assert sorted(result.returncode for result in attempts) == [0, 1]
    assert len(list(first.parent.glob("3-*"))) == 1

    forged = base / "forged"
    shutil.copytree(first, forged)
    (forged / "manifests/fixture/stable/current.sig").write_text("00" * 64)
    invoke(["verify", "--release-root", forged, "--public-key", public], False, "signature")
    corrupted = base / "corrupted"
    shutil.copytree(first, corrupted)
    (corrupted / "objects" / digest).write_bytes(bytes(len(artifact)))
    invoke(["verify", "--release-root", corrupted, "--public-key", public], False, "object bytes")
    refused = subprocess.run([exe, "content", "--release-root", corrupted, "--listen", "off",
                              "--http-listen", "127.0.0.1:0"], capture_output=True, timeout=10)
    assert refused.returncode and b"object digest mismatch" in refused.stderr

    managed = [
        ("Mods/mod.dll", "host"),
        ("ManagedModules/Logic.dll", "module"),
        ("UserLibs/Chat.Client.dll", "data"),
    ]
    files = []
    for path, kind in managed:
        original = source / path
        original.parent.mkdir(exist_ok=True)
        data = (managed_source / path).read_bytes() if managed_source else f"fixture/{path}".encode()
        original.write_bytes(data)
        files.append({"source": path, "path": path, "type": kind, "sha256": sha256(data).hexdigest()})
    resource = "Resources/emojis/signed-test.png"
    (source / resource).parent.mkdir(parents=True)
    data = b"signed media fixture"
    (source / resource).write_bytes(data)
    files.append({"source": resource, "path": resource, "type": "media", "sha256": sha256(data).hexdigest()})
    managed_spec = dict(spec, sequence=4, generation="managed-host",
                        host_abi="overfield-melon-net6-1ff9d52-ofsf-v1", files=files)
    publish(managed_spec, "unnamed", False, "managed module requires a module_id")
    files[1].update(module_id="logic_main", priority=10)
    bad = dict(managed_spec, files=[dict(files[0], module_id="unused"), *files[1:]])
    publish(bad, "non-module", False, "module_id must name a module")
    bad = dict(managed_spec, files=[*files, dict(files[1], path="ManagedModules/Another.dll", module_id="LOGIC_MAIN")])
    publish(bad, "duplicate-module", False, "duplicate module_id")
    for number, blocked in enumerate(("Mods/emoji.png", "Resources/manifest.json", "Resources/echo.dll.png")):
        bad = dict(managed_spec, files=[*files[:-1], dict(files[-1], path=blocked)])
        publish(bad, f"blocked-resource-{number}", False, "unsupported managed install path")
    publish(managed_spec, "managed")
    managed_root = archive / "fixture/stable/4-managed-host"
    invoke(["verify", "--release-root", managed_root, "--public-key", public])
    with serving(exe, managed_root) as port:
        result, headers, raw = fetch(port, MANIFEST)
        assert result == 200
        docs = json.loads(raw)
        objects = {item["path"]: item for item in docs["objects"]}
        assert set(objects) == {path for path, _ in managed} | {resource}
        assert objects["ManagedModules/Logic.dll"]["module_id"] == "logic_main"
        assert objects["ManagedModules/Logic.dll"]["priority"] == 10
        assert all("source" not in row for row in objects.values())
        for row in objects.values():
            code, _, data = fetch(port, "/mod/v1/objects/" + row["sha256"])
            assert code == 200 and sha256(data).hexdigest() == row["sha256"]
            assert data == (source / row["path"]).read_bytes()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--content-bin", type=Path, required=True)
    parser.add_argument("--managed-source", type=Path, help="verify the actual three managed DLLs instead of fixture bytes")
    args = parser.parse_args()
    with TemporaryDirectory(prefix="ofsf-signed-content-") as folder:
        run(args.content_bin.resolve(strict=True), Path(folder), args.managed_source)
    print("PASS offline signature, immutable generations, reviewed bytes, legacy isolation and native HTTP download")
