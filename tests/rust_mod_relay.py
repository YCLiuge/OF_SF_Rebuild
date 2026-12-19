"""Optional WSS checks run by rust_mod_bridge.py --tls --relay-ingress <binary>.

Uses only that fixture's temporary accounts, WebSocket listeners and PostgreSQL database.
"""
from hashlib import sha256
from itertools import count
import json
import socket
from time import monotonic, sleep

from websockets.exceptions import ConnectionClosed


def check_role_binding_compatibility(ipc):
    from google.protobuf import descriptor_pb2, descriptor_pool, message_factory

    # Recreate the pre-wire_uid schema in a separate pool, without altering
    # the generated bindings used by the real test services.
    schema = descriptor_pb2.FileDescriptorProto.FromString(ipc.DESCRIPTOR.serialized_pb)
    binding = next(message for message in schema.message_type if message.name == "RoleBinding")
    assert [(field.name, field.number) for field in binding.field] == [
        ("binding_id", 1), ("role_uid", 2), ("allowed", 3),
        ("public_chat_send_scopes", 4), ("wire_uid", 5)]
    del binding.field[4]
    pool = descriptor_pool.DescriptorPool()
    pool.Add(schema)
    legacy = message_factory.GetMessageClass(pool.FindMessageTypeByName(ipc.RoleBinding.DESCRIPTOR.full_name))
    old = legacy(binding_id=1234, role_uid=5678, allowed=[ipc.CAPABILITY_CHAT_PUBLIC_SEND])
    old.public_chat_send_scopes.add(access_generation=99).stream.channel_id = 7
    encoded = old.SerializeToString()
    current = ipc.RoleBinding.FromString(encoded)
    assert current.wire_uid == 0 and current.SerializeToString() == encoded
    current.wire_uid = 11223344
    read_by_old = legacy.FromString(current.SerializeToString())
    read_by_old.DiscardUnknownFields()
    assert read_by_old == old
    print("PASS RoleBinding tags 1-4 round-trip in both schemas, missing wire_uid defaults to zero")


def line(command, **fields):
    return (command + " " + json.dumps(fields, separators=(",", ":"), ensure_ascii=False) + "\n").encode()


class Relay:
    """A line can straddle several binary messages, even inside a UTF-8 character."""

    def __init__(self, ws, physical, nick):
        self.ws = ws
        self.pending = bytearray()
        default = self.read("WELCOME")["defaultChannel"]
        self.channel = str(physical) if physical is not None else default
        self.nick = nick
        assert default == self.channel
        hello = line("HELLO", id=1, nick=nick)
        middle = hello.index(nick.encode()) + 1
        ws.send(hello[:middle])
        ws.send(hello[middle:] + line("PING", id=2))
        welcome = self.read("OK", 1)
        assert welcome["channels"] == ([self.channel] if self.channel else []) and welcome["nick"] == nick
        self.identity = welcome["sessionId"]
        assert self.identity and self.read("PONG", 2)["id"] == 2

    def read(self, expected, number=None):
        deadline = monotonic() + 8
        while True:
            while b"\n" not in self.pending:
                block = self.ws.recv(timeout=max(.01, deadline - monotonic()))
                assert isinstance(block, bytes) and 0 < len(block) <= 16384
                self.pending.extend(block)
                assert len(self.pending) <= 256 * 1024
            raw, _, self.pending = self.pending.partition(b"\n")
            # The server sends a bodyless heartbeat. A client-initiated ping
            # with an id still uses the JSON form handled below.
            if raw.rstrip(b"\r") == b"PING":
                self.ws.send(b"PONG\n")
                continue
            command, body = raw.decode().strip().split(" ", 1)
            message = json.loads(body)
            if command == "PING":
                self.ws.send(line("PONG", **message))
                continue
            if command == "EVENT":
                continue  # Join and leave announcements can interleave with replies.
            assert command == expected, (expected, command, message.get("code"))
            assert number is None or message["id"] == number
            return message

    def call(self, command, number, error=None, **fields):
        data = line(command, id=number, **fields)
        for offset in range(0, len(data), 16384):
            self.ws.send(data[offset:offset + 16384])
        response = self.read("ERR" if error else "OK", number)
        if error:
            assert response["code"] == error
        return response

    def closed(self, expected=1008):
        deadline = monotonic() + 8
        try:
            while True:
                self.ws.recv(timeout=max(.01, deadline - monotonic()))
                assert monotonic() < deadline, "relay did not close"
        except ConnectionClosed as closed:
            assert closed.rcvd is not None and closed.rcvd.code == expected, closed.code


