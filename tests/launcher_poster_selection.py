"""Verify a released bridge can expose the new native choices in real configuration bundles."""
from argparse import ArgumentParser
import json
from pathlib import Path
import sys
from tempfile import TemporaryDirectory
from zipfile import ZipFile


def verify(bridge, legacy, samples):
    root = Path(__file__).resolve().parents[1]
    with TemporaryDirectory(prefix="of-poster-bridge-") as folder, ZipFile(bridge) as release:
        for source in release.namelist():
            if source.startswith("OverField-Server/app/"):
                target = Path(folder) / Path(source).name
                target.write_bytes(release.read(source))
        sys.path[:0] = [folder, str(legacy / "app"), str(root / "tools")]
        from plaza_assets import updated_bundle
        from realm_maintenance import SelectedFeed
        from recruit_poster_table import _parts, _text_asset
        from retail_recipe import unpack

        policy = json.loads((Path(folder) / "recruit-posters.json").read_bytes())
        for enabled in (False, True):
            feed = SelectedFeed(None)
            feed._resource_settings = lambda **_: dict(release="auto", plaza={}, poster_recruitment=enabled)
            release_id, settings = feed.resource_settings()
            assert release_id == "auto" and settings.get("poster_recruitment", False) == enabled

        def table(node):
            _, offset, length = _text_asset(node, b"Gacha")
            return {key: value for key, value, _ in _parts(bytes(node[offset:offset + length]))}

        def row(tables, group, identifier):
            return next(value for key, value, _ in _parts(tables[group])
                        if key == 1 and next(_parts(value))[1] == identifier)

        def members(group):
            return [next(_parts(value))[1] for key, value, _ in _parts(group) if key == 2]

        for sample in samples:
            raw = sample.read_bytes()
            original, _ = unpack(raw)
            old = table(original)
            unselected, _ = updated_bundle(raw, {})
            assert table(unpack(unselected)[0]) == old, sample.name
            shown, _ = updated_bundle(raw, {"poster_recruitment": True})
            current = table(unpack(shown)[0])
            selection = policy["selection"]
            chosen = dict((key, v) for key, v, _ in _parts(row(current, 1, selection["banner"])))
            assert (chosen[26], chosen[27]) == (selection["draws"], selection["group"]), sample.name
            assert row(current, 1, 2000) == row(old, 1, 2000)
            assert current[2] == old[2]
            for group, targets in policy["groups"].items():
                before = members(row(old, 3, int(group)))
                after = members(row(current, 3, int(group)))
                assert after == before + sorted(set(targets) - set(before)), (sample.name, group)
            print("PASS native configuration selection, reward groups and identical opt-out", sample.name)


if __name__ == "__main__":
    parser = ArgumentParser(description=__doc__)
    parser.add_argument("--bridge", type=Path, required=True)
    parser.add_argument("--legacy", type=Path, required=True)
    parser.add_argument("samples", nargs="+", type=Path)
    args = parser.parse_args()
    verify(args.bridge, args.legacy, args.samples)
