"""Check native stderr and restarts under Windows PowerShell 5.1 using an isolated Python child."""
import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]
SUPERVISOR = ROOT / "tools/windows/Start-LegacyPlayerGateway.ps1"
CHILD = """
import os, sys, time
from pathlib import Path
if '--baseline' in sys.argv:
    print('routine-diagnostic',file=sys.stderr,flush=True)
    time.sleep(.15)
    print('child-continued',flush=True)
    raise SystemExit(0)
assert sys.argv[1] == '--state' and 'player-gateway' in sys.argv
assert sys.argv[sys.argv.index('--listen') + 1] == '127.0.0.1'
here = Path.cwd()
counter = here/'generation'
generation = int(counter.read_text()) + 1 if counter.exists() else 1
counter.write_text(str(generation))
print('routine-diagnostic-'+str(generation),file=sys.stderr,flush=True)
time.sleep(.15)
print('child-continued-'+str(generation),flush=True)
(here/('continued-'+str(generation))).write_text(str(os.getpid()))
if generation == 1:
    raise SystemExit(23)
for _ in range(150):
    if (here/'finish').exists():
        break
    time.sleep(.1)
"""


def check(runtime, base, installed):
    ps = Path(os.environ["SystemRoot"]) / "System32/WindowsPowerShell/v1.0/powershell.exe"
    shell = [str(ps), "-NoLogo", "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "RemoteSigned"]
    version = subprocess.check_output([*shell, "-Command", "$PSVersionTable.PSVersion.ToString()"], text=True).strip()
    assert version.startswith("5.1."), version
    release = "b" * 64
    server = base / "releases" / release / "OverField-Server"
    dest = server / "runtime-win64"
    logs = base / "state/player-entry"
    for directory in (dest, base / "ops", logs, base / "state/realm", base / "certs/player-entry"):
        directory.mkdir(parents=True, exist_ok=True)
    port = 18447 if installed else 28371
    if installed:
        entry = base / "ops/player-entry/gateway.ps1"
        entry.parent.mkdir()
        shutil.copyfile(SUPERVISOR, entry)
        arguments = ["-File", str(entry)]
    else:
        arguments = ["-File", str(SUPERVISOR), "-ServerRoot", str(base), "-Port", str(port)]
    for pattern in ("python.exe", "python*.dll", "python*.zip", "vcruntime*.dll"):
        for path in sorted(runtime.glob(pattern)):
            shutil.copyfile(path, dest/path.name)
    (base/"ops/current.json").write_text(json.dumps({"sha256": release}))
    (server/"of.py").write_text(CHILD, encoding="utf8")
    baseline = base / "baseline.ps1"
    baseline.write_text("""
param($Python,$Entry,$Log)
$ErrorActionPreference = 'Stop'
try { & $Python -B -u $Entry --baseline *>> $Log; exit 2 }
catch { Write-Output $_.FullyQualifiedErrorId; exit 0 }
""", encoding="ascii")
    outcome = subprocess.run([*shell, "-File", str(baseline), str(dest/"python.exe"),
                              str(server/"of.py"), str(base/"baseline.log")],
                             capture_output=True, text=True, timeout=10)
    assert outcome.returncode == 0 and "NativeCommandError" in outcome.stdout, (outcome.returncode, outcome.stdout, outcome.stderr)
    with tempfile.TemporaryFile() as process_log:
        process = subprocess.Popen([*shell, *arguments], cwd=ps.parent,
                                   stdout=process_log, stderr=subprocess.STDOUT, creationflags=subprocess.CREATE_NO_WINDOW)
        try:
            deadline = time.monotonic() + 16
            while not (server/"continued-2").exists():
                if process.poll() is not None or time.monotonic() >= deadline:
                    process_log.seek(0)
                    raise AssertionError(process_log.read().decode(errors="replace")[-500:])
                time.sleep(.05)
            assert process.poll() is None and (server/"continued-1").is_file()
            history = (logs/f"gateway-{port}.supervisor.log").read_text()
            assert "exit=23 retry_seconds=1" in history, history
            assert "routine-diagnostic-1" in (logs/f"gateway-{port}.stderr.log.previous").read_text()
            # Wait for the supervisor's redirected asynchronous stream readers to drain.
            (server/"finish").touch()
            deadline = time.monotonic()+5
            while True:
                try:
                    out = (logs/f"gateway-{port}.stdout.log").read_text()
                    err = (logs/f"gateway-{port}.stderr.log").read_text()
                    history = (logs/f"gateway-{port}.supervisor.log").read_text()
                    if "child-continued-2" in out and "routine-diagnostic-2" in err and "exit=0 retry_seconds=2" in history:
                        break
                except PermissionError:
                    pass
                if time.monotonic() >= deadline:
                    raise AssertionError("missing split output from restarted child")
                time.sleep(.05)
        finally:
            if process.poll() is None:
                process.terminate()
            (server/"finish").touch()
            process.wait(timeout=5)
    return {"powershell":version, "baseline_error":"NativeCommandError", "diagnostic_then_continued":True,
            "first_exit":23, "restarted":True, "split_logs":True}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--runtime", type=Path, default=ROOT.parent/"OverField-Server"/"runtime-win64")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="gateway supervisor test ") as tmp:
        print(json.dumps({"explicit_root":check(args.runtime,Path(tmp)/"explicit",False),
                          "scheduled_file_defaults":check(args.runtime,Path(tmp)/"installed",True)},indent=2))