class Plain:
    """Exercise the same line protocol without presenting a game binding."""

    def __init__(self, stream):
        self.stream = stream
        self.send = stream.sendall

    def recv(self, timeout):
        self.stream.settimeout(timeout)
        return self.stream.recv(16384)


def verify_board_and_game(host, partner, serial):
    # The board budget is in UTF-8 bytes, including multibyte characters.
    board = "画" * 8000
    assert host.call("BOARD", next(serial), channel=host.channel, text=board)["delivered"] == 1
    assert partner.read("BOARDMSG")["text"] == board
    host.call("BOARD", next(serial), channel=host.channel, text=board + "!", error="board_msg_too_large")
    info = host.call("GAME_CREATE", next(serial), room="studio")["room"]
    assert info["hostId"] == host.identity and info["channel"] == host.channel
    joined = partner.call("GAME_JOIN", next(serial), room=info["room"])["room"]
    assert len(joined["members"]) == 2 and joined["instanceId"] == info["instanceId"]
    assert host.read("GAME_EVENT")["type"] == "join"
    target = dict(room=info["room"], instanceId=info["instanceId"])
    assert partner.call("GAME_SEND", next(serial), **target, text="line")["delivered"] == 1
    update = host.read("GAME_MSG")
    assert (update["fromId"], update["toId"], update["text"]) == (partner.identity, host.identity, "line")
    block = "x" * 32768
    assert host.call("GAME_SEND", next(serial), **target, text=block)["delivered"] == 1
    assert partner.read("GAME_MSG")["text"] == block
    host.call("GAME_SEND", next(serial), **target, text=block + "!", error="game_msg_too_large")
    host.call("GAME_LEAVE", next(serial), **target)
    assert partner.read("GAME_EVENT")["type"] == "closed"
    print("PASS BOARD 24000 UTF-8 bytes, GAME create/join/send/close, 32768-byte payload")


def verify_home(host, viewer, plain, serial):
    def msg(peer, text, expected=0, error=None):
        reply = peer.call("MSG", next(serial), channel=host.channel, text=text, error=error)
        if not error:
            assert reply["channel"] == host.channel and reply["delivered"] == expected

    msg(host, "LH2:{}", error="home_not_subscribed")
    msg(host, "LHP1:on")
    msg(host, "LHP1:on")
    msg(host, "LH2:{}")
    msg(viewer, "LHP1:on")
    batch = "0123456789abcdef0123456789abcdef"
    frames = ["LH1:{}", "LH2:" + json.dumps(dict(Kind="begin", Batch=batch, Count=0)),
              "LH2:" + json.dumps(dict(Kind="end", Batch=batch)), "LHM1:" + "x" * 32000, "LHMH1:2:1"]
    for payload in frames:
        msg(host, payload, 1)
        received = viewer.read("MSG")
        assert received["from"] == host.nick and received["text"] == payload
    # HomeMechanisms.cs accepts up to 286 ordered chunks at 7000 base64
    # characters each. The relay treats the data as opaque and retains order.
    for index in range(286):
        chunk = "LHM1:" + json.dumps(dict(Batch=batch, Index=index, Count=286, Data="A" * 7000))
        msg(host, chunk, 1)
        assert viewer.read("MSG")["text"] == chunk
    msg(viewer, "LHP1:off")
    msg(viewer, "LH2:{}", error="home_not_subscribed")
    msg(host, "LH2:{}")
    msg(host, "LHP1:off")
    # The next real chat message fences both queues. A leaked control or
    # layout frame would precede it, including on the plain TCP listener.
    msg(host, "hello", 2)
    for participant in (viewer, plain):
        assert participant.read("MSG")["text"] == "hello"
    print("PASS LocalHome opt-in/off, four prefixes, 286 chunks, WSS fragmentation, uninterested TCP peer")


def arcade_lobby(host, guest, serial):
    """Exercise the raw extension through both authenticated ACCOUNT gateways."""
    def change(sender, action, receiver=None, **fields):
        reply = sender.call("ARCADE", next(serial), channel=sender.channel, action=action, **fields)
        event = sender.read("ARCADE_EVENT")
        assert event["type"] == action and event["arcade"] == reply["arcade"]
        assert event["rooms"] == reply["rooms"] and event["serverNowMs"] == reply["serverNowMs"]
        if receiver:
            assert receiver.read("ARCADE_EVENT") == event
        return reply["arcade"]

    created = change(host, "create", headId=17)
    match = created["matchId"]
    assert created["hostId"] == host.identity and created["players"][0]["headId"] == 17
    # Both peers previously used SCREEN. Only the host is listening to ARCADE.
    # A leaked create event or a broadcast of a snapshot fails the next read.
    snapshot = guest.call("ARCADE", next(serial), channel=guest.channel, action="snapshot")
    assert not snapshot["arcade"]["exists"] and snapshot["rooms"][0]["matchId"] == match
    joined = change(guest, "join", host, matchId=match, headId=42)
    assert [p["id"] for p in joined["players"]] == [host.identity, guest.identity]
    guest.call("ARCADE", next(serial), error="not_arcade_host",
               channel=guest.channel, action="start", matchId=match)
    beacon = dict(scene="test", ownerId=123, placed=True, x=0.5, y=0, z=-3, yaw=90)
    assert change(host, "beacon", guest, matchId=match, beacon=beacon)["beacon"] == beacon
    return match


