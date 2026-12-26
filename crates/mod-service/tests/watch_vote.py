"""Run with python crates/mod-service/tests/watch_vote.py path/to/of-mod-service."""
from contextlib import closing, contextmanager, ExitStack
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
from loopback import Client, launch


PLACE = {"placement": {"x": 1, "y": 0, "z": 2, "yaw": 20, "width": 2}}
VIDEO = {"bvid": "BV1xx411c7mD", "page": 1}


@contextmanager
def room(exe, *names):
    with ExitStack() as stack:
        port, = stack.enter_context(launch(
            exe, "realtime", "--listen", "127.0.0.1:0", "--default-channel", "4", "--workers", "2"))
        peers = [stack.enter_context(closing(Client(port, name))) for name in names]
        for peer in peers:
            assert not snapshot(peer)["exists"]
        yield peers
        for peer in peers:
            # A ping after each scenario catches duplicate notifications and unexpected disconnects.
            peer.send("PING", id=99)
            assert peer.read("PONG") == {"id": 99}


def snapshot(peer):
    peer.send("SCREEN", channel="4", action="snapshot")
    return peer.read("OK")["screen"]


def change(peer, *others, action, **fields):
    peer.send("SCREEN", channel="4", action=action, **fields)
    public = peer.read("SCREENMSG")
    result = peer.read("OK")["screen"]
    assert public == {k: v for k, v in result.items() if k != "hasVoted"}
    for other in others:
        assert other.read("SCREENMSG") == public
    return result


def deny(peer, code, action, **fields):
    peer.send("SCREEN", channel="4", action=action, **fields)
    peer.error(code)


def finish(state):
    return {"screenId": state["screenId"], "version": state["version"]}


def ballot(state):
    return {"screenId": state["screenId"], "voteRound": state["voteRound"]}


def cleared(state, previous):
    assert not state["exists"] and not state["isPlaying"]
    assert state["ownerId"] == state["ownerName"] == state["bvid"] == ""
    assert state["liveRoomId"] == 0 and state["placement"] is None
    assert state["version"] == previous["version"] + 1


def completion(exe):
    with room(exe, "Owner", "观众") as (owner, viewer):
        def control(action, **fields):
            return change(owner, viewer, action=action, **fields)

        first = control("create", **PLACE)
        assert first["screenId"] and first["voteRound"] > 0
        assert first["releaseVotes"] == first["voteEndsAtMs"] == 0
        live = control("setLive", roomId=11)
        deny(owner, "bad_screen", "finish", **finish(live))
        paused = control("setVideo", **VIDEO)
        deny(owner, "bad_screen", "finish", **finish(paused))
        playing = control("play")
        deny(viewer, "not_screen_owner", "finish", **finish(playing))
        moved = control("seek", positionMs=12345)
        deny(owner, "screen_changed", "finish", **finish(playing))
        for peer in (viewer, owner):
            peer.send("SCREEN", channel="4", action="snapshot", durationMs=60000, **finish(moved))
            status = peer.read("OK")["screen"]
            assert status["isPlaying"] and status["version"] == moved["version"]
            assert status["positionMs"] >= moved["positionMs"]
        # A single other viewer cannot force release. Voting must not invalidate the end signal.
        one = change(viewer, owner, action="voteRelease", **ballot(moved))
        assert one["releaseVotes"] == 1 and one["votesNeeded"] == 2
        assert one["version"] == moved["version"]
        cleared(control("finish", **finish(moved)), moved)
        deny(owner, "screen_missing", "finish", **finish(moved))
        new = control("create", **PLACE)
        assert new["screenId"] != first["screenId"]
        deny(viewer, "screen_changed", "voteRelease", **ballot(moved))
        deny(owner, "screen_changed", "finish", **finish(moved))
        cleared(control("remove"), new)


