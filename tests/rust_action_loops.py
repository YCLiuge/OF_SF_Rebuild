"""Replay stock action, pose and fireworks messages on a disposable PostgreSQL realm."""
from argparse import ArgumentParser
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
from datetime import datetime, timedelta, timezone
from pathlib import Path
from tempfile import TemporaryDirectory
from threading import Barrier
from time import perf_counter, sleep
from types import SimpleNamespace
import os
import hashlib
import json
import secrets
import socket
import sys

from rust_manager_mod_browser import isolated_postgres, request
from rust_paired_actions import (ROOT, Player, database, fixture, native_process, of_rebuild,
                                 percentiles, test_ports)


def wait_for_disconnects(admin, token):
    # After closing our sockets, wait for the realm to consume EOF. Otherwise
    # host exit may start a two-minute player warning inside the temporary
    # worker while the test fixture is already trying to drop its database.
    deadline = perf_counter() + 10
    while True:
        status, data = request(admin, "GET", "/admin/v1/operations/realm.telemetry", token)
        assert status == 200, status
        result = data["result"]
        if not result["network"]["game_connections"] and not result["counts"]["online"]:
            return
        if perf_counter() >= deadline:
            raise TimeoutError("Disposable realm did not release test connections")
        sleep(.1)


def loop_test(players, before):
    actor, *observers, outside = players
    pb = actor.wire.pb
    for p in players:
        p.drain()
    count = 100
    barrier = Barrier(len(players))

    def drive(p):
        barrier.wait(10)
        start = perf_counter()
        pings = []
        for i in range(count):
            sleep(max(0, start + i / 50 - perf_counter()))
            if p is actor:
                p.call("SendAction", action_id=3385)
                p.call("SceneInterActionPlayStatus", push_type=1,
                       action_status=pb.ScenePlayerActionStatus(id=39))
            else:
                t = perf_counter()
                p.call("PlayerPing")
                pings.append((perf_counter() - t) * 1000)
        return pings

    with ThreadPoolExecutor(len(players)) as pool:
        timings = list(pool.map(drive, players))
    actor.call("SendAction", action_id=0)
    actor.call("SendAction", action_id=3385)
    actor.call("SendAction", action_id=0)
    by_member = []
    for p in players:
        events = p.drain()
        actions = [v.action_id for name, v in events if name == "SendActionNotice"]
        shots = [v for name, v in events if name == "SceneInterActionPlayStatusNotice"]
        if p is outside:
            assert not actions and not shots
            continue
        assert actions[-3:] == [0, 3385, 0], actions
        assert set(actions[:-3]) == {3385}
        by_member.append((len(actions) - 3, len(shots)))
    assert len(set(by_member)) == 1, by_member
    print(f"loop at 50Hz: {len(observers)} observers, {count} starts + {count} poses, "
          f"per same-room client {by_member[0]}, other room 0; "
          f"same-room ping {percentiles(sum(timings[1:-1], []))}, "
          f"control {percentiles(timings[-1])}", flush=True)
    if before:
        assert by_member[0] == (count, count)
    else:
        assert all(2 <= n <= 16 for n in by_member[0])
    for _ in range(2):
        actor.call("SendAction", action_id=3385)
        sleep(.9)
    actor.call("SendAction", action_id=3385)
    actor.call("SendAction", action_id=0)
    for p in players:
        ids = [v.action_id for name, v in p.drain() if name == "SendActionNotice"]
        assert ids == ([] if p is outside else [3385, 3385, 3385, 0]), ids
    return dict(target_hz=50, requests_each=count, per_recipient_starts=by_member[0][0],
                per_recipient_poses=by_member[0][1], other_room_events=0,
                same_room_ping=percentiles(sum(timings[1:-1], [])), control_ping=percentiles(timings[-1]))


def boundaries(players):
    actor, friend, *_, outside = players
    pb = actor.wire.pb
    # The two sources must not spend each other's replay allowance. Every
    # successful request, including packet zero, still receives its own reply.
    def burst(p):
        for _ in range(16):
            p.call("SendAction", packet=0, action_id=3385)
    with ThreadPoolExecutor(2) as pool:
        list(pool.map(burst, (actor, friend)))
    for p in players:
        observed = [v.from_player_id for k, v in p.drain() if k == "SendActionNotice"]
        if p is outside:
            assert not observed
        else:
            assert all(2 <= observed.count(src.uid) < 16 for src in (actor, friend))
    sequence = [101, 3385, 101, 3385, 0, 3385, 0]
    for clip in sequence:
        actor.call("SendAction", action_id=clip)
    for marker in (b"A", b"A", b"B", b"A"):
        pose = pb.ScenePlayerActionStatus(id=39)
        pose.MergeFromString(b"\xa2\x06\x01" + marker)
        actor.call("SceneInterActionPlayStatus", push_type=1, action_status=pose)
    for p in players:
        events = p.drain()
        clips = [v.action_id for k, v in events if k == "SendActionNotice"]
        markers = [v.action_status.SerializeToString()[-1] for k, v in events
                   if k == "SceneInterActionPlayStatusNotice"]
        assert clips == ([] if p is outside else sequence)
        assert bytes(markers) == (b"" if p is outside else b"AABA")
    friend.move_room(2)
    friend.call("SendAction", action_id=3385)
    friend.call("SendAction", action_id=0)
    assert [v.action_id for k, v in outside.drain() if k == "SendActionNotice"] == [3385, 0]
    assert not [v for k, v in actor.drain() if k == "SendActionNotice"]
    friend.move_room(1)
    print("PASS independent players, zero packets, stop/restart, alternating events, Mod fields and departure")


