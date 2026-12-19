"""Run a stock client check or reporting operation from the operator's original server distribution."""
import argparse
import os
from pathlib import Path
import subprocess
import sys


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--legacy", required=True, type=Path,
                        help="Original OverField-Server directory containing of.py, app and vendor")
    parser.add_argument("command", choices=("resource-check", "resource-pack", "check-player", "postgres-report"))
    parser.add_argument("arguments", nargs=argparse.REMAINDER, help="Arguments for the original command")
    args = parser.parse_args()
    root = args.legacy.resolve()
    script = root / "of.py"
    if not script.is_file():
        parser.error(f"Missing original command entry point: {script}")
    bundled = root / "runtime-win64" / "python.exe"
    python = bundled if os.name == "nt" and bundled.is_file() else sys.executable
    # Preserve the caller's working directory, streams, libpq environment and
    # exit code. Relative profile, input archive and output paths stay relative
    # to the operator's shell when switching to the original bundled runtime.
    return subprocess.run([python, "-B", script, args.command, *args.arguments]).returncode


if __name__ == "__main__":
    raise SystemExit(main())
