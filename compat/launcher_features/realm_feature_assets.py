"""Data-only realm artwork for the local r36-compatible YooAsset gateway."""
from concurrent.futures import Future, TimeoutError as FutureTimeout
from contextvars import ContextVar
from hashlib import sha256
from http.client import HTTPException
import json
import os
from pathlib import Path
import re
from tempfile import NamedTemporaryFile
from threading import Lock, Thread
from time import monotonic

SELECTION = ContextVar("realm_artwork", default=None)
ROOT = "/private/releases/"
PLAN = "/private/resource-plan"
TRANSIENT = (OSError, ValueError, TypeError, KeyError, RecursionError, HTTPException, EOFError)


def inventory():
    from hidden_character_assets import _PORTRAIT_FILES
    return {
        "hidden-role-portraits": set(_PORTRAIT_FILES),
        "phone-case-previews": {"phone-case-previews.bundle"},
        "zongzi-wheel": {"zongzi-wheel.bundle"},
    }


def enabled(group):
    selected = SELECTION.get()
    return selected is None or group in selected


def artwork(original, crc, digest):
    selected = SELECTION.get()
    if selected is None:
        return original, crc, digest
    for files in selected.values():
        if original.name in files:
            return files[original.name]
    raise FileNotFoundError(original.name)


def private_copy(root):
    # C++'s prepared hard-link cache owns a separate writable YooAsset cache.
    return (root / ".of-private-client.json").is_file() or (
        root.name.lower() == "client" and (root.parent / ".stock-ready").is_file()
        and (root.parent / "client-config.json").is_file()
    )


class StockView:
    def __init__(self, base, patch=None):
        self.base = base
        self.root, self.build, self.plaza_version = base.root, base.build, patch or base.patch

    def open(self, leaf):
        import io
        from game_dispatch import PREFIX
        if leaf == PREFIX + ".version":
            return io.BytesIO(self.plaza_version.encode("ascii"))
        try:
            return getattr(self.base, "open_stock", self.base.open)(leaf)
        except FileNotFoundError:
            # Finish outstanding downloads for the previous advertised manifest.
            return self.base.open(leaf)


def stock_fallback(base):
    from game_dispatch import Assets, PREFIX, RESOURCE_SERIES, _stock_patch
    if isinstance(base, Assets):
        return StockView(base)
    if not base or not private_copy(base.root) or not hasattr(base, "active"):
        return base
    series = RESOURCE_SERIES.get(base.build)
    version = base.plaza_version
    if not series or version in series.patches:
        return base
    try:
        # Only a receipt and matching manifest written by the local adapter can
        # select a baseline. A player's own manifest stays with the installed view.
        patch = _stock_patch(version.encode(), base.active/"ManifestFiles",
                             base.root/".of-plaza-stock", True, series)
    except (OSError, ValueError):
        return base
    return StockView(base, patch)


