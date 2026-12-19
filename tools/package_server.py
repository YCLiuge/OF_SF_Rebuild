"""Create the Windows x64 server ZIP from approved files. Requires Python 3.11+."""
import argparse
from hashlib import sha256
from pathlib import Path, PurePosixPath
import os
import struct
from tempfile import NamedTemporaryFile
from zipfile import ZIP_DEFLATED, ZIP_STORED, ZipFile, ZipInfo

ROOT = Path(__file__).resolve().parents[1]
PORTABLE = ROOT / "tools" / "portable"
REBUILD = (
    "of_rebuild.py", "LICENSE", "LICENSE-of-ps.txt", "MODS.md", "OPERATIONS.md",
    "compat/archive.py", "compat/decor.py", "compat/extensions.py", "compat/realm_hotpath.py",
    "compat/shared_input.py", "supervisor/__init__.py", "supervisor/control.py", "supervisor/accounts.py",
    "compat/management/__init__.py", "compat/management/routes.py",
    "compat/management/directory.py", "compat/management/telemetry.py",
    "crates/storage/import_snapshot.py", "crates/storage/README.md", "crates/archive/ROOM_DECOR.md",
)
NATIVE = ("rebuild_realm.dll", "rebuild_archive.dll", "rebuild-gateway.exe", "ofsf-assets.exe")
ORIGINAL = "OverField-Server/"


def read_under(root, relative):
    path = root / relative
    if path.resolve(strict=True) != path or not path.is_file():
        raise ValueError(f"Refusing linked or missing release input {relative}")
    return path.read_bytes()


def approved_original(legacy):
    seen = set()
    for line in (PORTABLE / "legacy-files.sha256").read_text(encoding="utf-8").splitlines():
        digest, path = line.split("  ", 1)
        rel = PurePosixPath(path)
        if rel.is_absolute() or ":" in path or "\\" in path or any(
                p in ("", ".", "..") or p.startswith(".") for p in rel.parts) or path.casefold() in seen:
            raise ValueError("Invalid or repeated original release path " + path)
        seen.add(path.casefold())
        data = read_under(legacy, path)
        if sha256(data).hexdigest() != digest:
            raise ValueError("Original release input changed since review: " + path)
        yield ORIGINAL + path, data


def source_files(legacy, build):
    for name in REBUILD:
        yield "OF_SF_Rebuild/" + name, read_under(ROOT, name)
    for name in NATIVE:
        data = read_under(build, name)
        off, = struct.unpack_from("<I", data, 0x3c)
        if (data[:2] != b"MZ" or data[off:off+6] != b"PE\0\0\x64\x86" or
                struct.unpack_from("<H", data, off+24)[0] != 0x20b):
            raise ValueError("Expected a Windows x64 PE image: " + name)
        yield "OF_SF_Rebuild/target/release/" + name, data
    for name, data in approved_original(legacy):
        yield name, data
        if name == ORIGINAL + "runtime-win64/vcruntime140.dll":
            yield "OF_SF_Rebuild/target/release/vcruntime140.dll", data
    notices = read_under(PORTABLE, "RUST-NOTICES.txt")
    if notices.splitlines()[0].decode() != "Cargo.lock SHA-256 " + sha256(read_under(ROOT, "Cargo.lock")).hexdigest():
        raise ValueError("Rust dependency notices must match this Cargo.lock")
    yield "OF_SF_Rebuild/RUST-NOTICES.txt", notices
    yield "PACKAGING.md", read_under(ROOT, "PACKAGING.md")
    yield "OF-Server.cmd", b'@echo off\r\nsetlocal\r\n"%~dp0OF_SF\\OverField-Server\\runtime-win64\\python.exe" -I -B -X utf8 "%~dp0OF_SF_Rebuild\\of_rebuild.py" %*\r\nexit /b %errorlevel%\r\n'


def add(archive, name, data):
    info = ZipInfo(name, date_time=(1980, 1, 1, 0, 0, 0))
    info.create_system = 0
    already_compressed = Path(name).suffix.lower() in (".bundle", ".png", ".webp", ".zip", ".cat")
    method = ZIP_STORED if already_compressed else ZIP_DEFLATED
    archive.writestr(info, data, compress_type=method, compresslevel=1)


def pack(output, legacy, build, files=source_files):
    output.parent.mkdir(parents=True, exist_ok=True)
    if output.exists():
        raise FileExistsError(output)
    with NamedTemporaryFile(dir=output.parent, suffix=".partial", delete=False) as handle:
        temp = Path(handle.name)
    try:
        checksums = {}
        with ZipFile(temp, "w") as archive:
            for path, data in files(legacy, build):
                if path in checksums:
                    raise ValueError("Duplicate release input: " + path)
                add(archive, path, data)
                checksums[path] = sha256(data).hexdigest()
            manifest = "".join(f"{checksums[p]}  {p}\n" for p in sorted(checksums))
            add(archive, "SHA256SUMS", manifest.encode("utf-8"))
        # Publish a complete archive without replacing a concurrent builder's file.
        if os.name == "nt":
            os.rename(temp, output)
        else:
            os.link(temp, output)
    finally:
        temp.unlink(missing_ok=True)
    with output.open("rb") as saved:
        from hashlib import file_digest
        print(f"{output}  {output.stat().st_size} bytes  SHA256 {file_digest(saved, 'sha256').hexdigest()}")


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--output", required=True, type=Path)
    cli.add_argument("--legacy", type=Path, default=ROOT.parent / "OverField-Server")
    cli.add_argument("--build-dir", type=Path, default=ROOT / "target" / "release")
    args = cli.parse_args()
    pack(args.output.absolute(), args.legacy.resolve(strict=True), args.build_dir.resolve(strict=True))
