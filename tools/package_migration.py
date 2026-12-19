"""Build the separate, portable offline realm migration kit."""
import argparse
from hashlib import sha256
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
from package_server import PORTABLE, ROOT, pack, read_under


def contents(legacy, _build):
    scripts = [ROOT / "tools/import_native_backup.py", ROOT / "tools/import_operator_accounts.py", ROOT / "tools/prepare_retail_overlays.py",
               ROOT / "tools/retail_recipe.py", ROOT / "tools/legacy_operations.py",
               *sorted((ROOT / "tools").glob("*_projection.py")),
               *sorted((ROOT / "tools").glob("personal_*_journal.py"))]
    for script in scripts:
        yield script.name, read_under(ROOT, script.relative_to(ROOT))
    yield "MIGRATION.md", read_under(ROOT, "tools/MIGRATION.md")
    for name in ("LICENSE", "LICENSE-of-ps.txt"):
        yield name, read_under(ROOT, name)
    # The resource compiler also produces permanent calendars for editions predating
    # that mode. Keep its program and lookup data separate from the backup reader.
    compiler_modules = ("game_dispatch.py", "plaza_assets.py", "realm_blessings.py",
                        "realm_events.py", "realm_plaza.py", "realm_permanent_events.py",
                        "realm_steam_recruit.py", "steam_recruit_catalog.json")
    catalog = {name: digest for digest, name in (line.split("  ", 1) for line in
               (PORTABLE / "legacy-files.sha256").read_text(encoding="utf-8").splitlines())}
    inputs = ["app/" + name for name in compiler_modules]
    inputs.extend(sorted(name for name in catalog if name.startswith("resources/data/") and name.endswith(".json")))
    for name in inputs:
        data = read_under(legacy, name)
        if sha256(data).hexdigest() != catalog[name]:
            raise ValueError("Resource compiler input differs from the release catalog: " + name)
        yield "retail-compiler/" + name, data


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--output", required=True, type=Path)
    cli.add_argument("--compiler", type=Path, default=ROOT.parent / "OverField-Server",
                     help="Reference resource implementation with permanent-calendar support")
    args = cli.parse_args()
    pack(args.output.absolute(), args.compiler.resolve(strict=True), None, files=contents)
