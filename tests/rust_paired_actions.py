"""Exercise paired gestures, observer RTTs and native recorder delivery on isolated loopback."""
from argparse import ArgumentParser
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, closing
import hashlib
from itertools import count
import json
from math import ceil
import os
from pathlib import Path
import socket
import sys
from tempfile import TemporaryDirectory
from threading import Barrier
from time import perf_counter, sleep

sys.path.insert(0, str(Path(__file__).resolve().parent))
from archive_roundtrip import ROOT, of_rebuild, test_ports
from rust_native_load import fixture
from rust_scene_federation import database, native_process


class Player:
    """Only one reader owns a connection at a time. Keep notices even when they precede an RPC reply."""
    def __init__(self, sock, uid, wire, stack):
        self.sock, self.uid, self.wire = sock, uid, wire
        stack.enter_context(closing(sock))
        self.reader = stack.enter_context(sock.makefile("rb"))
        self.packets = count(10000)
        self.notices = []

    def send(self, name, message, packet=None):
        ident = next(self.packets) if packet is None else packet
        self.sock.sendall(self.wire.encode(getattr(self.wire.ids, name), message.SerializeToString(), ident))
        return ident

    def read(self):
        head, raw = self.wire.receive(self.reader)
        notify = self.wire.notices.get(head.msg_id)
        if notify:
            self.notices.append((notify, getattr(self.wire.pb, notify).FromString(raw)))
        return head, raw

    def call(self, name, packet=None, **fields):
        request = getattr(self.wire.pb, name + "Req")(**fields)
        ident = self.send(name + "Req", request, packet)
        response = getattr(self.wire.ids, name + "Rsp")
        while True:
            head, raw = self.read()
            if (head.msg_id, head.packet_id) == (response, ident):
                reply = getattr(self.wire.pb, name + "Rsp").FromString(raw)
                assert reply.status == self.wire.pb.StatusCode_OK, (name, reply)
                return reply

    def move_room(self, room):
        self.call("ChangeSceneChannel", scene_id=9999, channel_label=room)
        while True:
            head, raw = self.read()
            if head.msg_id == self.wire.ids.SceneDataNotice:
                data = self.wire.pb.SceneDataNotice.FromString(raw).data
                assert (data.scene_id, data.channel_label) == (9999, room)
                return data

    def drain(self):
        self.call("PlayerPing")
        result, self.notices = self.notices, []
        return result


class PacedReader:
    """Model one low-throughput client. The server and all other sockets run normally."""
    def __init__(self, stream, rate):
        self.stream, self.rate = stream, rate

    def read(self, size):
        began = perf_counter()
        data = self.stream.read(size)
        if size >= 512:
            sleep(max(0, len(data) / self.rate - (perf_counter() - began)))
        return data


def percentiles(milliseconds):
    samples = sorted(milliseconds)
    def rank(q):
        return round(samples[ceil(len(samples) * q) - 1], 3)
    return dict(n=len(samples), median_ms=rank(.5), p95_ms=rank(.95), p99_ms=rank(.99), max_ms=rank(1))


