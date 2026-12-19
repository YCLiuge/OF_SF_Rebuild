"""Native preferences distributed by authenticated slot; progress-dependent defaults use the legacy snapshot."""
from contextlib import closing, contextmanager
import ctypes as c
import json
import logging
import sqlite3
from threading import Event, Thread
import uuid


class Archive:
    def __init__(self, library, dsn, pool_size=32):
        self.lib = lib = c.CDLL(str(library))
        for name, result, args in (
            ("archive_open", c.c_void_p, [c.c_char_p, c.c_uint32]),
            ("archive_call", c.c_void_p, [c.c_void_p, c.c_char_p, c.c_char_p]),
            ("archive_free_reply", None, [c.c_void_p]),
            ("archive_close", None, [c.c_void_p]),
        ):
            function = getattr(lib, name)
            function.restype, function.argtypes = result, args
        self.handle = lib.archive_open(dsn.encode(), pool_size)
        if not self.handle:
            raise RuntimeError("PostgreSQL archive connection failed")

    def close(self):
        if self.handle:
            self.lib.archive_close(self.handle)
            self.handle = None

    def call(self, op, **data):
        request = json.dumps(dict(op=op, **data), ensure_ascii=False, separators=(",", ":")).encode()
        ptr = self.lib.archive_call(self.handle, self.realm.encode("ascii"), request)
        if not ptr:
            raise RuntimeError("Invalid archive call")
        try:
            reply = json.loads(c.string_at(ptr))
        finally:
            self.lib.archive_free_reply(ptr)
        if "error" in reply:
            raise RuntimeError("PostgreSQL archive error " + reply["error"])
        return reply["value"]


def table(db, name):
    return db.execute("SELECT 1 FROM sqlite_master WHERE type='table' AND name=?", (name,)).fetchone()


def binding(db):
    if table(db, "rebuild_archive"):
        return db.execute("SELECT realm, ready FROM rebuild_archive WHERE id=1").fetchone()


def connect_state(state, store):
    """Called with the supervisor lock before sockets open. A crash can restart the initial copy."""
    path = state / "game.sqlite"
    if not path.exists() and store is None:
        return
    with closing(sqlite3.connect(path)) as db:
        row = binding(db)
        if store is None:
            if row:
                raise RuntimeError("This realm requires OFSF_DATABASE_URL, or an offline export-archive")
            return
        if row is None:
            with db:
                db.execute("CREATE TABLE IF NOT EXISTS rebuild_archive(id INTEGER PRIMARY KEY CHECK(id=1), realm TEXT NOT NULL, ready INTEGER NOT NULL)")
                row = (uuid.uuid4().hex, 0)
                db.execute("INSERT INTO rebuild_archive VALUES (1,?,?)", row)
        store.realm, active = row
        ready = store.call("bind", create=not active)
        if active and not ready:
            raise RuntimeError("The PostgreSQL archive does not match this activated realm")
        if not ready:
            if table(db, "private_archive"):
                if db.execute("SELECT 1 FROM private_archive a LEFT JOIN private_slots s USING(player_id) WHERE s.slot IS NULL LIMIT 1").fetchone():
                    raise ValueError("Archive contains entries without an owning slot")
                source = db.execute("SELECT s.slot,a.key,a.value FROM private_archive a JOIN private_slots s USING(player_id)")
                while rows := source.fetchmany(128):
                    store.call("import", rows=rows)
            store.call("ready")
        with db:
            db.execute("CREATE TABLE IF NOT EXISTS private_slots(player_id INTEGER PRIMARY KEY AUTOINCREMENT, slot TEXT NOT NULL UNIQUE)")
            db.execute("""CREATE TABLE IF NOT EXISTS private_archive(
                          player_id INTEGER NOT NULL, key TEXT NOT NULL, value TEXT NOT NULL,
                          PRIMARY KEY(player_id,key)) WITHOUT ROWID""")
            # An older binary can open a stopped realm without reading our binding.
            # Refuse its stale preference writes until the operator exports the domain.
            for verb in ("INSERT", "UPDATE"):
                db.execute(f"""CREATE TRIGGER IF NOT EXISTS rebuild_archive_guard_{verb} BEFORE {verb} ON private_archive
                               BEGIN SELECT RAISE(ABORT,'Run offline export-archive before writing preferences with the legacy server'); END""")
            db.execute("CREATE TABLE IF NOT EXISTS rebuild_archive_deleted(slot TEXT PRIMARY KEY)")
            db.execute("""CREATE TRIGGER IF NOT EXISTS rebuild_archive_delete AFTER DELETE ON private_slots
                          BEGIN INSERT OR IGNORE INTO rebuild_archive_deleted VALUES(OLD.slot); END""")
            db.execute("UPDATE rebuild_archive SET ready=1 WHERE id=1")


