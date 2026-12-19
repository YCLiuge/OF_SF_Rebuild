"""PostgreSQL authority for the five native private-home decoration anchors."""
from contextlib import closing
from hashlib import blake2s
import sqlite3
from threading import Event, Thread


def call(store, action, **params):
    return store.call("decor", command=dict(action=action, **params))


def page(store):
    slot, pos = "", 0
    while rows := call(store, "page", slot=slot, position=pos):
        yield from rows
        slot, pos, _ = rows[-1]


def connect_state(state, store):
    """Run once under both state locks before admitting players, after the archive bind."""
    from archive import table
    from proto import net_pb2 as pb
    path = state / "game.sqlite"
    if not store and not path.exists():
        return None
    with closing(sqlite3.connect(path)) as db:
        marker = (db.execute("SELECT realm FROM rebuild_room_decor WHERE id=1").fetchone()
                  if table(db, "rebuild_room_decor") else None)
        intent = (db.execute("SELECT realm FROM rebuild_room_decor_import WHERE id=1").fetchone()
                  if table(db, "rebuild_room_decor_import") else None)
        if not store:
            if marker or intent:
                raise RuntimeError("This home layout requires its bound PostgreSQL database")
            return None
        if any(row and row[0] != store.realm for row in (marker, intent)):
            raise RuntimeError("Unexpected home layout binding")
        if not marker:
            # Fence legacy writers before the first PG transaction. If startup
            # stops at any point, a legacy binary cannot change the frozen source.
            with db:
                db.execute("CREATE TABLE IF NOT EXISTS rebuild_room_decor_import(id INTEGER PRIMARY KEY CHECK(id=1), realm TEXT NOT NULL)")
                db.execute("INSERT OR IGNORE INTO rebuild_room_decor_import VALUES(1,?)", (store.realm,))
                db.execute("""CREATE TABLE IF NOT EXISTS player_kv (
                    player_id INTEGER NOT NULL, ns TEXT NOT NULL, k TEXT NOT NULL, v BLOB,
                    PRIMARY KEY(player_id, ns, k), FOREIGN KEY(player_id) REFERENCES players(player_id) ON DELETE CASCADE)""")
                for verb, guard in (("INSERT", "NEW.ns='room_decor'"),
                                    ("UPDATE", "OLD.ns='room_decor' OR NEW.ns='room_decor'"),
                                    ("DELETE", "OLD.ns='room_decor'")):
                    db.execute(f"""CREATE TRIGGER IF NOT EXISTS rebuild_decor_{verb} BEFORE {verb} ON player_kv
                        WHEN {guard} BEGIN SELECT RAISE(ABORT,'room decor is managed in PostgreSQL'); END""")
        ready = call(store, "prepare")
        if marker and not ready:
            raise RuntimeError("PostgreSQL home layout differs from the activated realm")
        if not ready:
            if table(db, "player_kv"):
                query = """SELECT s.slot,v.k,v.v FROM player_kv v LEFT JOIN private_slots s USING(player_id)
                           WHERE v.ns='room_decor' ORDER BY s.slot,v.k"""
                stmt = db.execute(query)
                while rows := stmt.fetchmany(128):
                    batch = []
                    for slot, key, blob in rows:
                        item = pb.RoomDecorData.FromString(blob)
                        if not slot or not item.pos_id or str(item.pos_id) != key or not item.item_id or item.item_id != item.decor_id:
                            raise ValueError("Invalid stored home decoration or missing owner")
                        batch.append((slot, item.pos_id, blob.hex()))
                    call(store, "import", rows=batch)
            call(store, "ready")
        # A restarted original binary is blocked at its old writer. The export
        # command drops the guards and materializes all current anchors atomically.
        if not marker:
            with db:
                db.execute("CREATE TABLE IF NOT EXISTS rebuild_room_decor(id INTEGER PRIMARY KEY CHECK(id=1), realm TEXT NOT NULL)")
                db.execute("INSERT INTO rebuild_room_decor VALUES(1,?)", (store.realm,))
                db.execute("DROP TRIGGER rebuild_decor_DELETE")
                db.execute("DELETE FROM player_kv WHERE ns='room_decor'")
                db.execute("DELETE FROM rebuild_room_decor_import")
        layouts = {}
        for slot, pos, raw in page(store):
            layouts.setdefault(slot, {})[pos] = bytes.fromhex(raw)
        return layouts


