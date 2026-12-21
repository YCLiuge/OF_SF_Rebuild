"""Offline 05:00 energy reset on the disposable role from --fishing."""
from contextlib import closing
from itertools import count


def verify_rollover(pb, msg, uid, call, query, open_login):
    """Run after closing the fishing client. Each check uses a fresh native login."""
    packets = count(74000)
    day = "((CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai') - interval '5 hours')::date"
    marker = f"uid={uid} AND kind='energy_reset' AND key='11'"

    def energy(item):
        main = item.main_item
        assert main.item_id == main.base_item.item_id == 11
        return main.base_item.num

    def stored():
        raw, = query(f"""SELECT encode(payload,'hex') FROM of_native_econ_inventory
                        WHERE uid={uid} AND NOT instance AND item_key=11""")
        return pb.ItemDetail.FromString(bytes.fromhex(raw))

    def hold(amount):
        item = stored()
        item.main_item.base_item.num = amount
        query(f"""INSERT INTO of_native_econ_items(uid,instance,item_key,payload)
                  VALUES({uid},false,11,decode('{item.SerializeToString().hex()}','hex'))
                  ON CONFLICT(uid,instance,item_key) DO UPDATE SET payload=excluded.payload""")

    def marked_today():
        assert query(f"SELECT value=to_char({day},'YYYY-MM-DD') FROM of_native_recovery WHERE {marker}") == ["t"]

    def age(days):
        marked_today()
        query(f"UPDATE of_native_recovery SET value=to_char({day}-{days},'YYYY-MM-DD') WHERE {marker}")

    def rejoin(level, expected, buys=0):
        stream, _, same = open_login()
        with closing(stream):
            assert same == uid
            main, _ = call(stream, "PlayerMainData", next(packets))
            assert (main.player_id, main.level) == (uid, level)
            info, frames = call(stream, "PlayerEnergyInfo", next(packets), wire_notices=True)
            # The client can check energy locally before sending FishingReq. A late
            # repair by PlayerEnergyInfo cannot substitute for the login warehouse.
            received = []
            for kind, raw in frames:
                if kind == msg.SceneDataNotice:
                    break
                if kind == msg.PackNotice:
                    pack = pb.PackNotice.FromString(raw)
                    received.extend(energy(i) for i in pack.items if i.main_item.item_id == 11)
            else:
                raise AssertionError("missing login scene")
            assert received == [expected], ("login item 11", expected, received)
            assert (info.status, info.energy_buy_num, energy(info.energy_item)) == (pb.StatusCode_OK, buys, expected)
            assert energy(stored()) == expected
            marked_today()

    # The original fresh login must already have established a day, even
    # when the role started with the bundled 800 energy and needed no refill.
    marked_today()
    query(f"UPDATE of_native_players SET level=5 WHERE uid={uid}")
    hold(0)
    age(1)
    query(f"""INSERT INTO of_native_recovery(uid,kind,key,value)
              VALUES({uid},'recovery_buy','energy',to_char({day},'YYYY-MM-DD')||'/2')
              ON CONFLICT(uid,kind,key) DO UPDATE SET value=excluded.value""")
    rejoin(5, 620, buys=2)

    # The reconnect path may ask for BP even before PlayerMainData.
    hold(0)
    age(1)
    stream, _, same = open_login()
    with closing(stream):
        assert same == uid
        info, _ = call(stream, "PlayerEnergyInfo", next(packets))
        assert (info.status, energy(info.energy_item)) == (pb.StatusCode_OK, 620)
        assert energy(stored()) == 620
        marked_today()
    hold(619)
    rejoin(5, 619, buys=2)

    # Expiring only the purchase counter must not replenish today's spending.
    query(f"""UPDATE of_native_recovery SET value=to_char({day}-1,'YYYY-MM-DD')||'/6'
              WHERE uid={uid} AND kind='recovery_buy' AND key='energy'""")
    hold(17)
    rejoin(5, 17)
    query(f"UPDATE of_native_players SET level=50 WHERE uid={uid}")
    hold(850)
    age(3)
    rejoin(50, 850)
    hold(31)
    rejoin(50, 31)

    # A played legacy role has no reset marker. Keep same-day spending,
    # then model a genuinely older login and replenish once, up to level cap.
    query(f"DELETE FROM of_native_recovery WHERE {marker}")
    rejoin(50, 31)
    query(f"DELETE FROM of_native_recovery WHERE {marker}")
    query(f"""UPDATE of_native_players SET
              registered_at=floor(extract(epoch FROM now() - interval '7 days'))::bigint,
              last_join=floor(extract(epoch FROM now() - interval '2 days'))::bigint
              WHERE uid={uid}""")
    rejoin(50, 800)
    print("PASS login energy, level cap, independent purchases, excess, same-day reconnect and legacy migration")