def purge_deleted(state, store):
    # The old authority commits the tombstone with the account deletion. Only
    # acknowledge it locally after the PG side has confirmed the erasure.
    with closing(sqlite3.connect(state / "game.sqlite", timeout=2)) as db:
        for slot, in db.execute("SELECT slot FROM rebuild_archive_deleted LIMIT 64").fetchall():
            if db.execute("SELECT 1 FROM private_slots WHERE slot=?", (slot,)).fetchone():
                raise RuntimeError("Deleted archive slot has been reassigned")
            store.call("remove_slot", slot=slot)
            forget = getattr(store, "on_slot_removed", None)
            if forget:
                try:
                    forget(slot)
                except Exception:
                    logging.getLogger(__name__).exception("Could not invalidate the removed slot's home layout")
            with db:
                db.execute("DELETE FROM rebuild_archive_deleted WHERE slot=?", (slot,))


def deletion_worker(state, store):
    stop = Event()
    def work():
        while not stop.is_set():
            try:
                purge_deleted(state, store)
            except (OSError, sqlite3.Error, RuntimeError) as error:
                logging.getLogger(__name__).warning("Archive cleanup deferred: %s", error)
            stop.wait(5)
    thread = Thread(target=work, name="archive-cleanup", daemon=True)
    thread.start()
    def close():
        stop.set()
        thread.join()
    return close


def export_state(state, store):
    """Offline rollback copies the current PG data and releases the binding in one SQLite transaction."""
    path = state / "game.sqlite"
    if not path.exists():
        raise ValueError("Missing realm database")
    with closing(sqlite3.connect(path)) as db, db:
        db.execute("BEGIN IMMEDIATE")
        row = binding(db)
        if not row or not row[1]:
            raise ValueError("No active PostgreSQL archive")
        store.realm = row[0]
        if not store.call("bind", create=False):
            raise RuntimeError("The PostgreSQL archive is incomplete")
        if table(db, "rebuild_archive_deleted"):
            for slot, in db.execute("SELECT slot FROM rebuild_archive_deleted"):
                store.call("remove_slot", slot=slot)
            db.execute("DROP TRIGGER IF EXISTS rebuild_archive_delete")
            db.execute("DROP TABLE rebuild_archive_deleted")
        db.execute("CREATE TABLE IF NOT EXISTS private_archive(player_id INTEGER NOT NULL,key TEXT NOT NULL,value TEXT NOT NULL,PRIMARY KEY(player_id,key)) WITHOUT ROWID")
        for verb in ("INSERT", "UPDATE"):
            db.execute(f"DROP TRIGGER IF EXISTS rebuild_archive_guard_{verb}")
        db.execute("DELETE FROM private_archive")
        if table(db, "private_slots"):
            for pid, slot in db.execute("SELECT player_id,slot FROM private_slots"):
                after = None
                while rows := store.call("export", slot=slot, after=after):
                    db.executemany("INSERT INTO private_archive(player_id,key,value) VALUES(?,?,?)",
                                   ((pid, k, v) for k, v in rows))
                    after = rows[-1][0]
        import decor
        decor.export_state(db, store)
        db.execute("DELETE FROM rebuild_archive WHERE id=1")


