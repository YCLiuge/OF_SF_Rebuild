"""Run the rebuilt realm with the native protocol and the original content catalog."""
import argparse
from contextlib import closing, ExitStack, nullcontext
from dataclasses import replace
import importlib.util
import os
from pathlib import Path
import sqlite3
import sys

ROOT = Path(__file__).resolve().parent
sys.path[:0] = [str(ROOT), str(ROOT / "compat")]
from supervisor.control import clear_stale_controls, endpoint_file, health, record_endpoints, state_busy, stop
from supervisor.accounts import public_profiles


def load_legacy(path):
    spec = importlib.util.spec_from_file_location("ofsf_original_supervisor", path / "of.py")
    if spec is None or spec.loader is None:
        raise ValueError("Missing OF_SF supervisor")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def library(directory, name):
    filename = (name + ".dll") if os.name == "nt" else ("lib" + name + ".so")
    return (directory / filename).resolve(strict=True)


def open_archive(args, dsn, resources):
    import archive
    if dsn:
        store = archive.Archive(library(args.build_dir, "rebuild_archive"), dsn, args.archive_connections)
        resources.callback(store.close)
        return store


def main():
    if os.name == "posix":
        os.umask(0o077)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=("start", "stop", "health", "export-archive"))
    parser.add_argument("--state", type=Path, default=ROOT / "state" / "realm")
    parser.add_argument("--legacy", type=Path, default=ROOT.parent / "OverField-Server")
    parser.add_argument("--build-dir", type=Path, default=ROOT / "target" / "release")
    parser.add_argument("--owner-panel", action="store_true")
    parser.add_argument("--input", choices=("auto", "shared", "legacy"), default="auto")
    parser.add_argument("--mod", dest="mods", action="append", type=Path, default=[],
                        help="Load an operator-selected server mod; repeat for multiple modules")
    parser.add_argument("--storage", choices=("auto", "postgresql", "sqlite"), default="auto",
                        help="Select the native storage backend for start")
    parser.add_argument("--workers", type=int, default=16)
    parser.add_argument("--connections", type=int, help="Ephemeral admission limit for this run")
    parser.add_argument("--stop-timeout", type=int, default=60, help="Seconds to wait for orderly shutdown")
    parser.add_argument("--archive-connections", type=int, choices=range(1,257), metavar="1..256", default=32)
    args = parser.parse_args()
    if not 1 <= args.workers <= 128 or (args.connections is not None and not 1 <= args.connections <= 65535):
        parser.error("Choose 1..128 workers and 1..65535 connections")
    if args.stop_timeout < 1:
        parser.error("Choose a positive stop timeout")
    legacy = load_legacy(args.legacy.resolve())
    # Preserve the original lock implementation's junction/symlink checks.
    state = args.state.absolute()
    if args.command == "stop":
        return stop(state, legacy, args.stop_timeout)
    if args.command == "health":
        return health(state, legacy)
    import archive
    import decor
    import extensions
    import management
    import realm_hotpath
    from state_lock import exclusive_state
    import local_game_service
    import realm_admin_http
    dsn = os.environ.get("OFSF_DATABASE_URL")
    if args.command == "export-archive":
        with exclusive_state(state), exclusive_state(state, purpose="profiles"), ExitStack() as resources:
            clear_stale_controls(state, legacy)
            if not dsn:
                raise ValueError("Set OFSF_DATABASE_URL to the bound PostgreSQL database")
            store = open_archive(args, dsn, resources)
            archive.export_state(state, store)
        print("Current PostgreSQL preferences exported to game.sqlite.")
        return

    with exclusive_state(state) as state, ExitStack() as resources:
        clear_stale_controls(state, legacy)
        # Public accounts can register by default. Preserve an operator's
        # explicit account policy or legacy registration policy when present.
        os.environ.setdefault("OF_ACCOUNT_REGISTRATION", os.getenv("OF_REGISTRATION", "open"))
        if args.storage == "postgresql" and not dsn:
            raise ValueError("--storage postgresql requires OFSF_DATABASE_URL")
        if args.storage == "sqlite":
            dsn = None
        realm_lib = library(args.build_dir, "rebuild_realm")
        store = open_archive(args, dsn, resources)
        original_tcp = local_game_service._TCP
        initialized = False
        layout = None
        game = None

        def bind_archive():
            nonlocal initialized, layout
            if not initialized:
                with exclusive_state(state, purpose="profiles"):
                    archive.connect_state(state, store)
                    layout = decor.connect_state(state, store)
                if store:
                    resources.callback(archive.deletion_worker(state, store))
                initialized = True

        # Verify an existing cutover before the legacy runtime opens SQLite for
        # writes. For the first cutover, wait until HTTP and game TCP both bind.
        path = state / "game.sqlite"
        if path.is_file():
            with closing(sqlite3.connect(path.as_uri() + "?mode=ro", uri=True)) as reader:
                bound = archive.binding(reader)
            if bound:
                bind_archive()

        class RealmTCP(original_tcp):
            def __init__(self, address, handler, limit):
                super().__init__(address, extensions.legacy_handler(handler, game), limit)

            def server_activate(self):
                super().server_activate()
                bind_archive()
                if store:
                    resources.callback(decor.install(game, store, layout))

        local_game_service._TCP = RealmTCP
        resources.callback(setattr, local_game_service, "_TCP", original_tcp)

        class RebuiltRealm(local_game_service.LocalGameService):
            def capacity(self, limit=None):
                if args.connections is None:
                    return super().capacity(limit)
                if limit is None:
                    return dict(super().capacity(), runtime_override=True)
                # Keep the explicit command-line admission budget for this run.
                # Operators can still save a default for the next normal start.
                with self.capacity_update_lock:
                    saved = local_game_service.realm_rules.configure(
                        self.data_dir, {"game_connections": limit}, next_start=True)
                    return dict(super().capacity(), runtime_override=True,
                                next_start_limit=saved.game_connections)

            def __init__(self, *params, **options):
                nonlocal game
                super().__init__(*params, **options)
                game = self
                realm_hotpath.install(self, realm_lib)
                if store:
                    archive.install(self, store)
                extensions.install(self, args.mods, workers=args.workers)
                compatible = not (self.remote_password or self.remote_realm or self.online_identity) and os.environ.get("OF_GAME_SEND_MODE","shared") == "shared"
                shared = args.input == "shared" or (args.input == "auto" and compatible)
                if shared:
                    import shared_input
                    shared_input.install(self, args.workers)
                if args.connections is not None:
                    if not shared and args.connections > 4096:
                        raise ValueError("More than 4096 connections requires shared input")
                    self.realm_rules = replace(self.realm_rules, game_connections=args.connections)
                    self.connection_limit = args.connections
                if args.owner_panel or os.environ.get("OF_ADMIN_PORT", "0") != "0":
                    resources.callback(management.install(self))
                print("Game input=%s, limit=%d, client preferences=%s" % (
                    "shared" if shared else "legacy", self.connection_limit,
                    "PostgreSQL" if store else "SQLite"), flush=True)

        old_listener = realm_admin_http.listener
        realm_admin_http.listener = record_endpoints(legacy, old_listener)
        resources.callback(setattr, realm_admin_http, "listener", old_listener)
        resources.callback(setattr, local_game_service, "LocalGameService", local_game_service.LocalGameService)
        local_game_service.LocalGameService = RebuiltRealm

        # serve() takes the same, non-reentrant OS lock. Hand it the lock we
        # already hold so the final worker join and PG close also precede unlock.
        def reuse_state_lock(directory, *, purpose="server"):
            if directory == state and purpose == "server":
                return nullcontext(state)
            return exclusive_state(directory, purpose=purpose)

        legacy.exclusive_state = reuse_state_lock
        legacy.create_profile_server = public_profiles(legacy.create_profile_server)
        legacy.serve(state, owner_panel=args.owner_panel)


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (ValueError, OSError, RuntimeError) as exc:
        sys.exit(str(exc))