def selections(players, legacy, unpaced):
    actor, *observers, outside = players
    music = json.loads((legacy / "resources/data/PlazaMusic.json").read_bytes())
    actor.call("ChangeMusicalItem", musical_item_instance_id=music["instruments"][0])
    song = music["notes"][0]
    for player in players:
        player.drain()
    starts = []
    origin = perf_counter()
    for i in range(100):
        sleep(max(0, origin + .01 * i - perf_counter()))
        actor.call("PopEmoji", emoji_id=101)
        starts.append(actor.call("PlayMusicNote", music_note_id=song).start_time)
    elapsed = perf_counter() - origin
    assert len(starts) == 100
    assert all(a <= b for a, b in zip(starts, starts[1:]))
    expected = list(dict.fromkeys(starts))
    counts = []
    for p in players:
        events = p.drain()
        emoji = [v.from_player_id for k, v in events if k == "PopEmojiNotice"]
        heard = [a.player.playing_music_note.start_time
                 for k, v in events if k == "ServerSceneSyncDataNotice" for row in v.data
                 if row.player_id == actor.uid for a in row.server_data
                 if a.action_type == p.wire.pb.SceneActionType_UPDATE_MUSICAL_ITEM]
        if p is outside:
            assert not emoji and not heard
            continue
        assert heard == expected and set(emoji) == {actor.uid}, (heard, expected, emoji)
        counts.append((len(emoji), len(heard)))
        if unpaced:
            assert len(emoji) == 100 and len(heard) >= 80
        else:
            assert all(2 <= n <= 2 + int(elapsed / .2) for n in (len(emoji), len(heard)))
        if p is actor:
            print(f"100 emoji + 100 song starts in {elapsed:.3f}s, per same-room client "
                  f"{len(emoji)} emoji and {len(heard)} song notices; other room 0")
    actor.call("PlayMusicNote")
    sleep(.005)
    assert actor.call("PlayMusicNote", music_note_id=song).start_time > starts[-1]
    actor.call("PlayMusicNote")
    for player in players:
        player.drain()
    assert len(set(counts)) == 1
    return dict(target_hz=100, seconds=round(elapsed, 3), requests_each=100,
                per_recipient_emoji=counts[0][0], per_recipient_songs=counts[0][1],
                other_room_events=0)


def fireworks(players, admin, token):
    def plan(**value):
        code, response = request(admin, "POST", "/admin/v1/operations/fireworks.set", token, value)
        assert code == 200, (code, response)
    def check(start, time_sync):
        for p in players:
            for _ in range(5):
                p.call("PlayerPing")
            events = p.drain()
            times = [v.tod_time for name, msg in events if name == "ServerSceneSyncDataNotice"
                     for row in msg.data for v in row.server_data if v.action_type == 20]
            shows = [msg.fireworks_info.fireworks_duration_time for name, msg in events
                     if name == "FireworksStartNotice"]
            assert shows == ([start] if start else []), shows
            assert len(times) == time_sync, times

    plan(mode="disabled")
    for p in players:
        p.drain()
        p.drain()
    now = datetime.now(timezone(timedelta(hours=8)))
    live = dict(mode="daily", start=now.strftime("%H:%M"), minutes=8)
    plan(**live)
    check(480, 1)
    plan(**live)
    check(None, 0)
    # The snapshot already carries the show when the player switches channels.
    snapshot = players[-1].move_room(1)
    assert snapshot.fireworks_info.fireworks_duration_time == 480
    check(None, 0)
    plan(**dict(live, minutes=9))
    check(540, 1)
    plan(mode="disabled")
    check(None, 1)
    print("PASS fireworks: one start per eligible connection, idle ticks, reload, channel switch, edit and end")


