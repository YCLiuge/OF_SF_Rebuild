"""Collect immutable dashboard data outside gameplay locks."""
from contextlib import closing
from functools import lru_cache
import json
import os
import platform
import sqlite3
import sys
from time import monotonic

import realm_admin
import realm_events
import realm_gacha
import realm_plaza
import realm_rules
import realm_telemetry
from realm_maintenance import Maintenance

def _setting(db, tables, name, default):
    if name in tables:
        row = db.execute(f"SELECT settings FROM {name} WHERE id=1").fetchone()
        if row:
            return json.loads(row[0])
    return default


@lru_cache(maxsize=1)
def _pool_labels():
    from realm_gacha_catalog import decorate
    return {item["id"]: item for item in decorate(realm_gacha.available())}


@lru_cache(maxsize=1)
def _plaza_labels():
    from realm_operator_forms import titled_plaza
    catalog = titled_plaza(realm_plaza.catalog(), realm_events.available())
    return {section: {row["id"]: row["name"] for row in catalog[section]} for section in ("themes","arcades")}


class _PublishedFiles(Maintenance):
    """Use the original digest/size/reparse checks; startup already created the schema."""
    def __init__(self, state):
        self.blobs = state / "release-files"


def _world_inputs(db, tables):
    import realm_maintenance
    raw = _setting(db, tables, "private_event_config", {})
    settings = _setting(db, tables, "private_gacha_config", None)
    rules = _setting(db, tables, "realm_rules", {})
    notices = []
    if "realm_notices" in tables:
        notices = [dict(r) for r in db.execute("SELECT id,title,published FROM realm_notices WHERE active=1 ORDER BY id DESC LIMIT 3")]
    release = None
    if "realm_release" in tables:
        shown = db.execute("SELECT visible FROM realm_release_visibility WHERE id=1").fetchone() if "realm_release_visibility" in tables else None
        row = db.execute("SELECT version,sha256,filename,size,notes,published FROM realm_release WHERE id=1").fetchone()
        if row and (not shown or shown[0]):
            release = dict(row, url=realm_maintenance.PATH+row["sha256"])
    return raw, settings, rules, notices, release


def _world(raw, settings, rules, notices, release):
    events, trees, plaza = raw.get("events", []), raw.get("blessings", []), raw.get("plaza", {})
    event_on = sum(bool(row.get("enabled")) for row in events)
    plaza_view = None
    if "theme" in plaza:
        labels = _plaza_labels()
        arcade = plaza.get("arcade")
        plaza_view = dict(theme_id=plaza["theme"], theme_name=labels["themes"].get(plaza["theme"], f"主题 {plaza['theme']}"),
                          arcade_name=labels["arcades"].get(arcade, "关闭") if arcade else "关闭",
                          activities_count=len(plaza.get("activities", [])), opens_at=plaza.get("opens_at"),
                          closes_at=plaza.get("closes_at"))
    pools = (realm_gacha.defaults() if settings is None else settings).get("pools", [])
    labels = _pool_labels()
    active = []
    for pool in pools:
        if pool.get("enabled"):
            meta = labels.get(pool["id"], {})
            active.append(dict(id=pool["id"], name=meta.get("name") or f"卡池 {pool['id']}",
                               actor=meta.get("actor") or "", kind=meta.get("kind") or "", pity=pool.get("pity")))
    rules = realm_rules.RealmRules(**rules)
    return dict(enabled_pools=active, configured_pools=len(pools), recent_notices=notices, release=release,
                events=dict(total=len(events), enabled=event_on, disabled=len(events)-event_on),
                blessings=dict(total=len(trees), enabled=sum(bool(r.get("enabled")) for r in trees)), plaza=plaza_view,
                rules=dict(uid_start=rules.uid_start, public_range=[rules.public_min,rules.public_max],
                           world_range=[rules.world_min,rules.world_max], mp_team_members=rules.mp_team_members,
                           home_furniture_limit=rules.home_furniture_limit, monster_gift_percent=rules.monster_gift_percent))


def _counts(db, tables, queries):
    return {key: db.execute(f"SELECT COUNT(*) FROM {table} {condition}").fetchone()[0] if table in tables else 0
            for key, table, condition in queries}


