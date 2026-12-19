"""Paginated player directory with live activity and durable read snapshots."""
from collections import OrderedDict
from contextlib import closing
import sqlite3
from threading import Lock
from time import monotonic

import realm_telemetry

def activity(game, slots):
    # A local reference keeps a departed session valid through the sample.
    return {slot: session.last_activity_at for slot in slots if (session := game.active.get(slot)) is not None}


def live_rows(game, state, rows):
    slots = [r["account_ref"] for r in rows if r["uid"] is not None]
    durable = {}
    if slots:
        with closing(sqlite3.connect((state/"game.sqlite").as_uri()+"?mode=ro", uri=True, timeout=1)) as db:
            has_seen = db.execute("SELECT 1 FROM sqlite_schema WHERE name='referral_presence'").fetchone()
            seen = "presence.last_seen" if has_seen else "NULL"
            join = "LEFT JOIN referral_presence presence ON presence.player=p.player_id" if has_seen else ""
            placeholders = ",".join("?" for _ in slots)
            for slot, login, last_seen in db.execute(
                f"SELECT s.slot,p.last_login_time,{seen} FROM private_slots s JOIN players p USING(player_id) "
                f"{join} WHERE s.slot IN ({placeholders})", slots):
                durable[slot] = login, last_seen
    online = activity(game, [r["account_ref"] for r in rows])
    result = []
    for row in rows:
        slot = row["account_ref"]
        login, seen = durable.get(slot, (row["last_login_time"], None))
        result.append(dict(row, last_login_time=login, is_online=slot in online,
                           last_active_time=realm_telemetry.latest_activity(login, seen, online.get(slot))))
    return result


class Directory:
    """Preserve the legacy global live-activity order with a short-lived ranked window."""
    window = 100  # API limit per page; prefetch the next page as well.

    def __init__(self, game):
        self.game = game
        self.windows = OrderedDict()
        self.refresh = Lock()

    def page(self, state, data, generation):
        query = (data.get("query") or "").strip()
        offset, limit = data.get("offset", 0), data.get("limit", 40)
        base = offset // self.window * self.window
        key = generation, query, base
        with self.refresh:
            entry = self.windows.get(key)
            if entry is None or monotonic() >= entry[0]:
                # The sort considers the entire matching population. Take the
                # C-level mapping copy here and rank outside the gameplay lock.
                sessions = self.game.active.copy()
                activity = {slot: s.last_activity_at for slot, s in sessions.items()}
                data = realm_telemetry.list_accounts(state, {"query":query, "offset":base, "limit":2*self.window},
                                                     online_activity=activity)
                entry = monotonic() + 1.0, data
                self.windows[key] = entry
                if len(self.windows) > 16:
                    self.windows.popitem(last=False)
            self.windows.move_to_end(key)
            window = entry[1]
        start = offset - base
        return {"total": window["total"], "accounts": live_rows(self.game, state, window["accounts"][start:start+limit])}