def export_state(db, store):
    """The supervisor holds the state locks and the enclosing SQLite export transaction."""
    from archive import table
    active = (db.execute("SELECT realm FROM rebuild_room_decor WHERE id=1").fetchone()
              if table(db, "rebuild_room_decor") else None)
    intent = (db.execute("SELECT realm FROM rebuild_room_decor_import WHERE id=1").fetchone()
              if table(db, "rebuild_room_decor_import") else None)
    if not active and not intent:
        return
    if any(row and row[0] != store.realm for row in (active, intent)):
        raise RuntimeError("Unexpected home layout binding")
    db.execute("DROP TRIGGER IF EXISTS rebuild_decor_INSERT")
    db.execute("DROP TRIGGER IF EXISTS rebuild_decor_UPDATE")
    db.execute("DROP TRIGGER IF EXISTS rebuild_decor_DELETE")
    if intent:
        db.execute("DELETE FROM rebuild_room_decor_import")
    if not active:
        # Admission never opened. The intact frozen SQLite rows are the source.
        return
    db.execute("DELETE FROM player_kv WHERE ns='room_decor'")
    for slot, pos, raw in page(store):
        written = db.execute("""INSERT INTO player_kv(player_id,ns,k,v)
            SELECT player_id,'room_decor',?,? FROM private_slots WHERE slot=?""", (str(pos),bytes.fromhex(raw),slot))
        if written.rowcount != 1:
            raise ValueError("Restored home layout has no owning slot")
    db.execute("DELETE FROM rebuild_room_decor")


def validate(session, request, legacy, pb, res):
    if session.dungeon[0] or session.scene_id != legacy.HOME or legacy.owner_for(session.channel_id) != session.player_id:
        return pb.StatusCode_BAD_REQ
    if not request.decor_list:
        return pb.StatusCode_BAD_REQ
    table = res.index("HomeItem", "room_decor")
    positions, owned = set(), set()
    for item in request.decor_list:
        pos, key = item.pos_id, item.decor_id
        if pos in positions or key != item.item_id:
            return pb.StatusCode_BAD_REQ
        if key:
            if not legacy.valid_slot(key, pos):
                return pb.StatusCode_BAD_REQ
            if key not in owned and not legacy.owns_decor(session.player_id, key):
                return pb.StatusCode_ITEM_NOT_ENOUGH
            owned.add(key)
        elif not any(legacy.valid_slot(template, pos) for template in table):
            return pb.StatusCode_BAD_REQ
        positions.add(pos)
    return pb.StatusCode_OK