def survey(game, state, capacity, directory, generation):
    from local_game_wire import RealmSenders
    auth, disk = state/"identity.sqlite3", state/"game.sqlite"
    with closing(sqlite3.connect(auth.as_uri()+"?mode=ro", uri=True, timeout=1)) as db:
        db.row_factory = sqlite3.Row
        db.execute("BEGIN")
        tables = realm_telemetry._table_set(db)
        counts = _counts(db, tables, (("active_notices","realm_notices","WHERE active=1"),
                         ("mail_batches","realm_mail_batches",""), ("active_codes","realm_reward_codes","WHERE enabled=1"),
                         ("total_codes","realm_reward_codes","")))
        inputs = _world_inputs(db, tables)
    world = _world(*inputs)
    if world["release"]:
        # File verification is outside both gameplay and database locks.
        try:
            _PublishedFiles(state).verified_stream(world["release"]).close()
        except (OSError, ValueError):
            world["release"] = None
    with closing(sqlite3.connect(disk.as_uri()+"?mode=ro", uri=True, timeout=1)) as db:
        db.execute("BEGIN")
        counts.update(_counts(db, realm_telemetry._table_set(db), (
            ("pending_reports","realm_reports","WHERE coalesce(resolved,0)=0"), ("resolved_reports","realm_reports","WHERE coalesce(resolved,0)=1"),
            ("photos","realm_photos",""), ("gm_grants","gm_grants",""), ("gacha_draws","gacha_record",""))))
    sizes = dict(game_bytes=realm_telemetry._file_size(disk), wal_bytes=realm_telemetry._file_size(state/"game.sqlite-wal"),
                 identity_bytes=realm_telemetry._file_size(auth))
    sizes["total_bytes"] = sum(sizes.values())
    bind = os.environ.get("OF_BIND", "127.0.0.1")
    stats = getattr(game, "rebuild_archive_stats", None)
    runtime = dict(pid=os.getpid(), uptime_seconds=int(monotonic()-realm_telemetry.BOOT_MONOTONIC),
                   python=sys.version.split()[0], sqlite=sqlite3.sqlite_version, platform=f"{platform.system()} {platform.machine()}",
                   registration=os.environ.get("OF_ACCOUNT_REGISTRATION") or ("open" if bind=="127.0.0.1" else "closed"),
                   bind=bind, http_port=int(os.environ.get("OF_HTTP_PORT","18881")), game_port=int(os.environ.get("OF_GAME_PORT","11033")),
                   admin_port=int(os.environ.get("OF_ADMIN_PORT") or 0), read_workers=int(os.environ.get("OF_INVENTORY_READ_WORKERS") or 0),
                   wal_readers=int(os.environ.get("OF_GAME_WAL_READERS") or 4), send_mode=os.environ.get("OF_GAME_SEND_MODE","shared"),
                   send_shards=RealmSenders.configured_shards(), db_sync=os.environ.get("OF_GAME_DB_SYNCHRONOUS","FULL").upper(),
                   db_cache_mib=round(int(os.environ.get("OF_GAME_DB_CACHE_KIB") or 32768)/1024),
                   implementation="OF_SF_Rebuild", input_mode="shared" if getattr(game,"_shared_input_installed",False) else "legacy",
                   preference_backend="PostgreSQL" if stats else "SQLite")
    if stats:
        try:
            runtime["archive_stats"] = stats()
        except (OSError, RuntimeError):
            runtime["archive_stats"] = {"available": False}
    input_stats = getattr(getattr(game, "listener", None), "input_stats", None)
    if input_stats:
        runtime["input_stats"] = input_stats()
    if hasattr(game, "extension_packets"):
        runtime["native_handler_count"] = len(game.handlers)
        runtime["mod_routes"] = [
            dict(plugin=name, request_id=request, reply_id=reply)
            for request, (name, _, reply) in sorted(game.extension_packets.items())
        ]
    return dict(status=realm_admin.status(state), capacity=capacity(None) if capacity else game.capacity(),
                runtime=runtime, storage=sizes, counts=counts, world=world,
                recent_players=directory.page(state, {"limit":8}, generation)["accounts"])
