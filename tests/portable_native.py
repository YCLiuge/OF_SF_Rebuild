"""Verify the native Windows package outside the build tree with the original TLS player client and a disposable PG database."""
import argparse
from hashlib import sha256
import json
from pathlib import Path, PurePosixPath
import subprocess
import sys
from tempfile import TemporaryDirectory
from time import monotonic
from zipfile import ZipFile

ROOT=Path(__file__).resolve().parents[1]


def run(path,internal=False,legacy=None):
    started=monotonic()
    with TemporaryDirectory(prefix="OF 原生服务端 ") as temp:
        stage=Path(temp).resolve()
        if stage.is_relative_to(ROOT):raise ValueError("Extract to a temporary directory outside the source repository")
        with ZipFile(path) as archive:
            members=archive.namelist()
            if len(set(n.casefold() for n in members))!=len(members):raise ValueError("Duplicate ZIP member")
            sums={}
            for line in archive.read("SHA256SUMS").decode().splitlines():
                digest,name=line.split("  ",1)
                if name in sums:raise ValueError("Duplicate manifest record")
                sums[name]=digest
            if set(sums)!=(set(members)-{"SHA256SUMS"}):raise ValueError("Incomplete checksum manifest")
            pinned={name:digest for line in (ROOT/"tools/portable/legacy-files.sha256").read_text().splitlines()
                    for digest,name in [line.split("  ",1)] if name.startswith("resources/data/") and name.lower().endswith(".json")}
            if {name:value for name,value in sums.items() if name.startswith("resources/data/")}!=pinned:
                raise ValueError("Packaged game resources differ from the original JSON catalog")
            for name in members:
                p=PurePosixPath(name)
                if p.is_absolute() or "\\" in name or ":" in name or any(x in (".","..") for x in p.parts):
                    raise ValueError("Unsafe package entry")
                raw=archive.read(name)
                if name in sums and sha256(raw).hexdigest()!=sums[name]:
                    raise ValueError("Package checksum mismatch: "+name)
                dest=stage/p
                dest.parent.mkdir(parents=True,exist_ok=True)
                dest.write_bytes(raw)
        declared = json.loads((stage/"NATIVE-COVERAGE.json").read_bytes()).get("mod_executables")
        allowed = {"of-game-server.exe"}
        if declared is not None:
            expected = {"of-mod-service.exe", "rebuild-mod-ingress.exe"}
            if set(declared) != expected or any(sums.get(name) != declared[name] for name in expected):
                raise ValueError("Invalid packaged Mod service executables")
            allowed.update(expected)
        if {p.relative_to(stage).as_posix() for p in stage.rglob("*.exe")}!=allowed or list(stage.rglob("*.py")):
            raise ValueError("Found an unexpected runtime or script")
        for required in ("of-game-server.exe","vcruntime140.dll","RUST_SERVER.md","resources/data/Item.json"):
            assert (stage/required).is_file(), required
        feature_index=json.loads((ROOT/'crates/game-server/content/feature-assets.json').read_bytes())
        assert json.loads((stage/'feature-assets/catalog.json').read_bytes())==feature_index
        for group in feature_index['packs']:
            for item in group['files']:
                assert sums['feature-assets/'+item['name']]==item['sha256']
        coverage=json.loads((stage/"NATIVE-COVERAGE.json").read_text(encoding="utf8"))
        if coverage["status"]!=("internal-candidate" if internal else "release"):
            raise ValueError("Package classification does not match the requested smoke test")
        if not internal and (coverage["protocol"]["without_rust_business_path"] or coverage["protocol"]["missing_management"]):
            raise ValueError("Release contains missing routes")
        if coverage["executable_sha256"]!=sums["of-game-server.exe"]:
            raise ValueError("Audited executable differs from the packaged executable")
        routes=json.loads(subprocess.check_output([str(stage/"of-game-server.exe"),"--list-routes"],cwd=stage,timeout=15))
        actual={r["id"] for r in routes["game"]}
        if actual!={r["id"] for r in coverage["protocol"]["routes"] if r["rust_scope"]} or sorted(routes["management"])!=coverage["protocol"]["native_management"]:
            raise ValueError("Extracted executable routes differ from the audited routes")
        original=["--legacy",str(legacy.resolve(strict=True))] if legacy else []
        subprocess.run([sys.executable,"-B",str(ROOT/"tests"/"rust_native_tls.py"),"--package",str(stage),"--manager","--handoff","--workers","28",*original],
                       cwd=stage,check=True,timeout=240)
        print(f"PASS extracted native package: {len(sums)} verified members; executable SHA256 {sums['of-game-server.exe']}")
        return {"zip":path.name,"status":coverage["status"],"zip_sha256":sha256(path.read_bytes()).hexdigest(),
                "executable_sha256":sums["of-game-server.exe"],"verified_files":len(sums),
                "resource_json_files":sum(n.startswith("resources/data/") for n in sums),
                "standalone_test_seconds":round(monotonic()-started,3),"passed":True,
                "checks":["ZIP manifest","outside-tree working directory","isolated server PATH","packaged Rust executable and resources",
                          "original TLS player client","registration challenge policy","credentials and password rotation",
                          "unknown mod fields","native join and SQL preferences","failed and delayed session promotion",
                          "FIFO native logout and resume revocation","loopback Manager and public route isolation"]}


if __name__=="__main__":
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("zip",type=Path)
    parser.add_argument("--internal-candidate",action="store_true",help="Accept an explicitly marked internal test ZIP")
    parser.add_argument("--legacy",type=Path,help="Original runtime and client fixtures for the extracted-package test")
    parser.add_argument("--report",type=Path)
    args=parser.parse_args()
    evidence=run(args.zip.resolve(strict=True),args.internal_candidate,args.legacy)
    if args.report:
        args.report.parent.mkdir(parents=True,exist_ok=True)
        args.report.write_text(json.dumps(evidence,indent=2)+"\n",encoding="utf-8")
