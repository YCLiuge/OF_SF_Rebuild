"""Build an optional r36 player ZIP and the matching C++ 0.7.9 bridge update."""
import argparse
from hashlib import sha256
import json
from pathlib import Path
from zipfile import ZipFile, ZIP_DEFLATED, ZipInfo

BASE_SHA = "4fddc92edf77cd586e0a646c973f1bedb4094cccd56c25feb2ee8dae81c9defe"
APP = "OverField-Server/app/"
ART = "OverField-Server/resources/operator/"
POSTERS = Path(__file__).resolve().parents[2] / "crates/game-server/content/recruit-posters.json"


def adapt(name, data):
    source = data.decode("utf-8").replace("\r\n", "\n")
    changes = {
        "of.py": [
            ("            http.game_dispatch.maintenance = SelectedFeed(selected_remote) if selected_remote else http.maintenance",
             "            http.game_dispatch.maintenance = SelectedFeed(selected_remote) if selected_remote else http.maintenance\n"
             "            from realm_feature_assets import warm\n            warm(http.game_dispatch)"),
        ],
        "game_dispatch.py": [
            ('self.private_copy = (self.root / ".of-private-client.json").is_file()',
             'from realm_feature_assets import private_copy\n        self.private_copy = private_copy(self.root)'),
            ("    def response(self, route, *, refresh_resources=False):",
             "    def response(self, route, *, refresh_resources=False):\n        from realm_feature_assets import respond\n"
             "        return respond(self, route, self._feature_base_response, refresh_resources)\n\n"
             "    def _feature_base_response(self, route, *, refresh_resources=False):"),
            ("        series = RESOURCE_SERIES[getattr(self, \"build\", BUILD)]\n        stock_bundle",
             "        poster_recruitment = bool(config and config.get(\"poster_recruitment\") is True)\n"
             "        series = RESOURCE_SERIES[getattr(self, \"build\", BUILD)]\n        stock_bundle"),
            ("        with self.plaza_lock:\n            if config == self.plaza_config:",
             "        if poster_recruitment:\n            config[\"poster_recruitment\"] = True\n"
             "        with self.plaza_lock:\n            if config == self.plaza_config:"),
            ('                if build == BUILD and hasattr(self.maintenance, "resource_release") and isinstance(assets, Assets):',
             '                if hasattr(self.maintenance, "resource_release") and isinstance(assets, Assets):'),
            ('                    if release != "auto":\n                        assets = self.resource_view(release)',
             '                    if build == BUILD and release != "auto":\n                        assets = self.resource_view(release)'),
        ],
        "realm_maintenance.py": [
            ('        return settings["release"], plaza',
             '        if settings.get("poster_recruitment") is True:\n'
             '            plaza["poster_recruitment"] = True\n'
             '        return settings["release"], plaza'),
        ],
        "plaza_assets.py": [
            ("    restore_characters(node)", "    from realm_feature_assets import enabled\n"
             '    if enabled("hidden-role-portraits"):\n        restore_characters(node)\n'
             '    if config.get("poster_recruitment") is True:\n'
             '        from recruit_poster_table import apply\n        apply(node)'),
            ("    artwork = (phone_case_assets.sprite_bundle(), *portrait_bundles())",
             "    from realm_feature_assets import enabled\n    artwork = ()\n"
             '    if enabled("phone-case-previews"):\n        artwork += (phone_case_assets.sprite_bundle(),)\n'
             '    if enabled("hidden-role-portraits"):\n        artwork += portrait_bundles()'),
            ("    if patch in TAPTAP_RESOURCES.patches or patch == BILIBILI_EVENING:\n        artwork",
             '    if enabled("zongzi-wheel") and (patch in TAPTAP_RESOURCES.patches or patch == BILIBILI_EVENING):\n        artwork'),
        ],
        "hidden_character_assets.py": [
            ("@lru_cache(maxsize=1)\ndef portrait_bundles()", "def portrait_bundles()"),
            ("        data = (folder / filename).read_bytes()", "        from realm_feature_assets import artwork\n"
             "        source, crc, digest = artwork(folder / filename, crc, digest)\n        data = source.read_bytes()"),
        ],
        "phone_case_assets.py": [
            ("@lru_cache(maxsize=1)\ndef preview_bundle()", "def preview_bundle()"),
            ('    data = (Path(__file__).resolve().parents[1] / "resources/operator/phone-case-previews.bundle").read_bytes()',
             '    from realm_feature_assets import artwork\n    source, _, digest = artwork(Path(__file__).resolve().parents[1] / "resources/operator/phone-case-previews.bundle", UNITY_CRC, BUNDLE_SHA)\n    data = source.read_bytes()'),
            ('!= BUNDLE_SHA:', '!= digest:'),
            ('    return BUNDLE_NAME, UNITY_CRC, preview_bundle()', '    from realm_feature_assets import artwork\n'
             '    _, crc, _ = artwork(Path(__file__).resolve().parents[1] / "resources/operator/phone-case-previews.bundle", UNITY_CRC, BUNDLE_SHA)\n    return BUNDLE_NAME, crc, preview_bundle()'),
        ],
        "sprite_manifest.py": [
            ("@lru_cache(maxsize=1)\ndef zongzi_wheel_bundle()", "def zongzi_wheel_bundle()"),
            ('    data = source.read_bytes()\n    if hashlib.sha256(data).hexdigest() != "d5be95fee55b6064c60d5205cd0fa3f5151ab2cda496c7d6ebec13b122b2811f":',
             '    from realm_feature_assets import artwork\n    source, crc, digest = artwork(source, 0xcd9c8adc, "d5be95fee55b6064c60d5205cd0fa3f5151ab2cda496c7d6ebec13b122b2811f")\n'
             '    data = source.read_bytes()\n    if hashlib.sha256(data).hexdigest() != digest:'),
            ('return name.encode("utf-8"), 0xcd9c8adc, data, paths', 'return name.encode("utf-8"), crc, data, paths'),
        ],
        "client_build_catalog.py": [
            ('    return (datetime(PRIVATE_RESOURCE_YEARS[edition], 1, 1) +',
             '    from realm_feature_assets import enabled\n    start = PRIVATE_RESOURCE_YEARS[edition] + (0 if enabled("hidden-role-portraits") else 2000)\n    return (datetime(start, 1, 1) +'),
            ('            if start <= year <= start + 136:', '            if start <= year <= start + 136 or start + 2000 <= year <= start + 2136:'),
        ],
    }
    if name not in changes:
        return data
    for old, new in changes[name]:
        if source.count(old) != 1:
            raise ValueError("Unrecognized r36 source layout: " + name)
        source = source.replace(old, new)
    compile(source, name, "exec")
    return source.encode()