def phase(actors, witnesses, controls, frames, hz, active, paced=False):
    start = Barrier(len(actors) + len(witnesses) + len(controls) + 1)
    # Both are valid length-delimited Mod fields (tag 100). The larger one
    # pushes the observer into backpressure without requiring a big room.
    extension = b"\xa2\x06\x80\x20" + b"M" * 4096 if paced else b"\xa2\x06\x04mod!"
    def worker(player, role):
        player.drain()
        start.wait(timeout=15)
        samples = []
        origin = perf_counter()
        for frame in range(frames):
            sleep(max(0, origin + frame / hz - perf_counter()))
            if active and role < 2:
                # Keeping the same pose is idempotent. Recorder frames with distinct Mod
                # fields remain ordered events, even when their actor position is static.
                player.call("SceneInterActionPlayStatus", push_type=2,
                            action_status=player.wire.pb.ScenePlayerActionStatus(id=10001 + role,
                                                                                value1=int(paced)))
                recorder = player.wire.pb.PlayerSceneRecordReq()
                recorder.data.char_recorder_data_lst.add(char_id=101001).pos.x = 0
                recorder.data.ping = frame + 1
                recorder.data.MergeFromString(extension)
                player.send("PlayerSceneRecordReq", recorder)
            else:
                began = perf_counter()
                player.call("PlayerPing")
                samples.append((perf_counter() - began) * 1000)
        return samples

    clients = actors + witnesses + controls
    slow = witnesses[0]
    original_reader = slow.reader
    original_window = slow.sock.getsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF)
    try:
        if paced:
            slow.sock.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 16 * 1024)
            slow.reader = PacedReader(slow.reader, 96 * 1024)
        with ThreadPoolExecutor(len(clients)) as pool:
            futures = [pool.submit(worker, p, i) for i, p in enumerate(clients)]
            start.wait(timeout=15)
            samples = [f.result() for f in futures]
    finally:
        if paced:
            slow.reader = original_reader
            slow.sock.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, original_window)
    for actor in actors:
        actor.call("PlayerPing")
    results = {}
    groups = [("same_room", witnesses, samples[2:2 + len(witnesses)]),
              ("other_room", controls, samples[2 + len(witnesses):])]
    if paced:
        groups[0] = ("same_room", witnesses[1:], samples[3:2 + len(witnesses)])
        groups.append(("paced_reader", [slow], samples[2:3]))
    for name, players, timings in groups:
        pose_counts = []
        recorder_counts = []
        for player in players:
            events = player.drain()
            pose_counts.append(sum(kind == "SceneInterActionPlayStatusNotice" for kind, _ in events))
            received = {actor.uid: [] for actor in actors}
            for kind, message in events:
                if kind == "PlayerSceneSyncDataNotice":
                    for record in message.data:
                        for body in record.data:
                            assert extension in body.SerializeToString()
                            received[record.player_id].append(body.ping)
            expected = list(range(1, frames + 1)) if active and name != "other_room" else []
            assert all(seq == expected for seq in received.values()), (name, received)
            recorder_counts.append(sum(map(len, received.values())))
        results[name] = dict(ping=percentiles(sum(timings, [])), keeping_notices=pose_counts,
                             recorder_frames=recorder_counts)
    return results


