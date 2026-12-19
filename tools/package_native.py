"""Package the independent Windows x64 Rust authority, its runtime data and locked dependency notices."""
import argparse
from hashlib import sha256
import json
from pathlib import Path, PurePosixPath
import struct
import subprocess
import sys

sys.path.insert(0,str(Path(__file__).resolve().parent))
from package_server import PORTABLE, ROOT, pack, read_under
from protocol_coverage import audit
from http_coverage import verify_evidence


def native_notices(include_mod_service=False):
    raw = subprocess.check_output(["cargo", "metadata", "--locked", "--offline", "--format-version", "1",
                                   "--filter-platform", "x86_64-pc-windows-msvc"], cwd=ROOT)
    metadata = json.loads(raw)
    packages = {p["id"]: p for p in metadata["packages"]}
    nodes = {n["id"]: n for n in metadata["resolve"]["nodes"]}
    roots = {"of-game-server"}
    if include_mod_service:
        roots.update(("of-mod-service", "rebuild-gateway"))
    pending = [p["id"] for p in packages.values() if p["name"] in roots and not p["source"]]
    visited = set()
    while pending:
        key = pending.pop()
        if key in visited:
            continue
        visited.add(key)
        pending.extend(d["pkg"] for d in nodes[key]["deps"] if any(
            k["kind"] != "dev" for k in d["dep_kinds"]))
    texts, entries = {}, []
    for p in sorted((packages[k] for k in visited if packages[k]["source"]), key=lambda x: (x["name"], x["version"])):
        folder = Path(p["manifest_path"]).parent
        paths = [f for f in folder.iterdir() if f.is_file() and f.name.lower().startswith(
            ("licence", "license", "notice", "copying", "unlicense", "copyright"))]
        for sub in ("licenses","LICENSES"):
            if (folder/sub).is_dir():
                paths += [f for f in (folder/sub).rglob("*") if f.is_file()]
        if p.get("license_file"):
            paths.append(folder/p["license_file"])
        listed = []
        for f in sorted(set(paths)):
            data = f.read_bytes()
            digest = sha256(data).hexdigest()
            texts[digest] = data.decode("utf-8-sig", errors="replace")
            listed.append(f"{f.relative_to(folder).as_posix()} [{digest}]")
        entries.append(f"{p['name']} {p['version']} | {p.get('license') or 'see included license'} | "
                       f"{p.get('repository') or ''} | {', '.join(listed)}")
    header = ["Native Windows x64 Cargo dependencies", "Cargo.lock SHA256 " + sha256((ROOT/"Cargo.lock").read_bytes()).hexdigest()]
    full = header + [""] + entries + ["", "Included third-party license and notice texts"]
    for digest, content in sorted(texts.items()):
        full.extend(["",digest,content])
    return "\n".join(full).encode("utf-8")


def windows_x64(binary, name):
    off, = struct.unpack_from("<I", binary, 0x3c)
    if binary[:2] != b"MZ" or binary[off:off+6] != b"PE\0\0\x64\x86" or struct.unpack_from("<H",binary,off+24)[0] != 0x20b:
        raise ValueError(f"Expected a Windows x64 {name}")
    return binary


