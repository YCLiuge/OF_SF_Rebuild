"""Compile and run the mandatory .NET 6 managed client smoke test."""
import argparse
from pathlib import Path
import subprocess

from build import assemblies


def verify(args):
    root = Path(__file__).resolve().parent
    work = args.work_directory.resolve()
    work.mkdir()
    fixture = work / "fixture"
    runtime = args.net6_runtime.resolve(strict=True)
    run_host = runtime.parents[2] / "dotnet.exe"
    if not run_host.is_file() or not runtime.name.startswith("6.0."):
        raise ValueError("Supply the shared runtime directory of a .NET 6 runtime with its dotnet.exe.")
    target = work / "Verify.dll"
    (work / "Verify.runtimeconfig.json").write_text(
        '{"runtimeOptions":{"tfm":"net6.0","framework":{"name":"Microsoft.NETCore.App","version":"'
        + runtime.name + '"}}}', encoding="utf-8")
    options = ["-nologo", "-target:exe", "-nostdlib+", "-nullable:enable", "-langversion:latest",
               f'-out:"{target}"']
    options += [f'-r:"{reference}"' for reference in assemblies(runtime)]
    options += [f'"{root / name}"' for name in ("tests/Verify.cs", "ManagedRelease.cs",
                                                 "PlayerProtocol.cs", "PlayerSession.cs", "LauncherRoleControl.cs")]
    response = work / "Verify.rsp"
    response.write_text("\n".join(options), encoding="utf-8")
    subprocess.run([args.dotnet, str(args.csc.resolve(strict=True)), "@" + str(response)], check=True)
    subprocess.run([str(run_host), str(target), str(fixture)], check=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for key in ("work-directory", "net6-runtime", "csc"):
        parser.add_argument("--" + key, type=Path, required=True)
    parser.add_argument("--dotnet", default="dotnet")
    verify(parser.parse_args())
