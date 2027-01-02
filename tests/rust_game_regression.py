"""Run native game regression groups with a fresh loopback PostgreSQL cluster.

No existing realm, database URL, login or operator configuration is required.
The tests start synthetic players and close their own temporary servers.
"""
from argparse import ArgumentParser
from contextlib import nullcontext
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
from time import monotonic

from rust_manager_mod_browser import ROOT, isolated_postgres


def run(args):
    legacy = args.legacy.resolve(strict=True)
    binary = args.binary.resolve(strict=True)
    tests = ROOT / "tests"
    failures = []
    report = dict(binary_sha256=hashlib.sha256(binary.read_bytes()).hexdigest(), checks=[])

    def check(name, cmd, *, measurements=False):
        print(f"Running {name}", flush=True)
        start = monotonic()
        observe = (args.observe and not measurements and cmd[0] == sys.executable)
        with TemporaryDirectory() if observe else nullcontext() as folder:
            if observe:
                output = Path(folder) / "replies.json"
                cmd = [sys.executable, tests / "rust_observe_replies.py", output, *cmd[1:]]
            child = subprocess.run(cmd, cwd=ROOT, stdout=subprocess.PIPE if measurements else None)
            code = child.returncode
            if observe and not code:
                replies = json.loads(output.read_text(encoding="utf-8"))
                report.setdefault("exchanges", {})[name] = replies
                print(f"Observed {len(replies)} distinct reply/status and notice types", flush=True)
        result = dict(name=name, exit_code=code, seconds=round(monotonic() - start, 2))
        if measurements:
            print(child.stdout.decode("utf-8", errors="replace"), flush=True)
            if not code:
                result["measurements"] = json.loads(child.stdout)
        report["checks"].append(result)
        if args.output:
            args.output.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
        if code:
            failures.append(name)
        print(f"{'FAIL' if code else 'PASS'} {name} ({monotonic() - start:.1f}s)", flush=True)

    def fixture(name, *options):
        key = "--server" if name in {"native_home", "native_teams", "native_economy",
                                      "native_story", "native_dungeon"} else "--binary"
        check(" ".join((name, *options)), [sys.executable, tests / f"rust_{name}.py",
              key, binary, "--legacy", legacy, *options], measurements=name == "paired_actions")

    if "game" in args.groups or "sewing" in args.groups:
        check("native_sewing", [sys.executable, tests / "rust_native_sewing.py", "--binary", binary,
                                "--legacy", legacy, "--pg-bin", args.pg_bin.resolve(strict=True)])
    needs_group_db = args.test_exe or set(args.groups) - {'sewing'}
    with isolated_postgres(args.pg_bin.resolve(strict=True)) if needs_group_db else nullcontext():
        os.environ.update(OFSF_RESOURCES=str(legacy / "resources"), PYTHONUTF8="1")
        if args.test_exe:
            check("game unit tests with PostgreSQL", [args.test_exe.resolve(strict=True),
                  "--ignored", "--test-threads=1"])
        if "scene" in args.groups:
            fixture("moderation")
            fixture("scene_visibility")
            fixture("scene_outfit")
            fixture("chat_expressions")
            for flag in ("--stage-only", "--public-capacity", "--residents", "--furniture-replay",
                         "--garden-projection", "--mobile-furniture"):
                fixture("native_home", flag)
            fixture("native_home")
            fixture("native_fullsave", "--plaza")
        if "management" in args.groups:
            # Use the same disposable cluster as the wire fixtures. Cover
            # player-facing effects as well as the management HTTP response.
            # Campaigns and offline skill verification both consume the second
            # player's one-use ticket. Give each an independent test realm.
            fixture("native_management", "--isolation", "--campaigns", "--calendar", "--drain")
            fixture("native_management", "--life-loadouts", "--photos", "--gifts")
        if "federation" in args.groups:
            fixture("scene_federation")
        if "relay" in args.groups:
            report["relay_sha256"] = {
                name: hashlib.sha256((binary.parent / name).read_bytes()).hexdigest()
                for name in ("of-mod-service.exe", "rebuild-mod-ingress.exe")
            }
            check("public emoji relay", [sys.executable, tests / "rust_mod_bridge.py",
                  "--game-bin", binary, "--mod-bin", binary.parent / "of-mod-service.exe",
                  "--legacy", legacy, "--tls", "--relay-ingress", binary.parent / "rebuild-mod-ingress.exe"])
        if "story" in args.groups or "game" in args.groups:
            fixture("story_exploration")
        if "story" in args.groups and "game" not in args.groups:
            fixture("native_story")
        if "game" in args.groups:
            for name in ("native_social", "native_teams", "native_dungeon", "native_story",
                         "native_economy"):
                fixture(name)
            fixture("native_economy", "--equipment-boxes")
            fixture("native_economy", "--fishing")
            for flag in ("--field", "--courses", "--arena", "--jobs"):
                fixture("native_teams", flag)
            fixture("native_fullsave")
            for flag in ("--roster", "--dye", "--world", "--pin"):
                fixture("native_fullsave", flag)
            fixture("native_tls", "--handoff")
        if "movement-probe" in args.groups:
            check("ordinary movement telemetry", [
                sys.executable, tests / "rust_native_load.py",
                "--resources", legacy / "resources", "--build-dir", binary.parent,
                "--players", "96", "--group", "32", "--rounds", "40", "--rate", "1200",
                "--workers", "4", "--movement-only", "--movement-probe",
            ], measurements=True)
        if "load" in args.groups:
            fixture("paired_actions", "--slow-reader")
            check("native movement", [sys.executable, tests / "rust_native_load.py",
                  "--resources", legacy / "resources", "--build-dir", binary.parent,
                  "--players", "96", "--group", "32", "--rounds", "40", "--rate", "1200",
                  "--workers", "4", "--movement-only"], measurements=True)
    if failures:
        raise SystemExit("Failed groups: " + ", ".join(failures))


if __name__ == "__main__":
    parser = ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=ROOT / "target/debug/of-game-server.exe")
    parser.add_argument("--legacy", type=Path, default=ROOT.parent / "OverField-Server")
    parser.add_argument("--pg-bin", type=Path, default=ROOT / ".local/pg/bin")
    parser.add_argument("--test-exe", type=Path, help="Also run the normally ignored Rust tests")
    parser.add_argument("--output", type=Path, help="Save timings and load measurements as JSON")
    parser.add_argument("--observe", action="store_true", help="Count replies and notices in isolated gameplay fixtures")
    parser.add_argument("--groups", nargs="+", choices=["scene", "game", "sewing", "load", "movement-probe", "story", "federation", "relay", "management"],
                        default=["scene"])
    run(parser.parse_args())