def small_group(exe):
    with room(exe, "Host", "A", "B") as (host, a, b):
        # Keep a game room open throughout. Forced release must preserve its original host.
        host.send("GAME_CREATE", room="puzzle")
        game = host.read("OK")["room"]
        a.send("GAME_JOIN", room="puzzle")
        assert a.read("OK")["room"]["hostId"] == host.identity
        assert host.read("GAME_EVENT")["type"] == "join"
        current = change(host, a, b, action="create", **PLACE)
        assert current["votesNeeded"] == 2
        vote = ballot(current)
        deny(host, "not_screen_viewer", "voteRelease", **vote)
        deny(a, "bad_screen", "voteRelease", **vote, voterId=b.identity)
        one = change(a, host, b, action="voteRelease", **vote)
        assert one["releaseVotes"] == 1 and one["version"] == current["version"]
        assert 0 < one["voteEndsAtMs"] - one["serverTimeMs"] <= 60000
        a.send("SCREEN", channel="4", action="voteRelease", id=7, **vote)
        reply = a.read("OK")
        assert reply["id"] == 7 and reply["screen"]["releaseVotes"] == 1
        assert reply["screen"]["voteEndsAtMs"] == one["voteEndsAtMs"]
        assert snapshot(a)["hasVoted"] is True
        assert snapshot(b)["hasVoted"] is False and snapshot(host)["hasVoted"] is False
        cleared(change(b, host, a, action="voteRelease", **vote), current)
        deny(host, "screen_cooldown", "create", **PLACE)
        host.send("GAME_SEND", room="puzzle", instanceId=game["instanceId"], text="still here")
        assert host.read("OK")["delivered"] == 1
        msg = a.read("GAME_MSG")
        assert msg["fromId"] == host.identity and msg["instanceId"] == game["instanceId"]
        host.send("MSG", channel="4", text="still here")
        assert host.read("OK")["delivered"] == 2
        for peer in (a, b):
            assert peer.read("MSG")["text"] == "still here"
        next_screen = change(a, host, b, action="create", **PLACE)
        assert next_screen["ownerId"] == a.identity
        deny(b, "screen_changed", "voteRelease", **vote)
        deny(host, "not_screen_owner", "remove")
        cleared(change(a, host, b, action="remove"), next_screen)


def large_group(exe):
    with room(exe, "Owner", "One", "Two", "Three", "Four") as (owner, a, b, c, d):
        state = change(owner, a, b, c, d, action="create", **PLACE)
        assert state["votesNeeded"] == 3
        vote = ballot(state)
        change(a, owner, b, c, d, action="voteRelease", **vote)
        source = change(owner, a, b, c, d, action="setVideo", **VIDEO)
        assert source["screenId"] == state["screenId"] and source["voteRound"] > state["voteRound"]
        assert source["releaseVotes"] == source["voteEndsAtMs"] == 0
        assert snapshot(a)["hasVoted"] is False
        deny(b, "vote_expired", "voteRelease", **vote)
        vote = ballot(source)
        change(a, owner, b, c, d, action="voteRelease", **vote)
        two = change(b, owner, a, c, d, action="voteRelease", **vote)
        assert two["exists"] and two["releaseVotes"] == 2 and two["votesNeeded"] == 3
        assert two["version"] == source["version"]
        cleared(change(c, owner, a, b, d, action="voteRelease", **vote), source)


def changed_channel(exe):
    with room(exe, "Owner", "Viewer", "Other") as (owner, viewer, other):
        state = change(owner, viewer, other, action="create", **PLACE)
        vote = ballot(state)
        change(viewer, owner, other, action="voteRelease", **vote)
        viewer.send("LEAVE", channel="4")
        assert viewer.read("OK")["channel"] == "4"
        for peer in (owner, other):
            clean = peer.read("SCREENMSG")
            assert clean["releaseVotes"] == 0 and clean["voteRound"] > vote["voteRound"]
            assert clean["exists"] and clean["version"] == state["version"]
            assert peer.read("EVENT")["type"] == "leave"
        viewer.send("JOIN", channel="5")
        assert viewer.read("OK")["channel"] == "5"
        deny(viewer, "not_in_channel", "voteRelease", **vote)
        deny(viewer, "not_in_channel", "snapshot")
        change(owner, other, action="setLive", roomId=12)
        viewer.send("PING", id=42)
        assert viewer.read("PONG") == {"id": 42}


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("Do not disable assertions")
    executable = Path(sys.argv[1]).resolve(strict=True)
    for case in (completion, small_group, large_group, changed_channel):
        case(executable)
        print(f"PASS {case.__name__}")
