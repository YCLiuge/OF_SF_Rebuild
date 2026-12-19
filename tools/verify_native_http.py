"""Run release-candidate HTTP behavior checks with real accounts and disposable PostgreSQL databases."""
import argparse
from datetime import datetime, timezone
from hashlib import sha256
import json
from pathlib import Path
import subprocess
import sys
from time import monotonic

ROOT=Path(__file__).resolve().parents[1]
sys.path[:0]=[str(ROOT),str(ROOT/"tools")]
from http_coverage import surfaces
from of_rebuild import load_legacy


def main():
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("--binary",required=True,type=Path)
    p.add_argument("--legacy",type=Path,default=ROOT.parent/"OverField-Server")
    p.add_argument("--resource-root",required=True,action="append",type=Path,help="First: installed national client. Repeat for saved original release bundle directories.")
    p.add_argument("--output",required=True,type=Path)
    args=p.parse_args()
    binary=args.binary.resolve(strict=True);legacy=args.legacy.resolve(strict=True)
    load_legacy(legacy)
    expected=surfaces()
    source=sha256(binary.read_bytes()).hexdigest()
    tests=[
        (["accounts"],"rust_native_tls.py",["--manager"]),
        (["operations"],"rust_native_management.py",["--calendar",*[v for r in args.resource_root for v in ("--resource-root",str(r))],"--photos","--gifts","--drain"]),
        (["profiles"],"rust_backup.py",["--identity"]),
        (["personal"],"rust_native_teams.py",["--personal"]),
        (["retail"],"rust_retail_http.py",[]),
        (["resources"],"rust_retail_http.py",["--mount",str(args.resource_root[0]),"--slow-downloads"]),
    ]
    results=[]
    for groups,script,specific in tests:
        if sha256(binary.read_bytes()).hexdigest()!=source:raise ValueError("Candidate changed during HTTP verification")
        opts=["--server" if script=="rust_native_teams.py" else "--binary",str(binary),"--legacy",str(legacy),*specific]
        # The original embedded Windows Python uses an isolated ._pth and needs explicit repository imports.
        runner="import sys,runpy;sys.path[:0]=['tests','.'];script=sys.argv.pop(1);runpy.run_path(script,run_name='__main__')"
        start=monotonic()
        child=subprocess.run([sys.executable,"-B","-c",runner,str(ROOT/"tests"/script),*opts],cwd=ROOT,stdout=subprocess.PIPE,stderr=subprocess.STDOUT,timeout=1800)
        sys.stdout.buffer.write(child.stdout);sys.stdout.flush();child.check_returncode()
        proof=[line for line in child.stdout.decode(errors="replace").splitlines() if line.startswith("PASS ")]
        if "--drain" in specific and not any("shutdown drains" in line for line in proof):raise ValueError("Missing real transaction drain observation")
        if "--slow-downloads" in specific and not any("occupied bundle download slot" in line for line in proof):raise ValueError("Missing real transfer isolation observation")
        results.append({"suites":groups,"test":script,"options":specific,"passed":True,"elapsed_seconds":round(monotonic()-start,3),"observations":proof,
                        "routes":sorted(route for route,suite in expected.items() if suite in groups)})
    if sha256(binary.read_bytes()).hexdigest()!=source:raise ValueError("Candidate changed during HTTP verification")
    doc={"format":"of-sf-http-verification/1","executable_sha256":source,"tested_utc":datetime.now(timezone.utc).isoformat(),"checks":results}
    args.output.parent.mkdir(parents=True,exist_ok=True)
    pending=args.output.with_suffix(".tmp");pending.write_text(json.dumps(doc,ensure_ascii=False,indent=2)+"\n",encoding="utf8");pending.replace(args.output)
    print(f"PASS {len(expected)} HTTP method/path contracts across {len(tests)} native suites SHA-256 {source}")

if __name__=="__main__":main()
