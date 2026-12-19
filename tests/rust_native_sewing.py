"""SewingReq (1385) against a disposable loopback Rust realm and PostgreSQL."""
from argparse import ArgumentParser
from collections import Counter
from contextlib import closing
from hashlib import sha256
from itertools import count
import json
import os
from pathlib import Path
import secrets
import socket
import sys

from rust_manager_mod_browser import isolated_postgres
from rust_scene_federation import ROOT, database, native_process, of_rebuild, request, test_ports


UNIFORM = 4011013
PANDA = 4400013
ENERGY = 11
TICKET = 107
SEWING = 5
WEAVE_GOAL = 100310102
PROCESS_GOAL = 100310101
UNIFORM_GOAL = 140110131


def costs(row):
    amounts = Counter({row["need_item_i_d"]: row["need_item_count"]})
    for entry in row.get("spin_items", []):
        amounts[entry["item_i_d"]] += entry["item_count"]
    return amounts


def stacks(details):
    amounts = {}
    for detail in details:
        item = detail.main_item
        assert item.HasField("base_item") and item.base_item.item_id == item.item_id
        assert item.item_id not in amounts, ("duplicate stack", item.item_id)
        amounts[item.item_id] = item.base_item.num
    return amounts


class Sewing:
    def __init__(self, wire, query, data):
        self.wire = wire
        self.pb = wire.pb
        self.query = query
        self.packets = count(51001)
        self.items = {r["i_d"]: r for r in json.loads((data / "Item.json").read_bytes())["item"]["datas"]}
        self.rows = {r["i_d"]: r for r in json.loads((data / "Spin.json").read_bytes())["spin_item"]["datas"]}
        self.outfits = [r for r in self.rows.values() if self.items[r["get_item_i_d"]]["new_bag_item_tag"] == 21]
        self.visible = [r for r in self.outfits if r.get("is_show")]
        self.hidden = [r for r in self.outfits if not r.get("is_show")]
        self.processing = [r for r in self.rows.values() if r.get("new_spin_type") == 1]
        self.book = Counter()
        self.weaves = self.processed = 0
        assert (len(self.visible), len(self.hidden), len(self.processing)) == (484, 49, 38)
        assert all(r["need_formula_item_i_d"] == r["i_d"] == r["get_item_i_d"] for r in self.outfits)

    def ask(self, method, *, expect=1, repeat=False, **fields):
        """Optionally queue two identical requests before reading either reply."""
        msg = self.wire.MsgId
        packet = next(self.packets)
        body = getattr(self.pb, method + "Req")(**fields)
        frame = self.wire.encode(getattr(msg, method + "Req"), body.SerializeToString(), packet)
        self.stream.sendall(frame * (2 if repeat else 1))
        notices, prior = [], None
        for _ in range(512):
            head, data = self.wire.receive(self.stream)
            if head.msg_id == getattr(msg, method + "Rsp") and head.packet_id == packet:
                reply = getattr(self.pb, method + "Rsp").FromString(data)
                assert reply.status == expect, (method, fields, "expected", expect, "received", reply.status)
                if repeat and prior is None:
                    prior = data
                    continue
                assert prior is None or prior == data, "retransmission changed the receipt"
                return reply, notices
            if head.msg_id in (msg.PackNotice, msg.LifeAchieveNotice, msg.LifeProficiencyNotice):
                assert prior is None, "retransmission published a second mutation"
                assert head.packet_id == 0
                notices.append((head.msg_id, data))
        raise AssertionError(f"no response to {method} #{packet}")

    def login(self, http, game, credentials, first):
        action = "register" if first else "login"
        code, account = request(http, "POST", "/local/v1/accounts/" + action, credentials)
        assert code in (200, 201), code
        code, access = request(http, "POST", "/local/v1/accounts/launch",
                               {"slot": account["slot"], "ticket": account["ticket"]})
        assert code in (200, 201), code
        self.stream, _, uid = self.wire.login(game, access["ticket"])
        assert first or uid == self.uid
        self.uid = uid
        self.stream.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        return closing(self.stream)

    def store(self, balances, outfits=()):
        rows = []
        for key in [*balances, *outfits]:
            template = self.items[key]
            detail = self.pb.ItemDetail(extra_quality=template.get("quality", 0))
            m = detail.main_item
            m.item_id, m.item_tag = key, template["new_bag_item_tag"]
            if key in balances:
                assert m.item_tag != 21
                m.base_item.item_id, m.base_item.num = key, balances[key]
            else:
                assert m.item_tag == 21
                m.outfit.outfit_id = key
                slot = m.outfit.dye_schemes.add(scheme_index=0, is_un_lock=True)
                slot.colors.add(pos=5, red=17, green=49, blue=121)
                if key == UNIFORM:
                    # A player can explicitly unlock slot 2 while slot 1 is still locked.
                    m.outfit.dye_schemes.add(scheme_index=1)
                    slot = m.outfit.dye_schemes.add(scheme_index=2, is_un_lock=True)
                    slot.colors.add(pos=3, red=233, green=187, blue=71)
            rows.append(f"({self.uid},false,{key},decode('{detail.SerializeToString().hex()}','hex'))")
        self.query("INSERT INTO of_native_econ_items(uid,instance,item_key,payload) VALUES "
                   + ",".join(rows) + " ON CONFLICT(uid,instance,item_key) DO UPDATE SET payload=excluded.payload")

    def inventory(self, keys):
        ids = ",".join(map(str, keys))
        rows = self.query(f"""SELECT encode(payload,'hex') FROM of_native_econ_inventory
                           WHERE uid={self.uid} AND NOT instance AND item_key IN ({ids})""")
        details = (self.pb.ItemDetail.FromString(bytes.fromhex(row)) for row in rows)
        return {d.main_item.item_id: d.main_item for d in details}

    def denied(self, key, status):
        keys = [*costs(self.rows[key]), TICKET, key]
        before = self.inventory(keys)
        reply, notices = self.ask("Sewing", sewing_id=key, expect=status)
        assert not notices and not reply.HasField("life_common_result"), (key, status)
        assert before == self.inventory(keys), (key, status, "failed craft changed inventory")

    def reproduce(self):
        amounts = costs(self.rows[UNIFORM])
        amounts[TICKET] = 17
        self.store(amounts, [UNIFORM])
        inventory = self.inventory([*amounts, UNIFORM])
        assert inventory[UNIFORM].outfit.outfit_id == UNIFORM
        assert all(inventory[i].base_item.num == n for i, n in amounts.items())
        self.denied(UNIFORM, 13)
        print("REPRO 1385/1386", UNIFORM, "owned Outfit, exact materials and energy, status 13, no mutation")

    def reject_invalid(self):
        # The bundled starter may own every displayed outfit. Mask one for this synthetic role.
        self.query(f"""INSERT INTO of_native_econ_removed(uid,instance,item_key)
                       VALUES({self.uid},false,{PANDA}) ON CONFLICT DO NOTHING""")
        assert PANDA not in self.inventory([PANDA])
        self.store(costs(self.rows[PANDA]))
        self.denied(PANDA, 1404)
        self.query(f"""DELETE FROM of_native_econ_removed
                       WHERE uid={self.uid} AND NOT instance AND item_key={PANDA}""")
        full = costs(self.rows[UNIFORM])
        for key, value, status in ((ENERGY, 29, 827), (5032020, 2, 13), (TICKET, 2**32 - 6, 1350)):
            self.store({**full, TICKET: 17, key: value}, [UNIFORM])
            self.denied(UNIFORM, status)
        print("PASS missing Outfit, energy, material and ticket overflow roll back")

    def pack(self, notices):
        packets = [self.pb.PackNotice.FromString(data) for n, data in notices if n == 1400]
        assert len(packets) == 1 and packets[0].status == 1, ("pack count", len(packets))
        return packets[0].items

    def progress(self, notices, row, success):
        updates = [self.pb.LifeAchieveNotice.FromString(data) for n, data in notices if n == 1378]
        if not success:
            assert not updates
            return
        key = row["i_d"]
        self.book[key] += 1
        assert len(updates) == 1 and updates[0].status == 1, (key, "1378")
        group, = updates[0].life_achieves
        assert group.life_type == SEWING
        changes = {a.achieve_id: a.count for a in group.life_achieve_}
        for milestone in row["spin_achieve_rewards"]:
            assert changes[milestone["achieve_condition_i_d"]] == self.book[key], key
        if row.get("new_spin_type") == 1:
            self.processed += 1
            assert changes[PROCESS_GOAL] == self.processed and WEAVE_GOAL not in changes, key
        else:
            self.weaves += 1
            assert changes[WEAVE_GOAL] == self.weaves and PROCESS_GOAL not in changes, key

    def craft(self, row, *, repeat=False, discount=False, refund=0):
        key = row["i_d"]
        reply, notices = self.ask("Sewing", sewing_id=key, repeat=repeat)
        result = reply.life_common_result
        assert result.life_type == SEWING
        assert list(result.skill_return_items) == (
            [self.pb.BaseItem(item_id=ENERGY, num=refund)] if refund else []), (key, result)
        spent = costs(row)
        if discount:
            assert key == PANDA and spent[5052023] == 5
            spent[5052023] = 4
        self.balances.subtract(spent)
        self.balances[ENERGY] += refund
        changed = set(spent)
        pack = self.pack(notices)
        if row.get("new_spin_type") == 1:
            if row["successful_probability"] == 1:
                assert result.is_success
            assert stacks(result.result_items) == ({key: 1} if result.is_success else {}), key
            if result.is_success:
                self.balances[key] += 1
                changed.add(key)
        else:
            assert result.is_success, key
            outfit, bonus = result.result_items
            assert stacks([bonus]) == {TICKET: 10}, key
            self.balances[TICKET] += 10
            changed.add(TICKET)
            expected = self.wardrobe[key]
            slots = expected.outfit.dye_schemes
            if key == UNIFORM and self.book[key] == 0:
                slots[1].is_un_lock = True
            elif len(slots) < 5:
                slots.add(scheme_index=len(slots), is_un_lock=True)
            assert outfit.main_item == expected, (key, "wrong 1386 outfit", outfit)
            updates = [d.main_item for d in pack if d.main_item.item_id == key]
            assert updates == [expected], (key, "wrong 1400 outfit")
            pack = [d for d in pack if d.main_item.item_id != key]
        totals = {i: self.balances[i] for i in changed}
        assert stacks(pack) == totals, (key, stacks(pack), totals)
        self.progress(notices, row, result.is_success)

    def claim(self):
        args = dict(life_type=SEWING, achieve_id=UNIFORM_GOAL)
        keys = {102, 130100201}
        before = self.inventory(keys)
        delta = {102: 5, 130100201: 1}
        reply, notices = self.ask("GetLifeAchievementReward", repeat=True, **args)
        assert list(reply.rewarded_achieve_ids) == [UNIFORM_GOAL]
        assert stacks(reply.items) == delta
        totals = {i: (before[i].base_item.num if i in before else 0) + n for i, n in delta.items()}
        assert stacks(self.pack(notices)) == totals
        _, notices = self.ask("GetLifeAchievementReward", expect=207, **args)
        assert not notices
        for key, value in totals.items():
            self.balances[key] = value

    def check_stored(self):
        current = self.inventory([*self.balances, *self.wardrobe])
        for key, item in self.wardrobe.items():
            assert current[key] == item, (key, "stored Outfit")
        for key, n in self.balances.items():
            assert current[key].base_item.num == n, (key, "stored stack", n)
        atlas, _ = self.ask("GetOneTypeLifePictorialBookCount", life_type=SEWING)
        assert {r.id: r.count for r in atlas.life_achieve_count_lst} == dict(self.book)
        panel, _ = self.ask("GetLifeAchieve", life_type=SEWING)
        summary = panel.life_achieve
        counts = {a.achieve_id: a.count for a in summary.life_achieve_}
        assert (counts[WEAVE_GOAL], counts[PROCESS_GOAL]) == (self.weaves, self.processed)
        assert list(summary.rewarded_life_achieve_id_lst) == [UNIFORM_GOAL]

    def exercise(self):
        self.reject_invalid()
        for row in self.hidden:
            self.store({**costs(row), TICKET: 17}, [row["i_d"]])
            self.denied(row["i_d"], 30)
        atlas, _ = self.ask("GetOneTypeLifePictorialBookCount", life_type=SEWING)
        assert not atlas.life_achieve_count_lst
        _, notices = self.ask("GetLifeAchievementReward", life_type=SEWING, achieve_id=UNIFORM_GOAL, expect=2)
        assert not notices
        print("PASS 49 hidden recipes rejected even when owned and funded")

        # Use the same exact stock and dye slots as --reproduce before doing the full sweep.
        self.balances = costs(self.rows[UNIFORM])
        self.balances[TICKET] = 17
        self.store(self.balances, [UNIFORM])
        self.wardrobe = self.inventory([UNIFORM])
        self.craft(self.rows[UNIFORM], repeat=True)
        actual = self.inventory([*self.balances, UNIFORM])
        assert all(actual[i].base_item.num == 0 for i in costs(self.rows[UNIFORM]))
        assert actual[TICKET].base_item.num == 27 and actual[UNIFORM] == self.wardrobe[UNIFORM]
        print("PASS 1385/1386", UNIFORM, "status 1, exact stock spent once, 17 -> 27 tickets")

        # Use the real bundled starter outfits for the remaining sweep. Only
        # the first uniform needed a synthetic dye history.
        keys = {key for row in self.rows.values() for key in costs(row)}
        keys.update(r["i_d"] for r in self.processing)
        supplies = dict.fromkeys(keys, 3000)
        supplies[ENERGY] = 20000
        self.balances.update(supplies)
        clothing = [r["i_d"] for r in self.visible if r["i_d"] != UNIFORM]
        self.store(supplies)
        self.wardrobe.update(self.inventory(clothing))
        assert len(self.wardrobe) == len(self.visible)
        assert all(item.HasField("outfit") and item.outfit.outfit_id == key
                   for key, item in self.wardrobe.items())
        for row in self.visible:
            if row["i_d"] != UNIFORM:
                self.craft(row)
        for _ in range(3):
            self.craft(self.rows[UNIFORM], repeat=True)
        assert len(self.wardrobe[UNIFORM].outfit.dye_schemes) == 5
        self.claim()
        print("PASS 484 outfits, partial/full dye slots, +10 each, rapid retransmissions and one 1387 claim")

        for row in self.processing:
            self.craft(row)
        self.check_stored()
        print("PASS 38 processing settlements, material balances and distinct 48/51 counters")
        self.skills()
        self.check_stored()

    def skills(self):
        self.query(f"""INSERT INTO of_native_life_study(uid,kind,skill,level,start,due)
                   VALUES ({self.uid},5,33300,10,0,0),({self.uid},5,33500,10,0,0)
                   ON CONFLICT(uid,kind,skill) DO UPDATE SET level=10,start=0,due=0""")
        self.store({5052023: 4})
        self.balances[5052023] = 4
        self.craft(self.rows[PANDA], discount=True, refund=10)
        self.craft(self.rows[5032020], refund=1)
        print("PASS reduced materials with exact stock, success recovery capped by actual spend")

    def verify_login(self):
        # 1006 precedes the login inventory, so the ping is a barrier for the split packs.
        self.ask("PlayerMainData")
        _, notices = self.ask("PlayerPing", client_time_ms=754)
        bag = {d.main_item.item_id: d.main_item for n, data in notices if n == 1400
               for d in self.pb.PackNotice.FromString(data).items}
        for key, expected in self.wardrobe.items():
            assert bag[key] == expected, (key, "login Outfit")
        assert bag[TICKET].base_item.num == self.balances[TICKET]
        self.check_stored()
        _, notices = self.ask("GetLifeAchievementReward", life_type=SEWING, achieve_id=UNIFORM_GOAL, expect=207)
        assert not notices
        print("PASS relogin inventory, book, achievements and claim persistence")

    def study(self):
        # Level 2 has a daily goal for two completed courses, worth 1500 each.
        self.query(f"""UPDATE of_native_life_base SET level=2,proficiency=0
                       WHERE uid={self.uid} AND kind=5""")
        self.store({101: 2000, 102: 500})
        for completed, skill in enumerate((33100, 33200), 1):
            args = dict(life_type=SEWING, skill_id=skill)
            _, notices = self.ask("LifeSkillLevelUp", **args)
            assert not any(n in (1378, 1368) for n, _ in notices)
            if completed == 1:
                _, notices = self.ask("LifeSkillLevelUp", repeat=True, is_force_study=True, **args)
            else:
                # Move only the synthetic appointment, then settle on the next normal request.
                self.query(f"""UPDATE of_native_life_study SET due=1
                               WHERE uid={self.uid} AND kind=5 AND skill={skill} AND due>0""")
                _, notices = self.ask("GetLifeInfo", life_type=SEWING)
            notice, = [self.pb.LifeAchieveNotice.FromString(data) for n, data in notices if n == 1378]
            group, = notice.life_achieves
            assert [(a.achieve_id, a.count) for a in group.life_achieve_] == [(100310204, completed)]
            panel, later = self.ask("GetLifeInfo", life_type=SEWING)
            assert not later and panel.life_base_info.proficiency_value == completed * 1500
        print("PASS accelerated and timed learning credit once at completion")


    def adjacent_crafts(self):
        """Ingredient tags cannot distinguish a handicraft from a processed material."""
        self.query(f"""INSERT INTO of_native_life_study(uid,kind,skill,level,start,due)
                 VALUES ({self.uid},4,35400,10,0,0),({self.uid},3,34100,10,0,0),
                        ({self.uid},3,34400,10,0,0),({self.uid},3,34500,10,0,0)
                 ON CONFLICT(uid,kind,skill) DO UPDATE SET level=10,start=0,due=0""")
        # A dye (finished product) and a processed item use separate events.
        for item, materials, energy, credit, excluded in (
            (801, {20400101: 2, 20400201: 2}, 10, 100510102, 100510101),
            (1102, {1101: 3}, 1, 100510101, 100510102),
        ):
            self.store({**materials, ENERGY: energy, item: 0})
            reply, notices = self.ask("Handicraft", handicraft_id=item, repeat=True)
            result = reply.life_common_result
            assert result.is_success and result.life_type == 4
            assert stacks(result.result_items) == {item: 1}
            assert [(b.item_id, b.num) for b in result.skill_return_items] == [(ENERGY, energy)]
            assert stacks(self.pack(notices)) == {**dict.fromkeys(materials, 0), ENERGY: energy, item: 1}
            goals = {a.achieve_id: a.count for n, data in notices if n == 1378
                     for g in self.pb.LifeAchieveNotice.FromString(data).life_achieves for a in g.life_achieve_}
            assert goals[credit] == 1 and excluded not in goals

        # Furniture uses a stack proof. Nine units discounted by 20% require eight.
        self.store({ENERGY: 50, 5041001: 0, 20300002: 8})
        _, denied = self.ask("MakeProp", make_id=5041001, expect=13)
        assert not denied
        self.store({5041001: 1})
        reply, notices = self.ask("MakeProp", make_id=5041001, repeat=True)
        result = reply.life_common_result
        assert result.is_success and result.life_type == 3
        assert stacks(result.result_items) == {5041001: 1}
        assert stacks(self.pack(notices)) == {ENERGY: 10, 5041001: 2, 20300002: 0}
        print("PASS separate 46/49 events, furniture proof, skill savings and recovery")