def install(game, store, layouts):
    from local_game_service import MsgId, pb
    import private_room_decor as legacy
    from private_request import _remember
    from utils import db
    from utils.res_loader import res

    previous, old_fill = game._dispatch, legacy.fill
    unresolved, inflight = {}, {}
    wake, stop = Event(), Event()

    def forget(slot):
        with game.scene_lock:
            layouts.pop(slot, None)
            unresolved.pop(slot, None)
            inflight.pop(slot, None)

    def fill(session, data):
        if session.scene_id != legacy.HOME or session.dungeon[0]:
            return
        owner = legacy.owner_for(session.channel_id)
        row = db.conn.execute("SELECT slot FROM private_slots WHERE player_id=?", (owner,)).fetchone() if owner else None
        if row:
            if row[0] in unresolved:
                raise RuntimeError("Awaiting home layout recovery")
            items = layouts.get(row[0], {})
            for pos in sorted(items, key=str):
                data.room_decor_list.add().ParseFromString(items[pos])

    def recover():
        while not stop.is_set():
            wake.wait()
            wake.clear()
            if stop.is_set():
                break
            with game.scene_lock:
                todo = tuple(unresolved.items())
            retry = False
            for slot, marker in todo:
                try:
                    values = {p: bytes.fromhex(v) for p, v in call(store, "read", slot=slot)}
                except RuntimeError:
                    retry = True
                    continue
                with game.scene_lock:
                    if unresolved.get(slot) is marker:
                        old = layouts.get(slot, {})
                        notice = pb.RoomDecorNotice(status=pb.StatusCode_OK)
                        for pos in sorted(set(old) | set(values)):
                            if old.get(pos) == values.get(pos):
                                continue
                            delta = notice.decor_list.add(pos_id=pos)
                            if pos in values:
                                delta.ParseFromString(values[pos])
                        if values:
                            layouts[slot] = values
                        else:
                            layouts.pop(slot, None)
                        del unresolved[slot]
                        if notice.decor_list:
                            game._broadcast_scene(marker, MsgId.RoomDecorNotice, notice)
                            game._publish_pending()
            if retry and not stop.wait(1):
                wake.set()

    def dispatch(session, msg_id, packet, body):
        if msg_id != MsgId.SetRoomDecorReq or not session.logged_in:
            return previous(session, msg_id, packet, body)
        reply = pb.SetRoomDecorRsp()
        request = pb.SetRoomDecorReq.FromString(body)
        key = ("SetRoomDecor", packet, blake2s(body).digest())
        turn = None
        with game.lock:
            if not session.running or getattr(session, "purged", False) or game.active.get(session.slot) is not session:
                return
            room = (session.scene_id, session.channel_id)
            receipts = getattr(session, "mutation_receipts", {})
            if getattr(session, "action_challenge", False):
                reply.status = pb.StatusCode_PLAYER_OPERATION_LOCKED
            elif packet and key in receipts:
                reply.ParseFromString(receipts[key])
                session.send(MsgId.SetRoomDecorRsp, reply, packet)
                game._publish_pending()
                return
            elif session.slot in unresolved or session.slot in inflight:
                reply.status = pb.StatusCode_FAIL
            else:
                reply.status = validate(session, request, legacy, pb, res)
                if reply.status == pb.StatusCode_OK:
                    turn = inflight[session.slot] = object()
        if reply.status == pb.StatusCode_OK:
            changed = [(item.pos_id,item.SerializeToString() if item.item_id else None) for item in request.decor_list]
            try:
                call(store, "change", slot=session.slot, rows=[(p,v.hex() if v is not None else None) for p,v in changed])
            except RuntimeError:
                # A lost response may follow a real commit. Reload authority before
                # subsequent mutations/snapshots, and never acknowledge an unknown outcome.
                with game.scene_lock:
                    if inflight.get(session.slot) is turn:
                        unresolved[session.slot] = room
                    reply.status = pb.StatusCode_FAIL
                wake.set()
        with game.scene_lock:
            if reply.status == pb.StatusCode_OK and (
                inflight.get(session.slot) is not turn or getattr(session, "purged", False)
            ):
                reply.status = pb.StatusCode_FAIL
            if turn is not None and inflight.get(session.slot) is turn:
                del inflight[session.slot]
            if reply.status == pb.StatusCode_OK:
                items = layouts.setdefault(session.slot, {})
                for pos, value in changed:
                    if value is None:
                        items.pop(pos, None)
                    else:
                        items[pos] = value
                if not items:
                    layouts.pop(session.slot, None)
                # Owner may have disconnected during PG commit. Publish to current
                # occupants of the original home; this view also covers late joiners.
                notice = pb.RoomDecorNotice(status=pb.StatusCode_OK, decor_list=request.decor_list)
                game._broadcast_scene(room, MsgId.RoomDecorNotice, notice)
                if packet:
                    _remember(session, "mutation_receipts", key, reply.SerializeToString(), 64)
            if session.running:
                session.send(MsgId.SetRoomDecorRsp, reply, packet)
            game._publish_pending()

    game._dispatch, legacy.fill, store.on_slot_removed = dispatch, fill, forget
    helper = Thread(target=recover,name="room-decor-recovery",daemon=True)
    helper.start()
    def close():
        stop.set()
        wake.set()
        helper.join()
        if legacy.fill is fill:
            legacy.fill = old_fill
        if game._dispatch is dispatch:
            game._dispatch = previous
        if getattr(store, "on_slot_removed", None) is forget:
            del store.on_slot_removed
    return close
