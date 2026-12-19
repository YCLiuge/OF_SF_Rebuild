"""Compare Rust domain entry points to handlers actually registered by a fresh original realm."""
from argparse import ArgumentParser
from pathlib import Path
from tempfile import TemporaryDirectory
import json
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
from of_rebuild import load_legacy
import http_coverage

def audit(legacy,binary):
    load_legacy(legacy)
    from local_game_service import LocalGameService, MsgId
    from local_identity import LocalIdentity
    from realm_admin import OPERATIONS
    names = {n:k for k,n in vars(MsgId).items() if isinstance(n,int)}
    with TemporaryDirectory(prefix="ofsf-route-audit-") as tmp:
        folder = Path(tmp)
        service = LocalGameService(LocalIdentity(folder/"identity.sqlite3"),folder,legacy/"resources",port=0)
        service.start()
        try:
            registered = {int(n):type(h).__module__ for n,h in service.handlers.items()}
        finally:
            service.stop()
    manifest=json.loads(subprocess.check_output([str(binary.resolve()),"--list-routes"],timeout=15))
    groups={entry["id"]:entry["domain"] for entry in manifest["game"]}
    records = []
    for n in sorted(registered.keys() | groups.keys()):
        records.append({"id":n,"request":names[n],"old_handler":registered.get(n),
                        "rust_scope":groups.get(n)})
    handled = sum(n in registered for n in groups)
    control=set(manifest["management"])
    return {**http_coverage.audit(manifest),"old_registered":len(registered),"with_rust_business_path":handled,
            "without_rust_business_path":len(registered)-handled,"routes":records,
            "old_management_operations":len(OPERATIONS),"old_management_with_rust_path":len(control & OPERATIONS.keys()),
            "missing_management":sorted(OPERATIONS.keys()-control),"native_management":sorted(control)}

if __name__ == "__main__":
    parser=ArgumentParser(description=__doc__)
    parser.add_argument("--legacy",type=Path,default=ROOT.parent/"OverField-Server")
    parser.add_argument("--binary",type=Path,default=ROOT/"target/release/of-game-server.exe")
    parser.add_argument("--output",type=Path,default=ROOT/"tests/results/rust-protocol-coverage.json")
    parser.add_argument("--check-complete",action="store_true",help="Fail if any registered game message has no Rust business path")
    args=parser.parse_args()
    report=audit(args.legacy,args.binary)
    args.output.parent.mkdir(parents=True,exist_ok=True)
    args.output.write_text(json.dumps(report,ensure_ascii=False,indent=2)+"\n",encoding="utf8")
    print({k:v for k,v in report.items() if isinstance(v,int)})
    if args.check_complete and (report["without_rust_business_path"] or report["missing_management"] or report["missing_http"]):
        raise SystemExit(1)