def exercise(args):
    of_rebuild.load_legacy(args.legacy)
    sys.path.insert(0, str(args.legacy / "tests"))
    from test_game_realm import MsgId, join_after_intro, login, pb
    from local_game_wire import encode, receive_buffered
    names = ("SendActionNotice", "SceneInterActionPlayStatusNotice", "ServerSceneSyncDataNotice", "PopEmojiNotice",
             "FireworksStartNotice", "LifeSkillLevelUpNotice")
    wire = SimpleNamespace(ids=MsgId, pb=pb, encode=encode, receive=receive_buffered,
                           notices={getattr(MsgId, n): n for n in names})
    if args.idle_fanout:
        wire.notices[MsgId.PlayerSceneSyncDataNotice] = "PlayerSceneSyncDataNotice"
    with ExitStack() as stack:
        stack.enter_context(isolated_postgres(args.pg_bin.resolve()))
        realm, query = stack.enter_context(database())
        http, game, admin = test_ports(3)
        token = secrets.token_urlsafe(32)
        env = dict(os.environ, OFSF_DATABASE_URL=realm, OF_ADMIN_PORT=str(admin), OF_ADMIN_TOKEN=token,
                   OFSF_ADMIN_INITIAL_PASSWORD=secrets.token_urlsafe(24))
        stack.enter_context(native_process(args.binary.resolve(), args.legacy / "resources", env, http, game))
        tickets = Path(stack.enter_context(TemporaryDirectory())) / "tickets"
        fixture(query, tickets, args.observers + 2, args.observers + 1)
        if args.study_test:
            assert args.observers >= 1
            # Synthetic fixture role 1 has completed a study while offline.
            # Role 2 is still learning. The remaining roles have no study.
            query("""INSERT INTO of_native_life_study(uid,kind,skill,level,start,due)
                     VALUES (1000001,3,34300,0,1,2),
                            (1000002,3,34300,0,1,4102444800)""")
        players = []
        stack.callback(wait_for_disconnects, admin, token)
        for ticket in tickets.read_text().splitlines():
            sock, _, uid = login(game, ticket)
            sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
            join_after_intro(sock)
            p = Player(sock, uid, wire, stack)
            players.append(p)
            p.move_room(2 if len(players) == args.observers + 2 else 1)
        if args.idle_fanout:
            from rust_idle_fanout import compare_recorders
            return compare_recorders(players, admin, token, args)
        if args.study_test:
            from rust_action_latency import check_study
            return check_study(players, query)
        if args.diagnose:
            from rust_action_latency import diagnose
            return diagnose(players, query, admin, token, args)
        metrics = dict(binary_sha256=hashlib.sha256(args.binary.read_bytes()).hexdigest(),
                       observers=args.observers, actions=loop_test(players, args.before))
        if not args.before:
            boundaries(players)
            metrics["selections"] = selections(players, args.legacy, args.unpaced_selection)
        fireworks(players, admin, token)
        if not args.before:
            code, data = request(admin, "GET", "/admin/v1/operations/realm.telemetry", token)
            assert code == 200
            result = data["result"]
            starts = next(s for s in result["scene_fanout"]["notices"] if s["id"] == 2160)
            assert starts["notices"] == starts["recipient_offers"] == 2 * len(players), starts
            metrics["fireworks"] = starts
            stages = result["network"]["slow_stages"]
            assert set(stages) == {"dispatch", "session_gate", "socket_write", "pong_queue"}
            dispatch = stages["dispatch"]
            assert set(dispatch["transfer"]) == {"destination", "departure", "checkpoint",
                                                "plaza", "chat", "story", "deposit"}
            snapshot = dispatch["scene_snapshot"]
            assert snapshot["count"] >= len(players)
            assert snapshot["body_bytes"] >= snapshot["largest_body_bytes"] > 0
            for stage in (*dispatch["transfer"].values(), dispatch["furniture_begin"],
                          dispatch["furniture_commit"], dispatch["furniture_room_wait"], dispatch["furniture_db_wait"],
                          snapshot, stages["pong_queue"]["through_batch_flush"]):
                assert all(stage[k] >= 0 for k in ("over_100ms", "peak_ms", "last_utc_ms"))
            assert result["scene_fanout"]["idle_self_echoes"] >= 0
        if args.output:
            args.output.write_text(json.dumps(metrics, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    parser = ArgumentParser(description=__doc__)
    parser.add_argument("--legacy", type=Path, default=ROOT.parent / "OverField-Server")
    parser.add_argument("--binary", type=Path, default=ROOT / "target/release/of-game-server.exe")
    parser.add_argument("--pg-bin", type=Path, default=ROOT / ".local/pg/bin")
    parser.add_argument("--observers", type=int, default=12)
    parser.add_argument("--output", type=Path)
    parser.add_argument("--diagnose", action="store_true",
                        help="Compare idle/action ping tails, staggered senders and server delay counters")
    parser.add_argument("--idle-first", action="store_true", help="Diagnose the cold start without sending actions")
    parser.add_argument("--idle-fanout", action="store_true",
                        help="Count timed poses, self echoes and real movement on the wire (--before for the old build)")
    parser.add_argument("--study-test", action="store_true", help="Check that only due lessons run a transaction on first ping")
    parser.add_argument("--before", action="store_true")
    parser.add_argument("--unpaced-selection", action="store_true",
                        help="Check a pre-pacing build for repeated emoji and music announcements")
    options = parser.parse_args()
    if options.idle_fanout and (options.study_test or options.diagnose or options.idle_first or
                                options.unpaced_selection or not 1 <= options.observers <= 63):
        parser.error("--idle-fanout runs alone with 1 to 63 same-room observers")
    exercise(options)
