"""Run every upstream test_native_* entry point against the rebuilt runtime in isolated processes."""
import argparse
from concurrent.futures import ThreadPoolExecutor, as_completed
import json
import os
from pathlib import Path
import runpy
import re
import shutil
import subprocess
import sys
from time import monotonic

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
import of_rebuild


def run_case(name, source, build, stock):
    import unittest.mock
    of_rebuild.load_legacy(source)
    sys.path.insert(0, str(source / "tests"))
    import local_game_service
    import realm_hotpath
    import shared_input

    counts = {"shared": 0, "compat_input": 0, "supervisor": 0}

    class Rebuilt(local_game_service.LocalGameService):
        def __init__(self, *args, **kwargs):
            super().__init__(*args, **kwargs)
            realm_hotpath.install(self, of_rebuild.library(build, "rebuild_realm"))
            original_start, shared_start = self.start, None

            def counted_start():
                nonlocal shared_start
                # Several upstream fixtures configure the remote account provider
                # after construction. Select the input adapter at actual startup.
                compatible = not (self.remote_password or self.remote_realm or self.online_identity)
                shared = compatible and os.getenv("OF_GAME_SEND_MODE", "shared") == "shared"
                if shared and shared_start is None:
                    self.start = original_start
                    try:
                        shared_input.install(self)
                        shared_start = self.start
                    finally:
                        self.start = counted_start
                result = shared_start() if shared else original_start()
                counts["shared" if shared else "compat_input"] += 1
                return result
            self.start = counted_start

    # The federation/gateway fixtures start subprocesses. Route server lifecycle
    # only; administrative seed commands use their original offline CLI.
    popen = subprocess.Popen

    def launch(args, *extra, **kwargs):
        if isinstance(args, (list, tuple)):
            matches = [i for i, val in enumerate(args) if str(val) == str(source / "of.py")]
            if matches and args[-1] in ("start", "stop", "health"):
                i = matches[0]
                options = list(args[i+1:])
                env = kwargs.get("env") or os.environ
                if "--state" not in options and "OF_STATE" in env:
                    options[:0] = ["--state", env["OF_STATE"]]
                args = [*args[:i], str(ROOT / "of_rebuild.py"), "--legacy", str(source),
                        "--build-dir", str(build), *options]
                counts["supervisor"] += int(options[-1] == "start")
        return popen(args, *extra, **kwargs)

    path = source / "tests" / (name + ".py")
    sys.argv = [str(path), "--resources", str(source / "resources")]
    if name == "test_native_resource_snapshot":
        sys.argv = [str(path)]
    if stock:
        runpy.run_path(str(path), run_name="__main__")
        return
    with unittest.mock.patch.object(local_game_service, "LocalGameService", Rebuilt), \
         unittest.mock.patch.object(subprocess, "Popen", launch):
        runpy.run_path(str(path), run_name="__main__")
    print("OFSF_SUITE_RUNTIME " + json.dumps(counts))


def invoke(script, source, build, env, stock=False):
    start = monotonic()
    cmd = [sys.executable, "-B", str(Path(__file__).resolve()), "--case", script.stem,
           "--legacy", str(source), "--build-dir", str(build)]
    if stock:
        cmd.append("--stock")
    proc = subprocess.run(cmd, env=env, capture_output=True)
    lines = proc.stdout.decode(errors="replace").splitlines()
    result = {"case": script.stem, "seconds": round(monotonic() - start, 2)}
    if proc.returncode:
        result.update(status="failed", detail=(proc.stderr.decode(errors="replace") or "\n".join(lines))[-3000:])
        return result
    if stock:
        return dict(result, status="passed")
    markers = [line for line in lines if line.startswith("OFSF_SUITE_RUNTIME ")]
    if not markers:
        return dict(result, status="failed", detail="Missing runtime coverage record")
    counts = json.loads(markers[-1].split(" ", 1)[1])
    skipped = [line for line in lines if line.upper().startswith("SKIP")]
    status = "passed" if any(counts.values()) else "component_only"
    if skipped:
        status = "external" if not any(counts.values()) else "partial"
        result["detail"] = skipped
    return dict(result, status=status, runtime=counts)


