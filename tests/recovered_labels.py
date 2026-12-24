"""Run the recovered-label integration test on a disposable loopback PG cluster."""
import argparse
import json
import os
from pathlib import Path
import runpy
import secrets
import shutil
import subprocess


def main():
    tests = Path(__file__).resolve(strict=True).parent
    parser = argparse.ArgumentParser()
    parser.add_argument("--pg-bin", type=Path, required=True)
    parser.add_argument("--psql", type=Path, required=True)
    args = parser.parse_args()
    build = subprocess.run(
        ["cargo.exe", "test", "--locked", "--offline", "--no-run", "-j", "2",
         "-p", "of-game-server", "--message-format=json-render-diagnostics"],
        cwd=tests.parent, check=True, stdout=subprocess.PIPE,
        env=dict(os.environ, CARGO_NET_OFFLINE="true"))
    artifacts = (json.loads(line) for line in build.stdout.splitlines())
    (binary,) = [m["executable"] for m in artifacts if m["reason"] == "compiler-artifact"
                 and m.get("executable") and m["target"]["name"] == "of-game-server"
                 and m["profile"]["test"]]
    args.server = Path(binary)
    args.resources = tests
    fixture = runpy.run_path(str(tests / "realm_lifecycle.py"))["Fixture"]
    root = tests / ("recovered-" + secrets.token_hex(16))
    root.mkdir()
    try:
        db = fixture(args, root)
        with db.database():
            # Do not pass an inherited database URL or use issuer/network credentials.
            env = dict(db.base, OFSF_TEST_LABEL_USER=db.user,
                       OFSF_TEST_LABEL_PASSWORD=db.password,
                       OFSF_TEST_LABEL_PORT=str(db.port),
                       OFSF_TEST_LABEL_ROOT=str(root / "cluster"))
            name = "accounts::recovered::tests::disposable_postgres"
            test = subprocess.run([binary, name, "--ignored", "--exact", "--nocapture",
                                   "--test-threads=1"], env=env, cwd=tests.parent,
                                  stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=360)
            output = test.stdout.decode("utf-8", errors="replace").replace(db.password, "[redacted]")
            print(output)
            if test.returncode or "1 passed" not in output:
                raise RuntimeError("recovered-label test did not pass")
    finally:
        if root.resolve(strict=True) != root or (root / "cluster/postmaster.pid").exists():
            raise RuntimeError("refusing to remove a live or unexpected cluster")
        shutil.rmtree(root)


if __name__ == "__main__":
    main()
