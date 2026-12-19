"""Full-save and ordinary inscriptions over the disposable game gateway."""
from itertools import count

from rust_native_tls import connection


def exercise(connect, dsn, pb):
    from test_game_realm import MsgId
    from test_native_events import rpc

    seq = count(34700)
    with connection(dsn) as sql:
        for name, rewards in (
            ("R-THREE", '{"101":20000,"205":20,"206":20,"20001":3}'), ("R-UP", '{"20001":2}'),
            ("R-CAP", '{"20001":19}'), ("R-OTHER", '{"20002":1}'),
            ("R-MORE", '{"20002":2}'),
        ):
            sql(f"INSERT INTO of_native_codes(code,kind,quota,rewards) "
                f"VALUES('{name}','redemption',0,'{rewards}')")

        def call(name, packet=None, **fields):
            return rpc(peer.stream, name, packet or next(seq),
                       notices={MsgId.PackNotice: pb.PackNotice}, **fields)

        def redeem(code, packet=None):
            result, notes = call("UseRedemptionCode", packet, code=code)
            assert result.status == 1, (code, result.status)
            return [(m.inscription.inscription_id, m.inscription.level) for n in notes
                    for item in n.items for m in [item.main_item] if m.HasField("inscription")]

        def snapshot():
            rows = sql(f"SELECT encode(payload,'hex') FROM of_native_econ_inventory "
                       f"WHERE uid={uid} AND NOT instance AND item_key BETWEEN 20001 AND 20410")
            return {m.inscription.inscription_id: (m.inscription.level, m.inscription.weapon_instance_id)
                    for raw in rows for m in [pb.ItemDetail.FromString(bytes.fromhex(raw)).main_item]
                    if m.HasField("inscription")}

        def purse():
            return sql(f"SELECT encode(payload,'hex') FROM of_native_econ_inventory "
                       f"WHERE uid={uid} AND NOT instance AND item_key IN(101,205,206) ORDER BY item_key")

        def marker():
            return sql(f"SELECT value FROM of_native_recovery WHERE uid={uid} "
                       "AND kind='full_progress' AND key='effects-v1'")

        def put(stone, level):
            entry = pb.ItemDetail()
            entry.main_item.item_id = entry.main_item.inscription.inscription_id = stone
            entry.main_item.item_tag = pb.EBagItemTag_Inscription
            entry.main_item.inscription.level = level
            sql(f"INSERT INTO of_native_econ_items VALUES({uid},false,{stone},"
                f"decode('{entry.SerializeToString().hex()}','hex')) ON CONFLICT(uid,instance,item_key) "
                f"DO UPDATE SET payload=excluded.payload")

        for mode in ("ordinary", "redeem", "legacy"):
            account = "stone-" + mode
            peer, _ = connect(True, account)
            uid = peer.player_id
            assert not marker()
            assert redeem("R-THREE") == [(20001, 3)]
            result, _ = call("WeaponInscriptionInlaid", weapon_instance_id=1, inscription_id=20001)
            assert result.status == 1, result
            assert snapshot()[20001] == (3, 1)
            before = purse()
            packet = next(seq)
            assert redeem("R-UP", packet) == [(20001, 5)]
            call("UseRedemptionCode", packet, code="R-UP")
            assert snapshot()[20001] == (5, 1) and purse() == before
            put(20003, 12)  # higher custom level
            put(20004, 2)
            stock = snapshot()
            if mode == "ordinary":
                assert redeem("R-CAP") == [(20001, 10)]
                assert not marker()
            else:
                sql(f"INSERT INTO of_native_badge_pages VALUES ({uid},2,ARRAY[999999,1]::bigint[]) "
                    f"ON CONFLICT(uid,page) DO UPDATE SET nodes=excluded.nodes")
                if mode == "legacy":
                    sql(f"INSERT INTO of_native_permanent_codes VALUES({uid},'OFFULLSAVE')")
                    peer.stream.close()
                    peer, _ = connect(False, account)
                else:
                    assert (20001, 10) in redeem("OFFULLSAVE")
                assert marker() == ["1"]
                assert sql(f"SELECT 31=ANY(nodes) AND 999999=ANY(nodes) FROM of_native_badge_pages "
                           f"WHERE uid={uid} AND page=2") == ["t"]
            after = snapshot()
            assert stock.keys() == after.keys(), (stock, after)
            assert after[20001] == (10, 1) and after[20003] == (12, 0)
            assert after[20004] == ((2 if mode == "ordinary" else 10), 0)
            assert purse() == before, "upgrades must not pay an installation fee"
            other = 1 if mode == "ordinary" else 10
            assert redeem("R-OTHER") == [(20002, other)]
            assert redeem("R-MORE") == ([(20002, 3)] if mode == "ordinary" else [])
            peer.stream.close()
            current = snapshot()
            peer, _ = connect(False, account)
            assert snapshot() == current and purse() == before
            assert call("WeaponInscriptionRemove", weapon_instance_id=1)[0].status == 1
            assert snapshot()[20001] == (10, 0)
            peer.stream.close()
    print("PASS rune batches, caps, bindings, ordinary vs live and imported full saves, pages, reconnect")