class ProgressReader:
    """Supply the PG preference to the original guide merge and quest-dependent default logic."""
    def __init__(self, reader, current):
        self.reader, self.current = reader, current

    def execute(self, stmt, params):
        if "LEFT JOIN private_archive" in stmt:
            pid, key, functional = params
            base = None
            if self.current is None or key == "BeginnerGuideKey" or (functional and not self.current):
                row = self.reader.execute("SELECT v FROM player_kv WHERE player_id=? AND ns='archive' AND k=?",
                                          (pid, key)).fetchone()
                base = row[0] if row else None
            return SingleRow((self.current, base))
        return self.reader.execute(stmt, params)


class SingleRow:
    def __init__(self, row):
        self.row = row

    def fetchone(self):
        return self.row


def install(game, store):
    from local_game_service import MsgId, pb
    import private_archive as legacy
    from utils import db

    previous = game._dispatch
    special = legacy.FUNCTION_GUIDES | {legacy.BEGINNER_GUIDE, "BlessingTreeTutotal"}
    session_gate = getattr(game, "rebuild_session_gate", lambda session: game.scene_lock)

    @contextmanager
    def snapshot():
        with game.readers.borrow() as reader:
            if reader is not None:
                reader.execute("BEGIN")
                try:
                    yield reader
                finally:
                    reader.rollback()
                return
        with game.storage_lock:
            yield db.conn

    def response(session, body, setting):
        msg = (pb.SetArchiveInfoReq if setting else pb.GetArchiveInfoReq).FromString(body)
        reply = (pb.SetArchiveInfoRsp if setting else pb.GetArchiveInfoRsp)(status=pb.StatusCode_FAIL)
        key = msg.key
        if len(key.encode()) > legacy.MAX_KEY_BYTES or (setting and len(msg.value.encode()) > legacy.MAX_VALUE_BYTES):
            return reply
        value = msg.value if setting else None
        if not setting or key in special:
            current = store.call("get", slot=session.slot, key=key)
            if key in special or current is None:
                with snapshot() as reader:
                    old = legacy.get_value(session.player_id, key, ProgressReader(reader, current))
                    if not setting:
                        value = old
                    elif key in legacy.FUNCTION_GUIDES:
                        value = value or old
                    elif legacy._completed_guides(session.player_id, key, reader):
                        value = "1" if key == "BlessingTreeTutotal" else legacy._finished_value(old, value)
                    elif key == legacy.BEGINNER_GUIDE:
                        value = legacy._merge_guide_progress(old, value)
            elif not setting:
                value = current
        if setting and not store.call("put", slot=session.slot, key=key, value=value):
            return reply
        reply.status, reply.key, reply.value = pb.StatusCode_OK, key, value
        return reply

    def dispatch(session, msg_id, packet, body):
        if msg_id not in (MsgId.GetArchiveInfoReq, MsgId.SetArchiveInfoReq):
            return previous(session, msg_id, packet, body)
        setting = msg_id == MsgId.SetArchiveInfoReq
        if setting and not session.logged_in:
            raise ValueError("Request main data before settings writes")
        reply_id = MsgId.SetArchiveInfoRsp if setting else MsgId.GetArchiveInfoRsp
        kind = pb.SetArchiveInfoRsp if setting else pb.GetArchiveInfoRsp
        with session_gate(session):
            if not session.running:
                return
            frozen = getattr(session, "action_challenge", False)
        if frozen:
            reply = kind(status=pb.StatusCode_PLAYER_OPERATION_LOCKED)
        elif not setting:
            reply = game._read_archive(session, body)
        else:
            reply = response(session, body, setting)
        with session_gate(session):
            if session.running:
                if not setting and getattr(session, "action_challenge", False):
                    reply = kind(status=pb.StatusCode_PLAYER_OPERATION_LOCKED)
                session.send(reply_id, reply, packet)
                session.publish()

    game._read_archive = lambda session, body: response(session, body, False)
    game._dispatch = dispatch
    game.rebuild_archive_stats = lambda: store.call("stats")
