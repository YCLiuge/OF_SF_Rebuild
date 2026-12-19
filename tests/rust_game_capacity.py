"""Compare native TLS movement or mixed scene traffic across room sizes.

Every process and account belongs to a temporary loopback fixture. The driver
checks every movement, all room recipients' per-actor notification counts and
the final persisted position. The driver and server share the same host.
"""
from argparse import ArgumentParser, ArgumentTypeError
import json
import os
from pathlib import Path
import subprocess
import sys
from time import monotonic

from rust_manager_mod_browser import ROOT, isolated_postgres


def dimensions(value):
    try:
        total, room, hz, rounds = map(int, value.split(","))
        if min(total, room, hz, rounds) > 0 and total % room == 0:
            return total, room, hz, rounds
    except ValueError:
        pass
    raise ArgumentTypeError("Provide players,room_size,hz,rounds with complete rooms")


def run(args):
    candidate = args.build_dir.resolve(strict=True)
    driver = candidate / "examples" / ("native_load.exe" if os.name == "nt" else "native_load")
    builds = [("candidate", candidate)]
    if args.compare_dir:
        builds.insert(0, ("baseline", args.compare_dir.resolve(strict=True)))
        if args.candidate_first:
            builds.reverse()
    samples = []
    with isolated_postgres(args.pg_bin.resolve(strict=True)):
        os.environ["PYTHONUTF8"] = "1"
        for total, room, hz, rounds in args.case:
            for label, directory in builds:
                operations = 3 if args.scene_actions or args.archive_settings else 1
                name = f"{label} {total} peers x {hz} Hz x {operations} messages in rooms of {room}, {rounds} rounds"
                print(name, flush=True)
                command = [sys.executable, ROOT / "tests/rust_native_load.py", "--resources",
                           args.resources.resolve(strict=True), "--build-dir", directory, "--driver", driver,
                           "--players", str(total), "--group", str(room), "--rounds", str(rounds),
                           "--rate", str(total * hz * operations), "--workers", str(args.workers),
                           "--tls"]
                if not args.archive_settings:
                    command.append("--scene-actions" if args.scene_actions else "--movement-only")
                start = monotonic()
                child = subprocess.run(command, cwd=ROOT, stdout=subprocess.PIPE)
                sample = dict(build=label, players=total, room_size=room, target_hz=hz, rounds=rounds,
                              operations_per_round=operations, workers=args.workers,
                              seconds=round(monotonic() - start, 2), exit_code=child.returncode)
                if not child.returncode:
                    result = json.loads(child.stdout)
                    assert result["verified_movement_deliveries"] == total * rounds * room
                    assert result["checked_positions"] == total
                    assert result["checked_settings"] == (total if args.archive_settings else 0)
                    assert result["completed_requests"] == operations * total * rounds
                    sample["result"] = result
                    print(f'  {result["actual_rps"]:.1f} requests/s, '
                          f'{result["verified_movement_deliveries"]} deliveries, '
                          f'ms {result["latency"]["movement"]}', flush=True)
                    if args.scene_actions:
                        print("  action and pose p99 ms",
                              *(result["latency"][key]["actual_ms"]["p99"] for key in ("action", "pose")),
                              "pressure closes", result["network"]["pressure_closes"], flush=True)
                    if args.archive_settings:
                        print("  archive set and get p99 ms",
                              *(result["latency"][key]["actual_ms"]["p99"] for key in ("set", "get")), flush=True)
                else:
                    if args.scene_actions and child.stdout:
                        sample["failure"] = json.loads(child.stdout)
                        print("  pressure closes", sample["failure"].get("network", {}).get("pressure_closes"))
                    print(f"  failed, exit code {child.returncode}", flush=True)
                samples.append(sample)
                if args.output:
                    args.output.write_text(json.dumps(samples, indent=2) + "\n", encoding="utf-8")
    if any(s["exit_code"] for s in samples):
        raise SystemExit("One or more scene schedules failed")


if __name__ == "__main__":
    parser = ArgumentParser(description=__doc__)
    parser.add_argument("--build-dir", type=Path, default=ROOT / "target/release")
    parser.add_argument("--compare-dir", type=Path, help="Also run an earlier build with the same driver")
    parser.add_argument("--candidate-first", action="store_true", help="Reverse build order when repeating a comparison")
    parser.add_argument("--resources", type=Path, default=ROOT.parent / "OverField-Server/resources")
    parser.add_argument("--pg-bin", type=Path, default=ROOT / ".local/pg/bin")
    parser.add_argument("--workers", type=int, default=4)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--scene-actions", action="store_true", help="Add a gesture and a pose to each player's movement cycle")
    mode.add_argument("--archive-settings", action="store_true", help="Add a committed 1211 and matching 1213 to each movement cycle")
    parser.add_argument("--case", action="append", type=dimensions, metavar="PLAYERS,ROOM,HZ,ROUNDS")
    parser.add_argument("--output", type=Path)
    options = parser.parse_args()
    if not options.case:
        options.case = ([(400, 40, 1, 10), (800, 40, 1, 10)] if options.archive_settings else
                        [(160, room, 20, 100) for room in (20, 40, 80)] + [(100, 100, 20, 100)])
    run(options)