def exercise(player, session, post, bind, rust, python, alice, bob, channel, move_bob, social, names, tcp,
             login_uids, mute):
    physical, label = channel
    # Use the numeric identities from the native 1002 replies. Display names
    # can change in the same session and are not scene-player identifiers.
    assert len(set(login_uids)) == 2 and all(uid > 0 for uid in login_uids)

    def assert_sender(notice, uid):
        assert type(notice.get("fromUid")) is int and notice["fromUid"] == uid

    serial = count(100)
    assert player.ClientMessage.DESCRIPTOR.fields_by_name["open_relay"].number == 4
    assert player.Reply.DESCRIPTOR.fields_by_name["relay_ready"].number == 5
    assert player.OpenRelay.DESCRIPTOR.fields_by_name["ticket"].number == 1
    assert player.RelayReady.DESCRIPTOR.fields_by_name["channel_id"].number == 1

    def issue(port, grant):
        ticket = post("mod-bind", account_port=port, **grant)["ticket"]
        return bytes.fromhex(ticket)

    def open_relay(ws, ticket):
        assert ws.request.path == "/mod/v1/session" and ws.request.headers["Sec-WebSocket-Version"] == "13"
        assert ws.response.status_code == 101 and ws.subprotocol == "ofsf.mod.player.v1"
        request = player.ClientMessage(request_id=1, open_relay=player.OpenRelay(ticket=ticket))
        ws.send(request.SerializeToString())
        result = player.ServerMessage.FromString(ws.recv(timeout=8)).reply
        assert result.request_id == 1
        return result

    def enter(ws, secret, expected, nick):
        reply = open_relay(ws, secret)
        assert reply.HasField("relay_ready"), ("OpenRelay", reply.WhichOneof("result"), reply.failure.code)
        assert reply.relay_ready.channel_id == expected > 0
        return Relay(ws, expected, nick)

    next_private = 0

    def private(left, right, allowed, burst=False):
        # Give each relationship probe a fresh allowance. A rate rejection
        # also says target_offline and must not mask a broken friend check.
        nonlocal next_private
        if left.nick in names and right.nick in names:
            sleep(max(0, next_private - monotonic()))
        for sender, recipient in ((left, right), (right, left)):
            number = next(serial)
            digest = sha256(f"private-{number}".encode()).hexdigest()
            ack = sender.call("EMOJIPRIVATE", number, to=recipient.nick, hash=digest,
                              error=None if allowed else "target_offline")
            if allowed:
                assert ack["hash"] == digest
                assert recipient.read("EMOJIPRIVATEMSG") == {
                    "from": sender.nick, "to": recipient.nick, "hash": digest}
                if burst:
                    sender.call("EMOJIPRIVATE", next(serial), to=recipient.nick, hash=digest,
                                error="target_offline")
            # PONG is queued after any delivery. A leaked or duplicated private
            # notification fails the next read, even if the sender got an ERR.
            fence = next(serial)
            recipient.ws.send(line("PING", id=fence))
            recipient.read("PONG", fence)
        if left.nick in names and right.nick in names:
            next_private = monotonic() + 1.05

    def partitioned(left, right):
        sleep(1.05)
        for user, absent in ((left, right), (right, left)):
            user.call("JOIN", next(serial), error="not_in_channel", channel=absent.channel)
            for verb in ("BOARD", "MSG"):
                user.call(verb, next(serial), error="not_in_channel", channel=absent.channel, text="outside")
                assert user.call(verb, next(serial), channel=user.channel, text="inside")["delivered"] == 0
            listing = user.call("LIST", next(serial))
            assert listing["online"] == 1 and listing["joined"] == [user.channel]
            assert [room["name"] for room in listing["channels"]] == [user.channel]
        sleep(1.05)
        for user, uid in zip((left, right), login_uids):
            user.ws.send(line("EMOJI", id=next(serial), channel=user.channel, action="send",
                              name="[mod-emoji:v2:w:]", hash=digest))
            notice = user.read("EMOJIMSG")
            assert notice["from"] == user.nick
            assert_sender(notice, uid)
            assert user.read("OK")["hash"] == digest

    with session(python) as invalid:
        assert open_relay(invalid, bytes(31)).failure.code == player.ERROR_CODE_INVALID_ARGUMENT

    # Obtain both tickets from the respective public ACCOUNT route, never from a test-only API.
    first = issue(rust, alice)
    with session(rust) as aw, session(python) as bw:
        a = enter(aw, first, physical, names[0])
        b = enter(bw, issue(python, bob), physical, names[1])
        with session(python) as replay:
            assert open_relay(replay, first).failure.code == player.ERROR_CODE_BIND_REQUIRED
        with session(rust) as reused:
            assert bind(reused, first).failure.code == player.ERROR_CODE_BIND_REQUIRED
        assert a.call("JOIN", 3, channel=a.channel)["alreadyMember"]
        # A chat-only connection must not receive unsolicited watch traffic.
        # Snapshot is the managed watch panel's opt-in. A legacy TCP client
        # continues to receive push events without first requesting a snapshot.
        def control(action, **fields):
            number = next(serial)
            aw.send(line("SCREEN", id=number, channel=a.channel, action=action, **fields))
            pushed = a.read("SCREENMSG")
            assert a.read("OK", number)["screen"] == pushed
            assert pushed["channel"] == a.channel
            return pushed

        placed = control("create", placement=dict(x=1, y=2, z=3, yaw=0, width=5))
        assert placed["exists"] and placed["ownerId"] == a.identity
        # A previous unexpected SCREENMSG will fail this read.
        snap = b.call("SCREEN", next(serial), channel=b.channel, action="snapshot")["screen"]
        assert snap["version"] == placed["version"] and snap["ownerId"] == a.identity
        with socket.create_connection(("127.0.0.1", tcp), timeout=5) as watcher:
            guest_viewer = Relay(Plain(watcher), None, "兼容观众")
            guest_viewer.call("JOIN", next(serial), channel=a.channel)
            change = control("setVideo", bvid="BV1xx411c7mD", page=2)
            assert b.read("SCREENMSG") == guest_viewer.read("SCREENMSG") == change
        removed = control("remove")
        assert not removed["exists"] and b.read("SCREENMSG") == removed
        print("PASS SCREEN watch opt-in, shared owner and late snapshot, legacy TCP push")
        # More than one full binary frame on the wire in each direction.
        picture = json.dumps({"Kind": "snapshot", "Transfer": "fixture", "padding": "x" * 17000})
        assert a.call("BOARD", 4, channel=a.channel, text=picture)["delivered"] == 1
        forwarded = b.read("BOARDMSG")
        assert (forwarded["channel"], forwarded["fromId"], forwarded["from"], forwarded["text"]) == (
            a.channel, a.identity, a.nick, picture)
        verify_board_and_game(a, b, serial)

        digest = sha256(b"fixture-emoji").hexdigest()
        # Deny the sender's speech only. Existing connections, incoming private
        # emoji and gameplay must keep working, as must speech after unmute.
        mute(True)
        a.call("EMOJI", next(serial), channel=a.channel, action="send", name="笑脸",
               hash=digest, error="chat_rejected")
        a.call("MSG", next(serial), channel=a.channel, text="muted", error="chat_rejected")
        a.call("MSG", next(serial), channel=a.channel, text="[mod-emoji:v1:]" + digest,
               error="chat_rejected")
        a.call("EMOJIPRIVATE", next(serial), to=b.nick, hash=digest, error="target_offline")
        assert b.call("EMOJIPRIVATE", next(serial), to=a.nick, hash=digest)["hash"] == digest
        assert a.read("EMOJIPRIVATEMSG")["from"] == b.nick
        assert a.call("MSG", next(serial), channel=a.channel, text="boat stop")["delivered"] == 1
        assert b.read("MSG")["text"] == "boat stop"
        mute(False)
        next_private = monotonic() + 1.05
        private(a, b, True, burst=True)
        print("PASS live mute and unmute, inbound private emoji and gameplay while muted")
        social("block")
        private(a, b, False)
        social("unblock")
        private(a, b, True)
        aw.send(line("EMOJI", id=6, channel=a.channel, action="send", name="笑脸", hash=digest))
        for user in (a, b):
            notice = user.read("EMOJIMSG")
            assert notice["channel"] == a.channel and notice["hash"] == digest and notice["from"] == a.nick
            assert_sender(notice, login_uids[0])
        assert a.read("OK", 6)["hash"] == digest
        print("PASS EMOJIMSG fromUid matches native login on sender and observer")
        # Ordinary MSG, new emoji and legacy text stickers share a sender's
        # allowance. A denied post must never reach the other gateway.
        a.call("MSG", next(serial), channel=a.channel, text="too fast", error="chat_rejected")
        sleep(1.05)
        fallback = "[mod-emoji:v2:w:]" + digest
        assert a.call("MSG", next(serial), channel=a.channel, text=fallback)["delivered"] == 1
        assert b.read("MSG")["text"] == fallback
        sleep(1.05)
        a.call("EMOJI", next(serial), channel=a.channel, action="send", name="renamed",
               hash=digest, error="chat_rejected")
        # A different message succeeds immediately. Its delivery fences the
        # previous denials, and exercises binary gameplay during cooldown.
        for text in ("other", "boatB%", "boat stop"):
            assert a.call("MSG", next(serial), channel=a.channel, text=text)["delivered"] == 1
            assert b.read("MSG")["text"] == text
        a.call("MSG", next(serial), channel=a.channel, text="boat stop!", error="chat_rejected")
        sleep(1.05)
        print("PASS private/public pacing, legacy sticker repeat checks, boat and home isolation")
        with socket.create_connection(("127.0.0.1", tcp), timeout=5) as raw1, \
                socket.create_connection(("127.0.0.1", tcp), timeout=5) as raw2:
            guest = Relay(Plain(raw1), None, "来客甲")
            guest.call("JOIN", next(serial), channel=a.channel)
            verify_home(a, b, guest, serial)
            private(a, guest, False)
            private(guest, Relay(Plain(raw2), None, "来客乙"), True)
        print("PASS WSS v13, replay, BOARD, same-channel private, blacklist, TCP compatibility and isolation")

        # A physical move must close the old relay. Merely changing a JSON channel is not enough.
        match = arcade_lobby(b, a, serial)
        other = move_bob(2 if label != 2 else 1)
        assert other != physical
        b.closed()
        transfer = a.read("ARCADE_EVENT")
        assert transfer["type"] == "leave" and transfer["arcade"]["matchId"] == match
        assert transfer["arcade"]["hostId"] == a.identity and transfer["arcade"]["beacon"] is None
        assert transfer["rooms"][0]["playerCount"] == 1
        with session(python) as moved:
            away = enter(moved, issue(python, bob), other, b.nick)
            away.call("ARCADE", next(serial), error="not_in_channel", channel=a.channel,
                      action="snapshot", matchId=match)
            away.call("ARCADE", next(serial), error="stale_arcade", channel=away.channel,
                      action="join", matchId=match)
            assert away.call("ARCADE", next(serial), channel=away.channel, action="snapshot")["rooms"] == []
            assert a.call("ARCADE", next(serial), channel=a.channel, action="leave", matchId=match)["rooms"] == []
            assert not a.read("ARCADE_EVENT")["arcade"]["exists"]
            partitioned(a, away)
            print("PASS ARCADE independent opt-in, directory, host checks, beacon, native move handoff, "
                  "stale match isolation and final leave on both WSS gateways")
            private(a, away, False)
            social("request")
            private(a, away, False)
            social("accept")
            private(a, away, True)
            partitioned(a, away)
            social("one_sided")
            private(a, away, False)
            social("repair")
            private(a, away, True)
            social("rename")
            private(a, away, False)
            social("restore")
            private(a, away, True)
            social("delete")
            private(a, away, False)
            social("befriend")
            private(a, away, True)
            social("block")
            private(a, away, False)
            social("unblock")
            private(a, away, False)
            social("befriend")
            distant = move_bob(3 if label != 3 else 4, scene=2)
            assert distant != physical
            away.closed()
        with session(python) as moved:
            far = enter(moved, issue(python, bob), distant, b.nick)
            private(a, far, True)
            partitioned(a, far)
            assert move_bob(label) == physical
            far.closed()
        with session(python) as spoof:
            impostor = enter(spoof, issue(python, bob), physical, b.nick.swapcase())
            private(a, impostor, False)
        social("delete")
        assert post("mod-revoke", account_port=rust, **alice) == {"revoked": True}
        a.closed()
        print("PASS cross-channel and cross-map mutual friendship, pending, partial, deletion, block, "
              "live rename, spoof denial, no misdelivery, BOARD/MSG/LIST isolation and revocation")
    with session(python) as invalid:
        peer = enter(invalid, issue(python, bob), physical, names[1])
        invalid.send(b"x" * 16385)
        peer.closed(1002)
        print("PASS bad ticket length and 16385-byte binary message rejected")