def run(args):
    resources = args.legacy / "resources"
    print("binary sha256", sha256(args.binary.read_bytes()).hexdigest(), flush=True)
    with isolated_postgres(args.pg_bin), database() as (dsn, query):
        of_rebuild.load_legacy(args.legacy)
        sys.path.insert(0, str(args.legacy / "tests"))
        import test_game_realm as wire

        http, game = test_ports(2)
        env = dict(os.environ, OFSF_DATABASE_URL=dsn, OF_ADMIN_PORT="0", OF_ACCOUNT_REGISTRATION="open",
                   OFSF_REQUIRE_ACCOUNT_CHALLENGE="0")
        credentials = {"username": "wire-sewing", "password": secrets.token_urlsafe(24)}
        test = Sewing(wire, query, resources / "data")
        with native_process(args.binary, resources, env, http, game):
            with test.login(http, game, credentials, True):
                wire.join_after_intro(test.stream)
                test.ask("PlayerPing", client_time_ms=753)
                if args.reproduce:
                    test.reproduce()
                    return
                test.exercise()
            with test.login(http, game, credentials, False):
                test.verify_login()
                test.study()
                test.adjacent_crafts()


if __name__ == "__main__":
    parser = ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--legacy", type=Path, default=ROOT.parent / "OverField-Server")
    parser.add_argument("--pg-bin", type=Path, default=ROOT / ".local/pg/bin")
    parser.add_argument("--reproduce", action="store_true", help="Require the pre-fix 1386 status 13 for an owned outfit")
    options = parser.parse_args()
    for name in ("binary", "legacy", "pg_bin"):
        setattr(options, name, getattr(options, name).resolve(strict=True))
    run(options)
