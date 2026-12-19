"""Run upstream protocol and transaction regressions against the rebuilt shared-input realm."""
import argparse
from pathlib import Path
import runpy
import sys

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0,str(ROOT))
import of_rebuild


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--legacy", type=Path, default=ROOT.parent / "OverField-Server")
    cli.add_argument("--build-dir", type=Path, default=ROOT / "target" / "release")
    args = cli.parse_args()
    source = args.legacy.resolve()
    of_rebuild.load_legacy(source)
    sys.path.insert(0, str(source / "tests"))
    import local_game_service
    import realm_hotpath
    import shared_input
    class SharedRealm(local_game_service.LocalGameService):
        def __init__(self, *params, **kwargs):
            super().__init__(*params, **kwargs)
            realm_hotpath.install(self, of_rebuild.library(args.build_dir, "rebuild_realm"))
            shared_input.install(self)
    local_game_service.LocalGameService = SharedRealm
    for name in ("test_native_gacha_atomicity", "test_native_shop", "test_native_mail",
                 "test_native_inventory", "test_native_scene_travel"):
        script = source / "tests" / (name + ".py")
        sys.argv = [str(script), "--resources", str(source / "resources")]
        runpy.run_path(str(script), run_name="__main__")


if __name__ == "__main__":
    main()
