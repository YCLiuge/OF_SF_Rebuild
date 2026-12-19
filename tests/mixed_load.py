"""Exercise the real shared-input supervisor and PG preferences with native game clients."""
import argparse
import asyncio
from contextlib import closing
import json
import http.client
import os
import secrets
import socket
from pathlib import Path
import sqlite3
import subprocess
import sys
from tempfile import TemporaryDirectory
from time import monotonic

ROOT = Path(__file__).resolve().parents[1]
sys.path[:0] = [str(ROOT), str(ROOT / "tests")]
import of_rebuild
from host_memory import memory_available_mib
from archive_roundtrip import serving, test_ports


def run(args):
    legacy = of_rebuild.load_legacy(args.legacy)
    sys.path[:0] = [str(args.legacy.parent / "tools"), str(args.legacy / "tests")]
    from benchmark_crowded_movement import native_reader
    from benchmark_profile_load import play_profiles, verify_profiles, verify_social
    from test_game_realm import login, join, next_msg
    from local_game_wire import encode
    from local_game_service import MsgId, pb
    from local_identity import LocalIdentity
    from proto.net_pb2 import Vector3
    if not os.environ.get("OFSF_DATABASE_URL"):
        raise ValueError("Set OFSF_DATABASE_URL to a test database")
    with TemporaryDirectory(prefix="ofsf-native-load-") as temp:
        state = Path(temp) / "realm"
        state.mkdir()
        game_port, http_port, admin_port = test_ports(3)
        token = secrets.token_urlsafe(32)
        env = dict(os.environ, OF_GAME_PORT=str(game_port), OF_HTTP_PORT=str(http_port),
                   OF_BIND="127.0.0.1", OF_GAME_HOST="127.0.0.1",
                   OF_ADMIN_PORT=str(admin_port), OF_ADMIN_TOKEN=token)
        cmd = [sys.executable, "-B", str(ROOT / "of_rebuild.py"), "--legacy", str(args.legacy),
               "--state", str(state), "--build-dir", str(args.build_dir), "--input", "shared",
               "--connections", str(args.players)]
        owner = LocalIdentity(state / "identity.sqlite3")

        def admin_read(name):
            with closing(http.client.HTTPConnection("127.0.0.1", admin_port, timeout=5)) as conn:
                conn.request("GET", "/admin/v1/operations/" + name,
                             headers={"Authorization": "Bearer " + token})
                reply = conn.getresponse()
                if reply.status != 200:
                    raise RuntimeError(f"Manager capacity query failed ({reply.status})")
                return json.loads(reply.read())["result"]

        def online():
            return admin_read("capacity.get")["used"]

        def enroll(i, ticket):
            sock, _, pid = login(game_port, ticket)
            try:
                sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
                _, scene = join(sock)
                channel = 1 + i // args.group
                if (scene.data.scene_id, scene.data.channel_id) != (9999, channel):
                    msg = pb.ChangeSceneChannelReq(scene_id=9999, channel_label=channel)
                    sock.sendall(encode(MsgId.ChangeSceneChannelReq, msg.SerializeToString(), 9001))
                    assert next_msg(sock, MsgId.ChangeSceneChannelRsp, pb.ChangeSceneChannelRsp).status == pb.StatusCode_OK
                    scene = next_msg(sock, MsgId.SceneDataNotice, pb.SceneDataNotice)
                    assert (scene.data.scene_id, scene.data.channel_id) == (9999, channel)
                sock.setblocking(False)
                return sock, pid
            except BaseException:
                sock.close()
                raise

        async def workload():
            peers, uids, drains = [], [], []
            read, fence = native_reader()
            start = last_ping = monotonic()
            low_memory = None

            async def initial_fence(reader, writer):
                await fence(reader, writer)
                if not args.settled_ticks:
                    return
                # On each socket the next command can run only after its tick.
                # A native read fence separates post-storm latency from steady state.
                probe = pb.GetArchiveInfoReq(key="settings-performance-probe")
                writer.write(encode(MsgId.GetArchiveInfoReq, probe.SerializeToString(), 9120))
                while True:
                    head, raw = await read(reader)
                    if head.msg_id == MsgId.GetArchiveInfoRsp and head.packet_id == 9120:
                        assert pb.GetArchiveInfoRsp.FromString(raw).status == pb.StatusCode_OK
                        return
            async def drain(reader):
                while True:
                    head, _ = await read(reader)
                    if head.msg_id == MsgId.PlayerPingRsp and head.packet_id == 9102:
                        return
            try:
                for offset in range(0, args.players, args.batch):
                    if offset % args.group == 0 and args.reserve_mib:
                        available = memory_available_mib()
                        if available is not None and available < args.reserve_mib:
                            if len(peers) < 2 * args.group:
                                raise RuntimeError(f"Available memory reached {available} MiB before two rooms could be admitted")
                            low_memory = available
                            print(f"Stopping admission at {len(peers)} players ({available} MiB available)",
                                  file=sys.stderr, flush=True)
                            break
                    tasks = []
                    for i in range(offset, min(offset + args.batch, args.players)):
                        ticket = owner.issue_ticket(*owner.create_profile(f"Load{i}"))
                        tasks.append(asyncio.to_thread(enroll, i, ticket))
                    results = await asyncio.gather(*tasks, return_exceptions=True)
                    for result in results:
                        if not isinstance(result, BaseException):
                            sock, pid = result
                            peer = await asyncio.open_connection(sock=sock)
                            peers.append(peer)
                            uids.append(pid)
                            drains.append(asyncio.create_task(drain(peer[0])))
                    for result in results:
                        if isinstance(result, BaseException):
                            raise result
                    if monotonic() - last_ping >= 20:
                        print(f"Admitted {len(uids)}/{args.players}", file=sys.stderr, flush=True)
                        for _, writer in peers:
                            writer.write(encode(MsgId.PlayerPingReq, b"", 9101))
                        last_ping = monotonic()
                admitted = monotonic() - start
                for _, writer in peers:
                    writer.write(encode(MsgId.PlayerPingReq, b"", 9102))
                await asyncio.gather(*drains)
                assert len(set(uids)) == len(peers) == online()
                assert low_memory is not None or len(peers) == args.players
                runtime_before = admin_read("realm.telemetry")["runtime"]
                before = runtime_before["archive_stats"]
                result, expected = await play_profiles(peers, uids, args.rounds, args.group,
                                                       read, initial_fence, rate=args.rate)
                result["settled_ticks_before_timed_work"] = args.settled_ticks
                result.update(await verify_social(peers, uids, args.group, read))
                assert online() == len(peers)
                # Telemetry snapshots can be cached for up to three seconds.
                await asyncio.sleep(3.1)
                runtime_after = admin_read("realm.telemetry")["runtime"]
                after = runtime_after["archive_stats"]
                first, last = runtime_before["input_stats"], runtime_after["input_stats"]
                result.update(io_shards=last["io_shards"],
                              native_handler_count=runtime_after.get("native_handler_count"),
                              inline_max_peers=last["inline_max_peers"],
                              direct_recipients=last["direct_recipients"] - first["direct_recipients"],
                              recipient_budget_yields=last["recipient_budget_yields"] - first["recipient_budget_yields"],
                              movements={k: v - first["movements"][k] for k, v in last["movements"].items()},
                              queue_sample_upper_ms=last["queue_upper_ms"],
                              queue_counts={k: [y - x for x, y in zip(first["queue_counts"][k], v)]
                                            for k, v in last["queue_counts"].items()})
                result.update(verified_online=len(peers), admission_s=round(admitted, 3),
                              requested_players=args.players, admission_stopped_at_mib=low_memory,
                              pg_writes=after["writes"] - before["writes"],
                              pg_errors=after["errors"] - before["errors"],
                              pg_latency_bucket_upper_ms=after["database_latency_bucket_upper_ms"],
                              pg_latency_counts=[y - x for x, y in zip(before["database_latency_bucket_counts"],
                                                                       after["database_latency_bucket_counts"])])
                assert result["pg_errors"] == 0 and result["pg_writes"] == len(peers) * args.rounds
            finally:
                for task in drains:
                    task.cancel()
                await asyncio.gather(*drains, return_exceptions=True)
                for _, writer in peers:
                    writer.close()
                await asyncio.gather(*(w.wait_closed() for _, w in peers), return_exceptions=True)
            deadline = monotonic() + max(30, args.players / 5)
            if peers:
                while online():
                    if monotonic() > deadline:
                        raise RuntimeError("Players did not drain")
                    await asyncio.sleep(0.025)
            return result, expected

        with serving(cmd, env, legacy.control_files(state)):
            result, (positions, profiles) = asyncio.run(asyncio.wait_for(workload(), args.timeout))
        subprocess.run(cmd + ["export-archive"], env=env, check=True, stdout=subprocess.DEVNULL)
        with closing(sqlite3.connect(state / "game.sqlite")) as db:
            result["checked_profiles"] = verify_profiles(db, profiles)
            saved = {uid: Vector3.FromString(raw).x for uid, raw in db.execute(
                "SELECT player_id,pos FROM private_poses WHERE scene=9999")}
        if positions != saved:
            raise ValueError("Position checkpoints differ from acknowledged native movement")
        result["checked_positions"] = len(saved)
        return result


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--legacy", type=Path, default=ROOT.parent / "OverField-Server")
    cli.add_argument("--build-dir", type=Path, default=ROOT / "target" / "release")
    cli.add_argument("--players", type=int, default=120)
    cli.add_argument("--group", type=int, default=20)
    cli.add_argument("--rounds", type=int, default=6)
    cli.add_argument("--rate", type=int, default=1000)
    cli.add_argument("--timeout", type=int, default=900)
    cli.add_argument("--batch", type=int, default=4)
    cli.add_argument("--settled-ticks", action="store_true",
                     help="wait for each player's full heartbeat tick before the timed mixture; default tests a heartbeat storm")
    cli.add_argument("--reserve-mib", type=int, default=0,
                     help="stop admitting at a room boundary under this memory headroom, test admitted players and exit 2")
    args = cli.parse_args()
    if not 2 <= args.group <= args.players // 2 or args.players > 65535 or args.players % args.group or min(args.rate, args.rounds, args.batch) < 1:
        cli.error("Use at least two equal-sized groups, a positive rate and at least one round")
    if args.reserve_mib < 0 or (args.reserve_mib and args.group % args.batch):
        cli.error("The reserve must be non-negative and the batch must divide the group when a reserve is used")
    args.legacy, args.build_dir = args.legacy.resolve(), args.build_dir.resolve()
    result = run(args)
    print(json.dumps(result, indent=2))
    sys.exit(0 if result["verified_online"] == args.players else 2)
