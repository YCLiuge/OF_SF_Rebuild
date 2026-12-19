"""Check prologue scene progress over native TCP on a disposable local PostgreSQL realm."""
from argparse import ArgumentParser
from contextlib import closing, contextmanager
from http.client import HTTPConnection
from itertools import count
import json
import os
from pathlib import Path
import secrets
import sys
from urllib.parse import urlsplit

from rust_scene_federation import ROOT, database, native_process, of_rebuild, test_ports


def run(server, legacy):
    assert urlsplit(os.environ["OFSF_DATABASE_URL"]).hostname == "127.0.0.1"
    of_rebuild.load_legacy(legacy)
    sys.path.insert(0, str(legacy / "tests"))
    from test_game_realm import join, login, MsgId, pb
    from test_native_events import rpc

    http, game = test_ports()
    packets = count(8100)
    story = dict(quest_type=1, quest_id=1000009)
    crystals = json.loads((legacy / "resources/data/StoryMapPoints.json").read_bytes())["1"]["3"]

    def ask(sock, name, **fields):
        return rpc(sock, name, next(packets), notices={MsgId.QuestNotice: pb.QuestNotice}, **fields)

    def post(action, **data):
        with closing(HTTPConnection("127.0.0.1", http, timeout=30)) as client:
            client.request("POST", "/local/v1/accounts/" + action, json.dumps(data),
                           {"Content-Type": "application/json"})
            response = client.getresponse()
            assert response.status in (200, 201), (action, response.status)
            return json.load(response)

    @contextmanager
    def enter(player):
        credentials, uid = player
        account = post("login", **credentials)
        ticket = post("launch", slot=account["slot"], ticket=account["ticket"])["ticket"]
        sock, _, current = login(game, ticket, reconnect=True)
        with sock:
            assert current == uid
            main, _ = join(sock)
            yield sock, {q.quest_id: q for q in main.quest_detail.quests}

    def finished(quests):
        step = quests[100093]
        assert (step.status, step.complete_count) == (3, 1), step
        assert [(g.condition_id, g.status, g.progress) for g in step.conditions] == [(11000931, 3, 1000)]
        assert quests[100094].status == 1 and quests[100094].conditions[0].progress == 0

    with database() as (dsn, query):
        env = dict(os.environ, OFSF_DATABASE_URL=dsn, OF_ACCOUNT_REGISTRATION="open",
                   OFSF_REQUIRE_ACCOUNT_CHALLENGE="0")

        def seed(name, points, *, step=100093, progress=0, condition=1):
            credentials = dict(username="story9-" + name, password=secrets.token_urlsafe(24))
            account = post("register", nickname=name, **credentials)
            slot = account["slot"]
            assert slot.isascii() and all(c.isalnum() or c in "-_" for c in slot)
            uid = int(query(f"UPDATE of_native_players SET scene=9999, continued_login=true "
                            f"WHERE slot='{slot}' RETURNING uid")[0])
            for qid in range(100091, step + 1):
                status = 1 if qid == step else 3
                q = pb.Quest(quest_id=qid, status=status, complete_count=int(status == 3), bonus_times=1)
                q.conditions.add(condition_id=10_000_001 + qid * 10, status=condition if qid == step else 3,
                                 progress=progress if qid == step else 1)
                raw = q.SerializeToString().hex()
                query(f"INSERT INTO of_native_journal_quests VALUES({uid},{qid},decode('{raw}','hex'))")
            query(f"INSERT INTO of_native_map_progress VALUES({uid},1,{points}),({uid},2,250)")
            return credentials, uid

        with native_process(server, legacy / "resources", env, http, game):
            early = seed("early", 140, step=100092)
            stale = seed("stale", 140, progress=1000, condition=3)
            stalled = seed("stalled", 140, progress=1000)
            unproven = seed("unproven", 0, progress=1000)
            partial = seed("partial", 12)
            markers = seed("markers", 12)
            values = ",".join(f"({markers[1]},1,3,{point})" for point in crystals[:46])
            query("INSERT INTO of_native_map_markers VALUES" + values)
            # Overlapping evidence: 44 old crystals and one open device. A
            # pending crystal and a record from another map cannot count.
            uid = partial[1]
            values = []
            for i, point in enumerate(crystals[:46]):
                data = pb.PBCollectionRewardData(item_id=point, status=int(i != 44))
                values.append(f"({uid},{point},8,decode('{data.SerializeToString().hex()}','hex'))")
            query("INSERT INTO of_native_world_collections VALUES" + ",".join(values))
            query(f"INSERT INTO of_native_collection_origin VALUES({uid},{crystals[45]},2)")
            query(f"INSERT INTO of_native_map_markers VALUES({uid},1,3,{crystals[0]})")
            area = pb.AreaData(area_id=1006, area_state=1, level=1).SerializeToString().hex()
            query(f"INSERT INTO of_native_region_devices VALUES({uid},1,1006,decode('{area}','hex'))")
            with enter(early) as (sock, before):
                assert 100093 not in before
                assert ask(sock, "ChangeSceneChannel", scene_id=1)[0].status == 1
                result, updates = ask(sock, "AcceptQuest", **story)
                steps = [q for msg in updates for q in msg.quests if 100092 <= q.quest_id <= 100094]
                assert result.quest.quest_id == 100094, (result, steps)
                assert [q.quest_id for q in steps] == [100092, 100093, 100094]
                finished({q.quest_id: q for q in steps})
                assert ask(sock, "ClaimQuestReward", **story)[0].status == 3

        with native_process(server, legacy / "resources", env, http, game):
            for player in (early, stale, stalled, markers):
                with enter(player) as (sock, quests):
                    finished(quests)
                    assert ask(sock, "AcceptQuest", **story)[0].quest == quests[100094]
            with enter(unproven) as (sock, quests):
                assert quests[100093].status == 1 and 100094 not in quests
                assert ask(sock, "ClaimQuestReward", **story)[0].status == 3
                sock.settimeout(60)
                assert ask(sock, "UseRedemptionCode", code="OFFULLSAVE")[0].status == 1
            with enter(unproven) as (sock, quests):
                assert all(quests[id].status == 3 for id in (100093, 100094))
                assert ask(sock, "ClaimQuestReward", **story)[0].status == 207
            with enter(partial) as (sock, quests):
                assert 100094 not in quests and quests[100093].conditions[0].progress == 45 * 10000 // 456
                assert query(f"SELECT count(*) FROM of_native_map_markers WHERE uid={uid} AND scene=1") == ["45"]
                assert ask(sock, "ChangeSceneChannel", scene_id=1)[0].status == 1
                result, updates = ask(sock, "Collecting", item_id=crystals[46])
                assert result.status == 1
                finished({q.quest_id: q for msg in updates for q in msg.quests})
                assert ask(sock, "Collecting", item_id=crystals[46])[0].status != 1
                assert query(f"SELECT points FROM of_native_map_progress WHERE uid={uid} AND scene=1") == ["46"]

    print("PASS story 9 early exploration, legacy journals and markers, restart, full save and 45/46 threshold")


if __name__ == "__main__":
    parser = ArgumentParser(description=__doc__)
    parser.add_argument("--legacy", type=Path, default=ROOT.parent / "OverField-Server")
    parser.add_argument("--server", "--binary", type=Path, required=True)
    args = parser.parse_args()
    run(args.server.resolve(), args.legacy.resolve())