def put(archive, name, data):
    member = ZipInfo(name)
    member.compress_type = ZIP_DEFLATED
    archive.writestr(member, data)


def build(original, dest, bridge):
    if sha256(original.read_bytes()).hexdigest() != BASE_SHA:
        raise ValueError("Expected the published r36 Windows x64 player ZIP")
    for target in (dest, bridge):
        if target.exists() or target == original:
            raise ValueError("Select a new output file: " + str(target))
        target.parent.mkdir(parents=True, exist_ok=True)
    with ZipFile(original) as old, ZipFile(dest, "x") as new, ZipFile(bridge, "x") as cpp:
        stamps = (".of-player-patch.json", "player-files.json")
        index = json.loads(old.read(stamps[1]))["files"]
        manifest = {}
        for name, expected in index.items():
            if name.startswith(ART) and name.endswith(".bundle"):
                continue
            data = old.read(name)
            if sha256(data).hexdigest() != expected:
                raise ValueError("Original file mismatch: " + name)
            if name == "OverField-Server/of.py" or name.startswith(APP) and "/" not in name[len(APP):]:
                updated = adapt(name.rsplit("/", 1)[-1], data) if name.endswith(".py") else data
                if updated != data:
                    put(cpp, name, updated)
                data = updated
            put(new, name, data)
            manifest[name] = sha256(data).hexdigest()
        for source in (Path(__file__).with_name("realm_feature_assets.py"),
                       Path(__file__).with_name("art_bundle.py"),
                       Path(__file__).with_name("recruit_poster_table.py"), POSTERS):
            name = APP + source.name
            data = source.read_bytes()
            put(new, name, data)
            put(cpp, name, data)
            manifest[name] = sha256(data).hexdigest()
        put(new, stamps[0], old.read(stamps[0]))
        put(new, stamps[1], json.dumps({"version": 1, "files": manifest}, ensure_ascii=False, sort_keys=True).encode())
    for target in (dest, bridge):
        print(sha256(target.read_bytes()).hexdigest(), target)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--r36", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--cpp-bridge", type=Path, required=True)
    args = parser.parse_args()
    build(args.r36, args.out, args.cpp_bridge)
