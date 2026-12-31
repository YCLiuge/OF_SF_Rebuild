"""Observe live recorder frames only on the disposable rust_action_loops fixture."""
from concurrent.futures import ThreadPoolExecutor
from hashlib import sha256
from itertools import chain
import json
from threading import Barrier
from time import perf_counter, sleep

from rust_manager_mod_browser import request
from rust_paired_actions import percentiles


def compare_recorders(clients, admin, token, args):
    players, control = clients[:-1], clients[-1]
    members = {p.uid for p in players}
    assert len(members) == len(players) and control.uid not in members
    for player in clients:
        assert player.sock.getpeername()[0] == "127.0.0.1"
        player.drain()

    def counters():
        code, reply = request(admin, "GET", "/admin/v1/operations/realm.telemetry", token)
        assert code == 200
        realm = reply["result"]
        scene = realm["scene_fanout"]
        row = next((v for v in scene["notices"] if v["id"] == 1206), {})
        return dict(notices=row.get("notices", 0), offers=row.get("recipient_offers", 0),
                    echoes=scene["idle_self_echoes"], timing=scene.get("idle_timing_echoes", 0),
                    pressure_closes=realm["network"]["pressure_closes"])

    def phase(moving, frames):
        first = counters()
        ready = Barrier(len(players))

        def send(player):
            times = []
            ready.wait(15)
            origin = perf_counter()
            for i in range(frames):
                sleep(max(0, origin + i / 10 - perf_counter()))
                req = player.wire.pb.PlayerSceneRecordReq()
                req.data.ping = 40 + i % 10
                actor = req.data.char_recorder_data_lst.add(char_id=101001)
                actor.pos.x = 550 + (i if moving else 0)
                actor.pos.decimal_places = 2
                actor.rot.y = i * 5 if moving else 0
                actor.data_lst.add(sync_type=1, is_static=not moving, framestamp=100 + i,
                                   anime_is_grounded=True)
                player.send("PlayerSceneRecordReq", req)
                # Each ping also acts as a fence for this sender's previous request.
                start = perf_counter()
                player.call("PlayerPing")
                times.append((perf_counter() - start) * 1000)
            return times

        with ThreadPoolExecutor(max_workers=len(players)) as workers:
            ping = percentiles(list(chain.from_iterable(workers.map(send, players))))
        last = counters()
        stats = {k: last[k] - first[k] for k in first}
        assert stats["notices"] == len(players) * frames and not stats["pressure_closes"], stats
        received = 0
        for player in clients:
            stamps = {}
            for kind, notice in player.drain():
                if kind != "PlayerSceneSyncDataNotice":
                    continue
                assert player is not control, "recorder crossed a channel boundary"
                for group in notice.data:
                    for body in group.data:
                        actor, = body.char_recorder_data_lst
                        frame, = actor.data_lst
                        i = frame.framestamp - 100
                        assert 0 <= i < frames and body.ping == 40 + i % 10
                        assert frame.is_static == (not moving) and frame.anime_is_grounded
                        assert actor.pos.x == 550 + (i if moving else 0)
                        assert actor.rot.y == (i * 5 if moving else 0)
                        stamps.setdefault(group.player_id, []).append(i)
                        received += 1
            if player is control:
                continue
            assert set(stamps) == members
            for sender, values in stamps.items():
                if moving or player.uid == sender or args.before:
                    assert values == list(range(frames)), values
                else:
                    # Require initial publication and periodic refresh without
                    # hard-coding a packet count that depends on OS scheduling.
                    assert values == sorted(set(values)) and values[0] == 0
                    assert 3 <= len(values) < frames, values
        echoes = stats["echoes"]
        assert received == stats["offers"] == echoes + (stats["notices"] - echoes) * len(players)
        if moving or args.before:
            assert echoes == stats["timing"] == 0, stats
        else:
            assert stats["timing"] == echoes > 0, stats
        return dict(stats, received=received, ping=ping)

    report = dict(binary_sha256=sha256(args.binary.read_bytes()).hexdigest(), same_room=len(players),
                  standing=phase(False, 36), moving=phase(True, 12))
    text = json.dumps(report, indent=2)
    if args.output:
        args.output.write_text(text + "\n", encoding="utf-8")
    print(text)
