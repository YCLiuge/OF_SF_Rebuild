"""Compare a full national inventory redemption with the original server under the same fixtures."""
from collections import Counter
from contextlib import closing
import json
from pathlib import Path
import sqlite3
from tempfile import TemporaryDirectory
from rust_native_tls import connection


CONTENT = Path(__file__).resolve().parents[1] / "crates/game-server/content"


def quarantined_posters(legacy):
    # A repaired or visible poster must again match the original grant.
    audit = json.loads((CONTENT / "poster-client-v1.json").read_bytes())
    assert audit["version"] == 1
    audited = set(audit["no_star1"]) | set(audit["no_passive"])
    table = json.loads((legacy / "resources/data/Poster.json").read_bytes())
    hidden = {r["i_d"] for r in table["poster_illustration"]["datas"] if r.get("is_show") is not True}
    unusable = {r["i_d"] for r in table["poster_property"]["datas"]
                if not any(t.get("star") == 1 and t.get("spell_passive", 0) > 0
                           for t in r.get("poster_property_group_info", []))}
    return {r["i_d"] for r in table["poster"]["datas"]
            if r["i_d"] in audited and r.get("item_i_d") == r["i_d"]
            and r.get("illustration_i_d") in hidden and r.get("property_i_d") in unusable}


def exercise(legacy,player,dsn,pb):
    from local_identity import LocalIdentity
    from local_game_service import LocalGameService
    from test_game_realm import login,join
    from test_native_gacha import call
    from test_native_permanent_codes import redeem
    def inspect(details):
        items={}
        for raw in details:
            data=pb.ItemDetail.FromString(raw).main_item
            key=(data.WhichOneof("item"),data.item_id)
            if key[0]=="base_item":items[key]=data.base_item.num
            else:items[key]=items.get(key,0)+1
        return Counter(items)
    def live_items():
        with connection(dsn) as query:
            return inspect(bytes.fromhex(v) for v in query(f"SELECT encode(payload,'hex') FROM of_native_econ_inventory WHERE uid={player.player_id}"))
    def trigger(sock):
        sock.settimeout(45)
        result,notices=redeem(sock,"OFALLITEMS",4501)
        assert result.status==1,result
        assert redeem(sock,"OFALLITEMS",4501)[0]==result
        assert redeem(sock,"OFALLITEMS",4502)[0].status==891
        return call(sock,"GetMails",4503).mails
    with TemporaryDirectory(prefix="old-full-warehouse-") as root:
        root=Path(root);identity=LocalIdentity(root/"identity.sqlite3")
        game=LocalGameService(identity,root,legacy/"resources",port=0)
        game.start()
        try:
            slot,key=identity.create_profile("物品参照")
            sock,_,uid=login(game.port,identity.issue_ticket(slot,key))
            with closing(sock):
                join(sock)
                with closing(sqlite3.connect(root/"game.sqlite")) as db:
                    def old_items():
                        return inspect(raw for raw, in db.execute("SELECT item_detail_blob FROM items WHERE player_id=? UNION ALL SELECT item_detail_blob FROM items_s WHERE player_id=?",(uid,uid)))
                    before=old_items();mail=trigger(sock);expected=old_items()-before
        finally:
            game.stop()
    before=live_items();actual_mail=trigger(player.stream);actual=live_items()-before
    blocked = quarantined_posters(legacy)
    for poster in sorted(blocked):
        key = ("poster", poster)
        assert expected[key] == 1 and actual[key] == 0, ("quarantined poster", key, expected[key], actual[key])
        del expected[key]
    assert actual==expected,("old/new inventory delta",len(expected),len(actual),dict((expected-actual).most_common(8)),dict((actual-expected).most_common(8)))
    def bound(letters):
        return {m.title:tuple((a.item_id,a.num) for a in m.items) for m in letters if m.title.startswith("全物品兑换")}
    assert bound(actual_mail)==bound(mail)
    print(f"PASS OFALLITEMS {len(expected)} matching inventory deltas, {len(blocked)} quarantined posters, replay, mail and pet overflow")


def check_roster_rewards(legacy, fresh, dsn, pb, connect):
    from test_native_permanent_codes import redeem

    catalog = json.loads((legacy / "resources/data/Character.json").read_text(encoding="utf-8"))
    supported = json.loads((CONTENT / "all-items.json").read_bytes())["characters"]
    levels = {row["i_d"]: max(step["top_max_level"] for step in row["level_rule_info"])
              for row in catalog["level_rule"]["datas"]}
    caps = {row["i_d"]: levels[row["rule_i_d"]] for row in catalog["character"]["datas"]}
    stars = {row["i_d"]: row["star_info"] for row in catalog["character_star"]["datas"]}

    def costs(ids, roster):
        result = Counter()
        for cid in ids:
            for step in stars[cid]:
                if step["star"] > roster[cid].star:
                    result[step["item_i_d"]] += step["item_num"]
        return result

    def check_balance(uid, expected):
        rows = query(f"SELECT encode(payload,'hex') FROM of_native_econ_inventory WHERE uid={uid}")
        balance = {}
        for row in rows:
            item = pb.ItemDetail.FromString(bytes.fromhex(row)).main_item
            if item.HasField("base_item"):
                balance[item.item_id] = item.base_item.num
        assert all(balance.get(item, 0) >= count for item, count in expected.items()), expected

    with connection(dsn) as query:
        fresh.stream.close()
        rejoined, snapshot = connect(False)
        roster = {actor.character_id: actor for actor in snapshot.characters}
        check_balance(rejoined.player_id, costs(supported, roster))

        old, initial = connect(True, "badge-probe")
        uid = old.player_id
        query(f"INSERT INTO of_native_permanent_codes VALUES({uid},'OFALLITEMS')")
        active = {actor.character_id: actor for actor in initial.characters if actor.character_id in supported}
        expected = costs(active, active)
        assert max(expected.values()) > 1
        count = f"SELECT count(*) FROM of_native_econ_inventory WHERE uid={uid} AND instance"
        before = query(count)
        status, notices = redeem(old.stream, "OFALLITEMS", 4531)
        assert status.status == pb.StatusCode_OK
        assert any("晋升凭证补发" in frame.mail.title for frame in notices if isinstance(frame, pb.ReceiveMailNotice))
        check_balance(uid, expected)
        assert query(count) == before
        assert redeem(old.stream, "OFALLITEMS", 4532)[0].status == pb.StatusCode_REDEMPTION_CODE_USED

        status, notices = redeem(old.stream, "OFMAXROSTER", 4533)
        assert status.status == pb.StatusCode_OK
        updated = {item.main_item.character.character_id for frame in notices if isinstance(frame, pb.PackNotice)
                   for item in frame.items if item.main_item.HasField("character")}
        assert set(supported) <= updated
        assert redeem(old.stream, "OFMAXROSTER", 4533) == (status, [])
        assert redeem(old.stream, "OFMAXROSTER", 4534)[0].status == pb.StatusCode_REDEMPTION_CODE_USED
        old.stream.close()
        _, snapshot = connect(False, "badge-probe")
        roster = {actor.character_id: actor for actor in snapshot.characters}
        for cid in supported:
            actor = roster[cid]
            assert (actor.level, actor.max_level, actor.star, actor.exp) == (caps[cid], caps[cid], len(stars[cid]), 0)
            if cid in active:
                assert actor.equipment_presets == active[cid].equipment_presets
    print(f"PASS Rust TLS promotion catch-up and durable {len(supported)}-character cap redemption")