def files(legacy, build, mod_service=False):
    name = "of-game-server.exe"
    yield name, windows_x64(read_under(build, name), name)
    if mod_service:
        for name in ("of-mod-service.exe", "rebuild-mod-ingress.exe"):
            yield name, windows_x64(read_under(build, name), name)
        for name in ("crates/mod-service/README.md", "crates/mod-service/PUBLISHING.md",
                     "crates/gateway/README.md", "compat/managed-mod/README.md",
                     "tools/windows/Manage-ModServices.ps1", "tools/windows/MOD-SERVICES.md",
                     "tools/windows/mod-services.example.json", "tools/windows/Get-GameModTaskSid.ps1"):
            yield name, read_under(ROOT, name)
    registry = (ROOT/"crates/game-server/content/feature-assets.json").read_bytes()
    yield "feature-assets/catalog.json",registry
    features = json.loads(registry)
    for group in features["packs"]:
        for item in group["files"]:
            name = item["name"]
            data = read_under(legacy,"resources/operator/"+name)
            if len(data) != item["size"] or sha256(data).hexdigest() != item["sha256"] or not data.startswith(b"UnityFS\0"):
                raise ValueError(f"Feature asset differs from the reviewed artwork: {name}")
            yield "feature-assets/"+name,data
    for name in ("Install-NativeRealmMenus.ps1", "NativeRealm.ps1", "Stage-RealmRelease.ps1", "realm.example.json"):
        yield "windows/" + name, read_under(ROOT, "tools/windows/" + name)
    for guide in ("RUST_SERVER.md", "MODS.md", "OPERATIONS.md", "ARCHITECTURE.md",
                  "crates/game-server/MANAGEMENT.md", "desktop/manager/README.md"):
        yield guide, read_under(ROOT, guide)
    yield "LICENSE", read_under(ROOT,"LICENSE")
    yield "LICENSE-of-ps.txt", read_under(ROOT,"LICENSE-of-ps.txt")
    yield "RUST-NOTICES.txt", native_notices(mod_service)
    observed = {p.relative_to(legacy).as_posix() for p in (legacy/"resources/data").rglob("*") if p.is_file() and p.suffix.lower()==".json"}
    catalog = set()
    dependencies = {"runtime-win64/vcruntime140.dll":"vcruntime140.dll",
                    "runtime-win64/LICENSE.txt":"licenses/ORIGINAL-RUNTIME-LICENSE.txt"}
    dependencies.update({f"resources/swirlnoisetexture/{i}.png":f"resources/swirlnoisetexture/{i}.png" for i in range(1,5)})
    for line in (PORTABLE/"legacy-files.sha256").read_text(encoding="utf-8").splitlines():
        digest, rel = line.split("  ",1)
        path = PurePosixPath(rel)
        if path.is_relative_to(PurePosixPath("resources/data")) and path.suffix.lower() == ".json":
            name = rel
            catalog.add(name)
        elif rel in dependencies:
            name = dependencies.pop(rel)
        else:
            continue
        data = read_under(legacy,rel)
        if sha256(data).hexdigest() != digest:
            # The Windows Git checkout and the official realm ZIP use different
            # line endings for some JSON tables. Publish the catalogued bytes.
            if rel in catalog:
                lf = data.replace(b"\r\n", b"\n")
                data = lf if sha256(lf).hexdigest() == digest else lf.replace(b"\n", b"\r\n")
            if sha256(data).hexdigest() != digest:
                raise ValueError("Original runtime input changed: "+rel)
        yield name, data
    if observed!=catalog:
        raise ValueError(f"Original JSON inventory differs from the pinned catalog, missing {sorted(catalog-observed)}, unpinned {sorted(observed-catalog)}")
    if not catalog or dependencies:
        raise ValueError("Resource catalog or Microsoft runtime missing from original manifest")


def package(output, legacy, build, expected=None, internal=False,http_evidence=None, mod_service=False):
    output=output.resolve()
    if internal and not output.is_relative_to((ROOT/".local").resolve()):
        raise ValueError("Internal candidates must be written under OF_SF_Rebuild/.local")
    binary=build/"of-game-server.exe"
    validated=sha256(binary.read_bytes()).hexdigest()
    if expected and validated!=expected.lower():
        raise ValueError("Executable differs from the validated binary")
    result=audit(legacy,binary)
    missing_game=result["without_rust_business_path"]
    missing_admin=result["missing_management"]
    if not internal and (missing_game or missing_admin or result["missing_http"]):
        raise ValueError(f"Release blocked: {missing_game} original game, {len(missing_admin)} management and {len(result['missing_http'])} HTTP entries have no native route")
    metadata={"status":"internal-candidate" if internal else "release",
              "executable_sha256":validated, "protocol":result}
    if mod_service:
        metadata["mod_executables"] = {
            name: sha256(read_under(build, name)).hexdigest()
            for name in ("of-mod-service.exe", "rebuild-mod-ingress.exe")
        }
    if not internal:metadata["http_verification"]=verify_evidence(http_evidence,binary,result["http_routes"])
    def pinned(legacy,build):
        for name,data in files(legacy,build,mod_service):
            if name=="of-game-server.exe" and sha256(data).hexdigest()!=validated:
                raise ValueError("Executable changed during the route audit")
            yield name,data
        yield "NATIVE-COVERAGE.json",(json.dumps(metadata,ensure_ascii=False,indent=2)+"\n").encode("utf-8")
    pack(output,legacy,build,files=pinned)


if __name__ == "__main__":
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output",type=Path,required=True)
    parser.add_argument("--build-dir",type=Path,default=ROOT/"target"/"release")
    parser.add_argument("--legacy",type=Path,default=ROOT.parent/"OverField-Server")
    parser.add_argument("--expect-exe-sha256",help="Pin packaging to the validated release binary")
    parser.add_argument("--http-evidence",type=Path,help="Verification output from tools/verify_native_http.py for the same binary")
    parser.add_argument("--with-mod-service",action="store_true",help="Include the independent Windows realtime, content and loopback ingress services")
    parser.add_argument("--internal-candidate",action="store_true",help="Create an explicitly marked internal test ZIP under .local even if routes remain missing")
    args=parser.parse_args()
    package(args.output,args.legacy.resolve(strict=True),args.build_dir.resolve(strict=True),args.expect_exe_sha256,args.internal_candidate,args.http_evidence,args.with_mod_service)
