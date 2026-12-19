"""Real TCP/PG cutover on disposable player saves. Set OFSF_DATABASE_URL to a test database."""
import argparse
from contextlib import closing, contextmanager
import os
import random
from pathlib import Path
import socket
import sqlite3
import subprocess
import sys
from tempfile import TemporaryDirectory, TemporaryFile
from time import monotonic, sleep

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
import of_rebuild


@contextmanager
def serving(cmd, env, marker):
    log = TemporaryFile()
    proc = subprocess.Popen(cmd + ["start"], env=env, stdout=log, stderr=subprocess.STDOUT)
    failed = False
    try:
        deadline = monotonic() + 30
        while not marker.is_file():
            if proc.poll() is not None or monotonic() > deadline:
                raise RuntimeError("Server startup failed")
            sleep(0.025)
        yield proc
    except BaseException:
        failed = True
        raise
    finally:
        if proc.poll() is None and marker.is_file():
            subprocess.run(cmd + ["stop"], env=env, check=False, timeout=10, stdout=subprocess.DEVNULL)
        elif proc.poll() is None:
            proc.terminate()
        try:
            proc.wait(timeout=30)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait()
            raise
        if failed or proc.returncode:
            log.seek(max(0, log.tell() - 12000))
            print(log.read().decode(errors="replace"), file=sys.stderr)
        log.close()
        if proc.returncode:
            raise RuntimeError(f"Server exited with status {proc.returncode}")


def test_ports(count=2):
    from contextlib import ExitStack
    with ExitStack() as ports:
        sockets = [ports.enter_context(socket.socket()) for _ in range(count)]
        for sock in sockets:
            for port in random.sample(range(19000, 29000), 200):
                try:
                    sock.bind(("127.0.0.1", port))
                except OSError:
                    continue
                break
            else:
                raise RuntimeError("No test listener port available")
        return tuple(sock.getsockname()[1] for sock in sockets)


def run(build, legacy_root):
    legacy = of_rebuild.load_legacy(legacy_root)
    sys.path.insert(0, str(legacy_root / "tests"))
    from local_game_service import pb
    from local_identity import LocalIdentity
    from test_game_archive import get, put
    from test_game_realm import login, join

    with TemporaryDirectory(prefix="ofsf-cutover-") as temp:
        state = Path(temp) / "realm"
        state.mkdir()
        owner = LocalIdentity(state / "identity.sqlite3")
        profiles = [owner.create_profile(n) for n in ("第一玩家", "第二玩家")]
        game_port, http_port = test_ports()
        pg_env = dict(os.environ, OF_GAME_PORT=str(game_port), OF_HTTP_PORT=str(http_port),
                      OF_BIND="127.0.0.1", OF_GAME_HOST="127.0.0.1")
        if not pg_env.get("OFSF_DATABASE_URL"):
            raise ValueError("Set OFSF_DATABASE_URL for the disposable test")
        sqlite_env = pg_env.copy()
        del sqlite_env["OFSF_DATABASE_URL"]
        cmd = [sys.executable, "-B", str(ROOT / "of_rebuild.py"), "--state", str(state),
               "--legacy", str(legacy_root), "--build-dir", str(build)]
        marker = legacy.control_files(state)

        def enter(role):
            sock, _, _ = login(game_port, owner.issue_ticket(*role))
            join(sock)
            return sock

        with serving(cmd, sqlite_env, marker), enter(profiles[0]) as sock:
            assert put(sock, "volume", "旧值").status == pb.StatusCode_OK
            assert put(sock, "BeginnerGuideKey", "1001;1003").status == pb.StatusCode_OK
        with serving(cmd, pg_env, marker), enter(profiles[0]) as a, enter(profiles[1]) as b:
            assert get(a, "volume").value == "旧值"
            assert get(b, "volume").value == ""
            assert put(b, "volume", "乙").value == "乙"
            assert put(a, "volume", "甲").value == "甲"
            assert put(a, "nul\0key", "值\0").status == pb.StatusCode_OK
            assert put(a, "a" * 257, "invalid").status == pb.StatusCode_FAIL
            assert put(a, "BeginnerGuideKey", "1003;").value == "1001,1003;"
            with closing(sqlite3.connect(state / "game.sqlite")) as db:
                assert db.execute("SELECT value FROM private_archive WHERE key='volume'").fetchall() == [("旧值",)]
                try:
                    db.execute("UPDATE private_archive SET value='obsolete' WHERE key='volume'")
                except sqlite3.IntegrityError as error:
                    assert "export-archive" in str(error)
                else:
                    raise AssertionError("Legacy preference writer overwrote an activated realm")
        denied = subprocess.run(cmd + ["start"], env=sqlite_env, timeout=15, capture_output=True)
        assert denied.returncode and b"OFSF_DATABASE_URL" in denied.stderr
        with serving(cmd, pg_env, marker), enter(profiles[0]) as a:
            assert get(a, "volume").value == "甲"
            assert get(a, "nul\0key").value == "值\0"
        subprocess.run(cmd + ["export-archive"], env=pg_env, check=True, timeout=30)
        with serving(cmd, sqlite_env, marker), enter(profiles[0]) as a, enter(profiles[1]) as b:
            assert get(a, "volume").value == "甲" and get(b, "volume").value == "乙"
            assert get(a, "BeginnerGuideKey").value == "1001,1003;"
        print("PASS native TCP: SQLite -> PG migration, player isolation, guide merge, restart, missing-DB guard, offline export.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--build-dir", type=Path, default=ROOT / "target" / "debug")
    parser.add_argument("--legacy", type=Path, default=ROOT.parent / "OverField-Server")
    args = parser.parse_args()
    run(args.build_dir.resolve(), args.legacy.resolve())