def failure_site(result):
    frames = re.findall(r'File "([^"]+)", line (\d+), in ([^\r\n]+)', result.get("detail", ""))
    tests = [frame for frame in frames if Path(frame[0]).name.startswith("test_")]
    return list(tests[-1]) if tests else None


def compare(row, source, build, env):
    script = source / "tests" / (row["case"] + ".py")
    baseline = invoke(script, source, build, env, stock=True)
    row["stock_status"] = baseline["status"]
    if baseline["status"] == "failed":
        row["stock_detail"] = baseline["detail"]
        row["same_failure_site"] = bool(failure_site(row) and failure_site(row) == failure_site(baseline))
    return row


def evaluate(script, source, build, env):
    row = invoke(script, source, build, env)
    return compare(row, source, build, env) if row["status"] == "failed" else row


def main():
    sys.stdout.reconfigure(encoding="utf-8", errors="backslashreplace")
    sys.stderr.reconfigure(encoding="utf-8", errors="backslashreplace")
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--legacy", type=Path, default=ROOT.parent / "OverField-Server")
    cli.add_argument("--build-dir", type=Path, default=ROOT / "target" / "release")
    cli.add_argument("--jobs", type=int, choices=(1, 2), default=2)
    cli.add_argument("--report", type=Path)
    cli.add_argument("--compare-failures", type=Path, help="Recheck failed entries of an existing report against stock")
    cli.add_argument("--resume", action="store_true", help="Keep previously recorded results and run the missing cases")
    cli.add_argument("--filter", default="test_native_*", help="Restrict the set of native test filenames (without .py)")
    cli.add_argument("--case", help=argparse.SUPPRESS)
    cli.add_argument("--stock", action="store_true", help=argparse.SUPPRESS)
    args = cli.parse_args()
    source, build = args.legacy.resolve(), args.build_dir.resolve()
    if args.case:
        return run_case(args.case, source, build, args.stock)
    scripts = sorted(p for p in (source / "tests").glob("test_native_*.py") if p.match(args.filter + ".py"))
    if not scripts:
        cli.error("No native test cases found")
    env = {k:v for k,v in os.environ.items() if not k.startswith(("OF_", "OFSF_"))}
    if os.name == "nt" and not shutil.which("openssl", path=env.get("PATH")):
        local = Path(env.get("ProgramFiles", "C:/Program Files")) / "Git" / "usr" / "bin"
        if (local / "openssl.exe").is_file():
            env["PATH"] = str(local) + os.pathsep + env["PATH"]
    old_report = args.compare_failures or (args.report if args.resume else None)
    if args.resume and (old_report is None or not old_report.is_file()):
        cli.error("--resume needs an existing --report")
    loaded = json.loads(old_report.read_text(encoding="utf-8")) if old_report else []
    results = {row["case"]: row for row in loaded}
    report = args.report or args.compare_failures
    with ThreadPoolExecutor(args.jobs) as workers:
        if args.compare_failures:
            futures = [workers.submit(compare, row, source, build, env) for row in loaded if row["status"] == "failed"]
        else:
            futures = [workers.submit(evaluate, script, source, build, env) for script in scripts
                       if script.stem not in results]
        for future in as_completed(futures):
            result = future.result()
            results[result["case"]] = result
            print(f"{result['status']:14} {result['case']} ({result['seconds']}s)", flush=True)
            if result["status"] == "failed":
                print(result["detail"], flush=True)
            if report:
                temp = report.with_suffix(".partial")
                temp.write_text(json.dumps([results[name] for name in sorted(results)], indent=2,
                                           ensure_ascii=False), encoding="utf-8")
                temp.replace(report)
    for label in ("passed", "component_only", "external", "partial", "failed"):
        print(label, sum(row["status"] == label for row in results.values()))
    return int(any(row["status"] == "failed" for row in results.values()))


if __name__ == "__main__":
    sys.exit(main())
