"""Check native caret submission, expression-only chat, durable fallback and rate limits."""
from argparse import ArgumentParser
from contextlib import ExitStack, closing
from http.client import HTTPConnection
from itertools import count
import json
import os
from pathlib import Path
import secrets
import socket
import subprocess
import sys
from tempfile import TemporaryFile
from time import monotonic, sleep
from urllib.parse import urlsplit, urlunsplit
from uuid import uuid4

sys.path.insert(0, str(Path(__file__).resolve().parent))
from archive_retirement import ROOT, connection
from archive_roundtrip import of_rebuild, test_ports


def run(binary, legacy, before):
    of_rebuild.load_legacy(legacy)
    sys.path.insert(0, str(legacy / "tests"))
    from test_game_realm import MsgId, encode, join_after_intro, login, pb, receive

    base = os.environ["OFSF_DATABASE_URL"]
    database = "chat_emotes_" + uuid4().hex
    dsn = urlunsplit(urlsplit(base)._replace(path="/" + database))
    game, http = test_ports()
    sequence = count(10001)

    def recv(sock, msg, packet=None):
        target = getattr(MsgId, msg)
        for _ in range(350):
            header, body = receive(sock)
            if header.msg_id == target and (packet is None or header.packet_id == packet):
                return getattr(pb, msg).FromString(body)
        raise AssertionError(msg)

    def call(sock, name, **fields):
        packet = next(sequence)
        msg = getattr(pb, name + "Req")(**fields)
        sock.sendall(encode(getattr(MsgId, name + "Req"), msg.SerializeToString(), packet))
        return recv(sock, name + "Rsp", packet)

    with ExitStack() as stack:
        admin = stack.enter_context(connection(base))
        admin("CREATE DATABASE " + database)
        stack.callback(admin, "DROP DATABASE " + database + " WITH (FORCE)")
        query = stack.enter_context(connection(dsn))
        log = stack.enter_context(TemporaryFile())
        env = dict(os.environ, OFSF_DATABASE_URL=dsn, OF_ACCOUNT_REGISTRATION="open")
        server = subprocess.Popen(
            [str(binary), "--resources", str(legacy / "resources"), "--pg-connections", "4",
             "--game", f"127.0.0.1:{game}", "--http", f"127.0.0.1:{http}"],
            env=env, stdout=log, stderr=subprocess.STDOUT,
        )

        def stop():
            server.terminate()
            server.wait(timeout=15)

        stack.callback(stop)
        until = monotonic() + 50
        while True:
            try:
                with socket.create_connection(("127.0.0.1", http), timeout=.5):
                    break
            except OSError:
                if monotonic() >= until or server.poll() is not None:
                    log.seek(0)
                    raise RuntimeError(log.read().decode(errors="replace")[-1500:])
                sleep(.05)

        def post(action, **values):
            with closing(HTTPConnection("127.0.0.1", http, timeout=10)) as conn:
                conn.request("POST", "/local/v1/accounts/" + action, json.dumps(values),
                             {"Content-Type": "application/json"})
                result = conn.getresponse()
                assert result.status in (200, 201), result.status
                return json.load(result)

        def player(name):
            profile = post("register", username="emote-" + name, nickname="表情" + name,
                           password=secrets.token_urlsafe(22))
            grant = post("launch", slot=profile["slot"], ticket=profile["ticket"])
            stream, _, uid = login(game, grant["ticket"])
            stack.enter_context(closing(stream))
            join_after_intro(stream)
            return stream, uid

        a, sender = player("Alice")
        b, recipient = player("Bob")
        result = call(a, "SendChatMsg", type=pb.ChatChannel_ChatRoom, expression=101)
        if before:
            assert result.status == pb.StatusCode_BAD_REQ, result
            print("Reproduced released binary refusing expression-only chat (status=3).")
            return
        assert result.status == pb.StatusCode_OK and not result.text, result
        world = recv(b, "ChatMsgNotice")
        assert (world.type, world.msg.player_id, world.msg.expression, world.msg.text) == (1, sender, 101, "")

        def send(kind, text="", expression=0, target=0, status=pb.StatusCode_OK):
            reply = call(a, "SendChatMsg", type=kind, player_id=target, text=text, expression=expression)
            assert reply.status == status, (kind, expression, reply)
            return reply

        def age(kind):
            # Keep messages inside the repeated-content window without sleeping
            # through each per-channel cooldown in the test.
            query(f"UPDATE of_native_chat_pace SET sent=sent-4000 WHERE uid={sender} AND kind={kind} AND sent>0")

        for _ in range(1):
            age(1)
            send(1, expression=101)
            assert recv(b, "ChatMsgNotice").msg.expression == 101
        age(1)
        send(1, expression=101, status=pb.StatusCode_REQUESTS_TOO_FREQUENT)
        send(1, expression=102)
        assert recv(b, "ChatMsgNotice").msg.expression == 102
        send(0, expression=101)
        notice = recv(b, "ChatMsgNotice")
        assert (notice.type, notice.msg.expression) == (0, 101)
        send(1, status=pb.StatusCode_BAD_REQ)
        send(1, expression=0xffffffff, status=pb.StatusCode_CFG_NOT_FOUND)

        chat = json.loads((legacy / "resources/data/Chat.json").read_bytes())
        achievements = json.loads((legacy / "resources/data/Achieve.json").read_bytes())
        missing = next(row for row in chat["chat_emotion"]["datas"] if row["i_d"] == 612031)
        rule = missing["achieve_condition_i_d"]
        goal = next(row["count_param"] for row in achievements["achieve"]["datas"] if row["i_d"] == rule)
        query(f"DELETE FROM of_native_econ_achievements WHERE uid={sender} AND achievement={rule}")
        send(2, expression=612031, target=recipient, status=pb.StatusCode_CFG_NOT_FOUND)
        query(f"INSERT INTO of_native_econ_achievements (uid,achievement,count) VALUES({sender},{rule},{goal})")
        fallback = "[此版本无表情图片]"
        assert send(2, expression=612031, target=recipient).text == fallback
        private = recv(b, "ChatMsgNotice").msg
        assert (private.expression, private.text) == (0, fallback)
        history = call(b, "PrivateChatMsgRecord", target_player_id=sender)
        assert history.msg_record[0] == private
        stored, = query(f"SELECT encode(body,'hex') FROM of_native_messages WHERE sender={sender} AND kind=2")
        raw = pb.ChatMsgData.FromString(bytes.fromhex(stored))
        assert raw.expression == 612031 and raw.text == ""

        age(2)
        original = "甲[em:622027:a9][em:101]乙[em:123456:aa]"
        shown = "甲[莫 | 真相大白][em:101]乙[em:123456:aa]"
        assert send(2, text=original, target=recipient).text == shown
        assert recv(b, "ChatMsgNotice").msg.text == shown
        history = call(b, "PrivateChatMsgRecord", target_player_id=sender)
        assert [item.text for item in history.msg_record] == [shown, fallback]

        # An independent sender avoids exercising the previous emote cooldown here.
        editor, editor_uid = player("Editor")
        expected = "在这里我要加几个字"
        reply = call(editor, "SendChatMsg", type=pb.ChatChannel_ChatRoom, text="在这里\n我要加几个字")
        assert (reply.status, reply.text) == (pb.StatusCode_OK, expected), reply
        notice = recv(b, "ChatMsgNotice")
        assert (notice.type, notice.msg.player_id, notice.msg.text) == (pb.ChatChannel_ChatRoom, editor_uid, expected)
        stored, = query(f"SELECT content FROM of_native_messages WHERE sender={editor_uid} AND kind=1")
        assert stored == expected

    print("PASS caret submission, world/nearby emotes, per-expression repeat limit, achievement lock, DM/live/history fallback, and inline Mod tags")


if __name__ == "__main__":
    parser = ArgumentParser()
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--legacy", type=Path, default=ROOT.parent / "OverField-Server")
    parser.add_argument("--before", action="store_true")
    args = parser.parse_args()
    run(args.binary.resolve(), args.legacy.resolve(), args.before)