class Sync:
    def __init__(self, dispatch, cache=None, read=None):
        from game_dispatch import Assets
        from realm_resource_versions import remote_read
        self.lock = Lock()
        self.read = read or remote_read
        self.cache = cache or Path(os.getenv("LOCALAPPDATA") or Path.home()) / "OF_SF" / "feature-assets-v1"
        self.base = dispatch.assets
        self.native = self.base if isinstance(self.base, Assets) else None
        self.fallback = stock_fallback(self.base)
        self.legacy_art = Path(__file__).resolve().parents[1] / "resources/operator"
        self.legacy = self.base if self.native and all((self.legacy_art / n).is_file()
            for items in inventory().values() for n in items) else self.fallback
        self.next_probe = 0
        self.revision = None
        self.selected = None
        self.unsupported = False
        self.active = self.legacy
        self.pending = None
        self.hold_until = 0

    def object(self, remote, name, digest, size, crc):
        from art_bundle import validate
        dest = self.cache / digest
        if dest.is_file() and dest.stat().st_size == size:
            cached = dest.read_bytes()
            if sha256(cached).hexdigest() == digest:
                validate(cached, name, crc)
                return dest
        blob = self.read(remote, ROOT + digest, size)
        if len(blob) != size or not blob.startswith(b"UnityFS\0") or sha256(blob).hexdigest() != digest:
            raise ValueError("Feature artwork digest mismatch")
        validate(blob, name, crc)
        self.cache.mkdir(parents=True, exist_ok=True)
        with NamedTemporaryFile(dir=self.cache, delete=False) as tmp:
            name = Path(tmp.name)
            try:
                tmp.write(blob)
            except BaseException:
                tmp.close()
                name.unlink(missing_ok=True)
                raise
        try:
            os.replace(name, dest)
        finally:
            name.unlink(missing_ok=True)
        return dest

    def discover(self, remote):
        from game_dispatch import Assets
        settings = json.loads(self.read(remote, PLAN, 32768, headers={"X-OF-Resource-Plan": "plaza"}))
        if not isinstance(settings, dict):
            raise ValueError("Invalid realm feature settings")
        pointer = settings.get("feature_assets")
        if pointer is None:
            if self.native and not isinstance(self.base, Assets):
                return None, None, StockView(self.native)
            return None, None, self.legacy
        if not isinstance(pointer, dict):
            raise ValueError("Invalid realm feature pointer")
        digest = pointer["revision"]
        if pointer.get("version") != 1 or not isinstance(digest, str) or not re.fullmatch("[a-f0-9]{64}", digest) or pointer.get("url") != ROOT + digest:
            raise ValueError("Invalid realm feature index")
        if digest == self.revision or self.unsupported:
            return None
        if self.native is None:
            if not self.base or not private_copy(self.base.root):
                self.unsupported = True
                return None
            try:
                self.native = Assets(self.base.root)
            except (OSError, ValueError):
                self.unsupported = True
                return None
        raw = self.read(remote, ROOT + digest, 65536)
        if sha256(raw).hexdigest() != digest:
            raise ValueError("Invalid realm feature index digest")
        index = json.loads(raw)
        if not isinstance(index, dict) or index.get("version") != 1 or not isinstance(index.get("packs"), list):
            raise ValueError("Invalid realm feature index format")
        known, selected = inventory(), {}
        for pack in index["packs"]:
            if not isinstance(pack, dict):
                raise ValueError("Invalid realm feature pack")
            key = pack["id"]
            if key not in known:
                continue
            entries = pack["files"]
            if key in selected or pack.get("kind") != "unityfs-sprites" or not isinstance(entries, list) or len(entries) != len(known[key]):
                raise ValueError("Incomplete realm feature pack")
            files = {}
            for entry in entries:
                name, sha, size, crc = entry["name"], entry["sha256"], entry["size"], entry["unity_crc"]
                if (name not in known[key] or name in files or not isinstance(sha, str) or not re.fullmatch("[0-9a-f]{64}", sha)
                        or entry["url"] != ROOT + sha or type(crc) is not int or not 0 <= crc <= 0xffffffff
                        or type(size) is not int or not 0 < size <= 12 * 1024 * 1024):
                    raise ValueError("Unrecognized realm artwork")
                files[name] = self.object(remote, name, sha, size, crc), crc, sha
            selected[key] = files
        return selected, digest, self.native

    def probe(self, remote, future):
        try:
            future.set_result(self.discover(remote))
        except Exception as exc:
            future.set_exception(exc)

    def start(self, remote):
        with self.lock:
            if self.pending is None and monotonic() >= self.next_probe:
                self.pending = Future()
                Thread(target=self.probe, args=(remote, self.pending), daemon=True).start()
            return self.pending

    def response(self, dispatch, route, original, refresh):
        pending = self.start(dispatch.maintenance.remote)
        # Only the launcher's explicit preflight may briefly wait. Ordinary Unity discovery
        # immediately uses the last complete view while the per-session worker downloads.
        if refresh and pending and not pending.done() and not self.hold_until:
            try:
                pending.result(timeout=2)
            except (FutureTimeout, *TRANSIENT):
                pass
        with self.lock:
            now = monotonic()
            if self.pending is not None and self.pending.done() and (refresh or self.hold_until <= now):
                try:
                    staged = self.pending.result()
                except TRANSIENT:
                    staged = None
                    self.pending = None
                    self.next_probe = now + 15
                else:
                    self.pending = None
                    self.next_probe = now + 60
                if staged is not None and staged[1] != self.revision:
                    self.selected, self.revision, self.active = staged
                    dispatch.resource_plan = None
                    for view in [self.native, *dispatch.release_views.values()]:
                        if view:
                            view.plaza_config = None
            dispatch.assets = self.active
            selected = self.selected
            if refresh or self.hold_until <= now:
                self.hold_until = now + 180
        token = SELECTION.set(selected)
        try:
            status, body = original(route, refresh_resources=refresh)
            if selected is not None and (status == 503 or status == 422 and body.get("error") == "resource_plan_invalid"):
                # Unknown or modified retail source: let the installed game keep its own assets.
                dispatch.assets = self.fallback
                return original(route, refresh_resources=refresh)
            return status, body
        finally:
            SELECTION.reset(token)


def warm(dispatch):
    if dispatch.assets is None or not getattr(dispatch.maintenance, "remote", None):
        return None
    with dispatch.release_lock:
        sync = getattr(dispatch, "_realm_features", None)
        if sync is None:
            sync = dispatch._realm_features = Sync(dispatch)
    sync.start(dispatch.maintenance.remote)
    return sync


def respond(dispatch, route, original, refresh=False):
    sync = warm(dispatch) if route in ("/dispatch/region_info", "/dispatch/client_hot_update") else None
    if sync is None:
        return original(route, refresh_resources=refresh)
    return sync.response(dispatch, route, original, refresh)