def exercise(args):
    from types import SimpleNamespace
    of_rebuild.load_legacy(args.legacy)
    sys.path.insert(0, str(args.legacy / "tests"))
    from test_game_realm import MsgId, join_after_intro, login, pb
    from local_game_wire import encode, receive_buffered

    observed = ("SceneInterActionPlayStatusNotice", "SendMultipleActionCompleteNotice", "PlayerSceneSyncDataNotice",
                "SendActionNotice", "SendMultipleActionNotice")
    wire = SimpleNamespace(ids=MsgId, pb=pb, encode=encode, receive=receive_buffered,
                           notices={getattr(MsgId, name): name for name in observed})
    with ExitStack() as stack:
        dsn, query = stack.enter_context(database())
        http, game = test_ports()
        env = dict(os.environ, OFSF_DATABASE_URL=dsn, OF_ADMIN_PORT="0")
        stack.enter_context(native_process(args.binary, args.legacy / "resources", env, http, game))
        tickets = Path(stack.enter_context(TemporaryDirectory())) / "tickets"
        fixture(query, tickets, args.observers + 4, args.observers + 2)
        clients = []
        for token in tickets.read_text().splitlines():
            sock, _, uid = login(game, token)
            sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
            join_after_intro(sock)
            clients.append(Player(sock, uid, wire, stack))
        a, b, *others = clients
        witnesses, controls = others[:-2], others[-2:]
        for p in [a, b] + witnesses:
            p.move_room(1)
        for p in controls:
            p.move_room(2)
        def make_friends(starter, guest):
            starter.call("FriendAdd", player_id=guest.uid)
            guest.call("FriendHandle", player_id=starter.uid, is_agree=True)
            ids = f"{starter.uid},{guest.uid}"
            query(f"UPDATE of_native_friends SET intimacy=150 WHERE owner IN ({ids}) AND other_uid IN ({ids})")
        make_friends(a, b)

        def approach(player):
            movement = pb.PlayerSceneRecordReq()
            movement.data.char_recorder_data_lst.add(char_id=101001).pos.x = 0
            player.send("PlayerSceneRecordReq", movement)
            player.call("PlayerPing")

        def start_pair(starter=a, guest=b):
            # Scene transfers put a participant back at spawn. Issue real
            # movement before each new offer to stay within the gesture radius.
            approach(starter)
            approach(guest)
            starter.call("SendAction", action_id=10000)
            if not args.before:
                starter.call("SendAction", action_id=10000)
            guest.call("MultipleActionAccept", from_player_id=starter.uid, action_id=10000)
            if not args.before:
                guest.call("MultipleActionAccept", from_player_id=starter.uid, action_id=10000)
                starter.call("SendAction", action_id=10001)
                guest.call("SendAction", action_id=10002)
            for player in clients:
                notices = player.drain()
                events = [v for k, v in notices if k == "SendMultipleActionCompleteNotice" and v.action_id]
                invites = [v.action_id for k, v in notices if k == "SendMultipleActionNotice"]
                actions = [v.action_id for k, v in notices if k == "SendActionNotice" and v.action_id]
                if player in controls:
                    assert not (events or invites or actions)
                else:
                    assert len(events) == 1 and list(events[0].action_player_ids) == [starter.uid, guest.uid], events
                    assert invites == actions == [10000], (invites, actions)

        def stops(player):
            return [(v.from_player_id, list(v.action_player_ids)) for k, v in player.drain()
                    if k == "SendMultipleActionCompleteNotice" and v.action_id == 0]

        def expect_stop(before=False, departed=None, starter=a):
            for player in clients:
                if player is departed:
                    continue
                expected = [] if before or player in controls else [(starter.uid, [])]
                actual = stops(player)
                deadline = perf_counter() + 2
                while expected and not actual and perf_counter() < deadline:
                    sleep(.01)
                    actual += stops(player)
                assert actual == expected, (player.uid, actual, expected)

        def measure(active):
            return phase([a, b], witnesses, controls, args.frames, args.hz, active)

        data = dict(binary_sha256=hashlib.sha256(args.binary.read_bytes()).hexdigest(), direct_loopback=True,
                    same_room_observers=len(witnesses), other_room_observers=len(controls),
                    frames_per_actor=args.frames, target_hz_per_actor=args.hz)
        data["idle_before"] = measure(False)
        start_pair()
        data["paired"] = measure(True)
        counts = data["paired"]["same_room"]["keeping_notices"]
        assert counts == [2 * args.frames if args.before else 2] * len(witnesses), counts
        assert data["paired"]["other_room"]["keeping_notices"] == [0] * len(controls)
        if args.slow_reader:
            data["low_throughput"] = phase([a, b], witnesses, controls, args.frames, args.hz, True, paced=True)
            data["low_throughput"].update(payload_bytes=4096, reader_cap_bytes_per_second=96 * 1024,
                                         receive_buffer_bytes=16 * 1024)
            expected = 2 * args.frames if args.before else 2
            for label in ("same_room", "paced_reader"):
                assert all(n == expected for n in data["low_throughput"][label]["keeping_notices"])
            assert data["low_throughput"]["other_room"]["keeping_notices"] == [0] * len(controls)
        if not args.before:
            late = controls[0]
            active_scene = late.move_room(1)
            assert {v.player_id: v.status.id for v in active_scene.players if v.player_id in (a.uid, b.uid)} == {
                a.uid: 10001, b.uid: 10002}
            for player in clients:
                replays = [v for k, v in player.drain() if k == "SendMultipleActionCompleteNotice" and v.action_id]
                if player is late:
                    assert [(v.action_id, v.from_player_id, list(v.action_player_ids)) for v in replays] == [
                        (10000, a.uid, [a.uid, b.uid])], replays
                else:
                    assert not replays, replays
            late.move_room(2)
        b.call("SendAction", packet=9999, action_id=0)
        expect_stop(args.before)
        if not args.before:
            a.call("SendAction", action_id=0)
            assert not [v for player in clients for k, v in player.drain()
                        if k == "SendActionNotice" and v.action_id == 0]
            # A pre-stop update can still be in flight on the other socket.
            stale = pb.ScenePlayerActionStatus(id=10001)
            a.call("SceneInterActionPlayStatus", push_type=2, action_status=stale)
            assert not [v for player in clients for k, v in player.drain()
                        if k == "SceneInterActionPlayStatusNotice" and v.push_type == 2 and v.action_status == stale]
        info = controls[0].move_room(1)
        poses = sorted((v.player_id, v.status.id) for v in info.players if v.player_id in (a.uid, b.uid))
        assert poses == [(a.uid, 10001 if args.before else 0), (b.uid, 10002 if args.before else 0)], poses
        controls[0].move_room(2)
        data["idle_after"] = measure(False)
        if args.before:
            data["pair_stop"] = {"native_end_notices": 0, "retained_roles": [10001, 10002]}
            return data

        # Legacy callers can send packet zero and Mod frames can repeat their
        # bytes on purpose. Only an adjacent retransmission with an ID is removed.
        recorder = pb.PlayerSceneRecordReq()
        recorder.data.ping = 9103
        recorder.data.char_recorder_data_lst.add(char_id=101001).pos.x = 14
        recorder.data.MergeFromString(b"\xa2\x06\x04mod!")
        for packet in [9101] * 240 + [0, 0, 9102]:
            a.send("PlayerSceneRecordReq", recorder, packet)
        a.call("PlayerPing")
        for player in witnesses + controls:
            received = [
                body for kind, notice in player.drain() if kind == "PlayerSceneSyncDataNotice"
                for part in notice.data if part.player_id == a.uid
                for body in part.data if body.ping == 9103
            ]
            assert len(received) == (4 if player in witnesses else 0), len(received)
            assert all(body.SerializeToString() == recorder.data.SerializeToString() for body in received)

        # With fresh-packet retries coalesced, entering during a pending offer
        # must still show the original invitation without extending its expiry.
        a.call("SendAction", action_id=10000)
        offer = next(v for k, v in b.drain() if k == "SendMultipleActionNotice")
        for player in clients:
            player.drain()
        late = controls[0]
        late.move_room(1)
        for player in clients:
            seen = [(k, v.end_time) for k, v in player.drain()
                    if k in ("SendActionNotice", "SendMultipleActionNotice")]
            assert seen == ([("SendActionNotice", offer.end_time), ("SendMultipleActionNotice", offer.end_time)]
                            if player is late else [])
        late.move_room(2)
        a.call("SendAction", action_id=0)
        expect_stop()
        start_pair()
        a.call("SceneInterActionPlayStatus", push_type=2, action_status=stale)
        for player in witnesses + controls:
            revived = [v for k, v in player.drain() if k == "SceneInterActionPlayStatusNotice" and v.push_type == 2]
            assert [v.action_status for v in revived] == ([stale] if player in witnesses else [])
        b.call("SendAction", packet=9999, action_id=0)
        assert all(stops(player) == [] for player in clients)
        b.call("SceneInterActionPlayStatus", push_type=3, action_status=pb.ScenePlayerActionStatus(id=39))
        assert all(stops(player) == [] for player in clients)
        b.call("SceneInterActionPlayStatus", push_type=3, action_status=pb.ScenePlayerActionStatus(id=10002))
        expect_stop()
        start_pair()
        with ThreadPoolExecutor(2) as pool:
            cancellations = [pool.submit(player.call, "SendAction", action_id=0) for player in (a, b)]
            for cancelled in cancellations:
                cancelled.result()
        expect_stop()
        if len(witnesses) >= 2:
            third, fourth = witnesses[:2]
            make_friends(third, fourth)
            start_pair()
            start_pair(third, fourth)
            a.call("SendAction", action_id=0)
            expect_stop()
            fourth.call("SendAction", action_id=0)
            expect_stop(starter=third)
            # An accept can move a guest directly from one group to another.
            # A delayed keeping update from the first group must not overwrite
            # the second group's pose, even though the client uses a new RPC ID.
            start_pair()
            approach(third)
            third.call("SendAction", action_id=10010)
            b.call("MultipleActionAccept", from_player_id=third.uid, action_id=10010)
            for player in clients:
                transitions = [(v.action_id, v.from_player_id) for k, v in player.drain()
                               if k == "SendMultipleActionCompleteNotice"]
                assert transitions == ([] if player in controls else [(0, a.uid), (10010, third.uid)])
            current = pb.ScenePlayerActionStatus(id=10012)
            retired = pb.ScenePlayerActionStatus(id=10002)
            b.call("SendAction", action_id=retired.id)
            for state in (current, retired):
                b.call("SceneInterActionPlayStatus", push_type=2, action_status=state)
            for player in clients:
                received = player.drain()
                assert not [v for k, v in received if k in ("SendMultipleActionCompleteNotice", "SendActionNotice")]
                poses = [v.action_status for k, v in received if k == "SceneInterActionPlayStatusNotice"]
                assert poses == ([] if player in controls else [current]), poses
            late = controls[0]
            snapshot = late.move_room(1)
            assert next(p.status for p in snapshot.players if p.player_id == b.uid) == current
            active = [(v.action_id, v.from_player_id) for k, v in late.drain() if k == "SendMultipleActionCompleteNotice"]
            assert active == [(10010, third.uid)]
            late.move_room(2)
            b.call("SendAction", action_id=0)
            expect_stop(starter=third)
        # Transient pushes with identical bytes represent two separate events.
        a.call("SceneInterActionPlayStatus", push_type=1, action_status=pb.ScenePlayerActionStatus(id=39))
        a.call("SceneInterActionPlayStatus", push_type=1, action_status=pb.ScenePlayerActionStatus(id=39))
        for player in witnesses + controls:
            repeated = [v for k, v in player.drain() if k == "SceneInterActionPlayStatusNotice" and v.push_type == 1]
            assert len(repeated) == (2 if player in witnesses else 0)
        # Clients may distinguish poses through unknown nested protobuf fields.
        # Change just that field, then send the new state a second time.
        variations = []
        for marker in (b"A", b"B"):
            state = pb.ScenePlayerActionStatus(id=39)
            state.MergeFromString(b"\xa2\x06\x01" + marker)
            variations.append(state)
        for state in [*variations, variations[-1]]:
            a.call("SceneInterActionPlayStatus", push_type=2, action_status=state)
        for player in witnesses + controls:
            relayed = [v.action_status.SerializeToString() for k, v in player.drain()
                       if k == "SceneInterActionPlayStatusNotice" and v.push_type == 2]
            assert relayed == ([v.SerializeToString() for v in variations] if player in witnesses else [])
        start_pair()
        b.move_room(2)
        expect_stop(departed=b)
        scene = controls[0].move_room(1)
        owner = next(p for p in scene.players if p.player_id == a.uid)
        assert owner.status.id == 39  # An independent pose survives the partner leaving.
        controls[0].move_room(2)
        b.move_room(1)
        start_pair()
        b.call("PlayerOffline")
        expect_stop(departed=b)
        data["pair_stop"] = {"native_end_notices_per_room_observer": 1, "retained_roles": []}
        data["checked"] = ["same-room and cross-room delivery", "late join during invitation and playback",
                           "fresh and repeated packet IDs", "partner stop and simultaneous stops",
                           "partner stop echo does not replay to observers",
                           "240 equal-ID recorder retransmissions, packet zero, Mod payload bytes",
                           "stale keeping after stop", "same action in a new group",
                           "unrelated one-shots", "distinct nested Mod fields", "transfer", "logout"]
        if len(witnesses) >= 2:
            data["checked"].extend(["two independent pairs", "stale pose and role clip after replacement"])
        return data


if __name__ == "__main__":
    parser = ArgumentParser()
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--legacy", type=Path, default=ROOT.parent / "OverField-Server")
    parser.add_argument("--before", action="store_true", help="Assert the previous release's broadcast and stop defects")
    parser.add_argument("--observers", type=int, default=6)
    parser.add_argument("--frames", type=int, default=80)
    parser.add_argument("--hz", type=float, default=40)
    parser.add_argument("--slow-reader", action="store_true", help="Also run with one downstream capped at 96 KiB/s")
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    if min(args.observers, args.frames, args.hz) <= 0:
        parser.error("--observers, --frames and --hz must be positive")
    if args.slow_reader and args.observers < 2:
        parser.error("--slow-reader needs two or more same-room observers")
    args.binary = args.binary.resolve()
    result = json.dumps(exercise(args), indent=2)
    if args.output:
        args.output.write_text(result + "\n", encoding="utf-8")
    print(result)
