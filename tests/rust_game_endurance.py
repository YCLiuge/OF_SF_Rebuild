"""Continuous native game clients against a temporary loopback TLS realm.

The service, PostgreSQL cluster and player sessions last for the entire test.
Use an isolated binary under target/tmp, never an installed server.
"""
from argparse import ArgumentParser
import asyncio
from collections import Counter, defaultdict
from contextlib import ExitStack, contextmanager
from hashlib import sha256
import json
import math
import multiprocessing
import os
from pathlib import Path
import secrets
import ssl
import subprocess
import sys
from tempfile import TemporaryDirectory, TemporaryFile
from time import get_clock_info, perf_counter as monotonic, sleep
from types import SimpleNamespace

import psutil
from rust_manager_mod_browser import isolated_postgres, request
from rust_native_load import fixture
from rust_scene_federation import ROOT, database, test_ports, of_rebuild


BASE = 1000001
RATES = dict(movement=4, action=1, pose=1, ping=1, set=.2, get=.2)
KEY = "endurance-setting"


async def wait_until(due):
    # A Windows asyncio timer may become ready before the QPC timestamp.
    while (left := due - monotonic()) > 0:
        await asyncio.sleep(left)


class Distribution:
    """Bound memory to a histogram. Quantiles round up to the next 0.1 ms."""
    def __init__(self):
        self.bins, self.maximum = Counter(), 0

    def add(self, seconds):
        self.bins[math.ceil(max(seconds, 0) * 10000)] += 1
        self.maximum = max(self.maximum, seconds)

    def merge(self, other):
        self.bins.update(other.bins)
        self.maximum = max(self.maximum, other.maximum)

    def export(self):
        count = sum(self.bins.values())
        result = dict(n=count, max_ms=round(self.maximum * 1000, 3) if count else None)
        total = 0
        for key, n in sorted(self.bins.items()):
            total += n
            for quantile in (50, 95, 99):
                if total * 100 >= count * quantile:
                    result.setdefault(f"p{quantile}_ms", key / 10)
        return result


class Window:
    def __init__(self, planned):
        self.planned = Counter(planned)
        self.issued, self.errors, self.delivered = Counter(), Counter(), Counter()
        self.actual, self.scheduled = defaultdict(Distribution), defaultdict(Distribution)
        self.lag = Distribution()

    def merge(self, other):
        for field in ("planned", "issued", "errors", "delivered"):
            getattr(self, field).update(getattr(other, field))
        for key in other.planned:
            self.actual[key].merge(other.actual[key])
            self.scheduled[key].merge(other.scheduled[key])
        self.lag.merge(other.lag)

    def export(self):
        stats = {}
        for key, planned in self.planned.items():
            actual = self.actual[key].export()
            sent = self.issued[key]
            stats[key] = dict(planned=planned, sent=sent, not_sent=planned-sent,
                              missing_or_failed=sent-actual["n"], actual=actual,
                              scheduled=self.scheduled[key].export())
        return dict(requests=stats, dispatch_lag=self.lag.export(),
                    delivered=dict(self.delivered), errors=dict(self.errors))


class Realm:
    def sample(self):
        code, response = request(self.admin, "GET", "/admin/v1/operations/realm.telemetry", self.token)
        assert code == 200
        result = response["result"]
        net = result["network"]
        mem = self.proc.memory_info()
        cpu = self.proc.cpu_times()
        driver = psutil.Process().cpu_times()
        return dict(at_seconds=round(monotonic() - self.began, 3), rss=mem.rss,
                    private_bytes=getattr(mem, "private", None),
                    game_cpu_seconds=round(cpu.user + cpu.system, 3),
                    driver_cpu_seconds=round(driver.user + driver.system, 3),
                    database_bytes=int(self.query("SELECT pg_database_size(current_database())")[0]),
                    requests=result["runtime"]["requests"], pressure_closes=net["pressure_closes"],
                    admission_rejections=net["admission_rejections"], connections=net["game_connections"],
                    queued_bytes=net["shared_queued_output_bytes"],
                    slow_stages={k: v["over_100ms"] for k,v in net["slow_stages"].items()})

    def save(self):
        self.args.output.write_text(json.dumps(self.report, indent=2) + "\n", encoding="utf-8")


@contextmanager
def server(args, count):
    local = (ROOT / "target/tmp").resolve()
    binary = args.binary.resolve(strict=True)
    if not __debug__ or not binary.is_relative_to(local) or binary.name != "of-game-server.exe":
        raise ValueError("Use enabled assertions and an isolated target/tmp copy of of-game-server.exe")
    if not 1 <= args.workers <= 8:
        raise ValueError("Use between 1 and 8 game workers")
    of_rebuild.load_legacy(args.legacy)
    sys.path.insert(0, str(args.legacy / "tests"))
    from test_native_player_gateway import certificates
    from test_game_realm import pb, encode
    with ExitStack() as stack:
        stack.enter_context(isolated_postgres(args.pg_bin.resolve()))
        dsn, query = stack.enter_context(database())
        tmp = Path(stack.enter_context(TemporaryDirectory(prefix="endurance-", dir=local)))
        certs = certificates(tmp)
        assert certs
        realm = Realm()
        realm.pb, realm.encode = pb, encode
        realm.tmp, realm.query, realm.args = tmp, query, args
        game, http, realm.port, realm.admin = test_ports(4)
        realm.token = secrets.token_urlsafe(32)
        realm.context = ssl.create_default_context(cafile=str(certs / "ca.pem"))
        env = dict(os.environ, OFSF_DATABASE_URL=dsn, OF_ADMIN_PORT=str(realm.admin),
                   OF_ADMIN_TOKEN=realm.token, OFSF_ADMIN_INITIAL_PASSWORD=secrets.token_urlsafe(24))
        command = [str(binary), "--game", f"127.0.0.1:{game}", "--http", f"127.0.0.1:{http}",
                   "--resources", str(args.legacy / "resources"), "--workers", str(args.workers),
                   "--pg-connections", "32", "--connections", str(count + 16),
                   "--tls-listen", f"127.0.0.1:{realm.port}", "--cert", str(certs / "server.pem"),
                   "--key", str(certs / "server.key")]
        log = stack.enter_context(TemporaryFile())
        process = subprocess.Popen(command, cwd=ROOT, env=env, stdout=log, stderr=subprocess.STDOUT)
        def finish():
            if process.poll() is None:
                process.terminate()
            process.wait(15)
        stack.callback(finish)
        realm.proc = psutil.Process(process.pid)
        deadline = monotonic() + 60
        while True:
            try:
                if request(http, "GET", "/healthz")[0] == 200:
                    break
            except OSError:
                pass
            assert process.poll() is None and monotonic() < deadline, "temporary realm did not start"
            sleep(.1)
        tickets = tmp / "tickets"
        fixture(query, tickets, count, args.group)
        realm.tickets = tickets.read_text("ascii").splitlines()
        realm.began = monotonic()
        clock = get_clock_info("perf_counter")
        realm.report = dict(binary_sha256=sha256(binary.read_bytes()).hexdigest(),
                            clock=clock.implementation, resolution_seconds=clock.resolution,
                            workers=args.workers, players=count, room_size=args.group,
                            transport="TLS loopback", pg_connections=32, fsync=query("SHOW fsync")[0],
                            before_login=realm.sample(), windows=[], complete=False)
        realm.save()
        yield realm


class Player:
    def __init__(self, realm, index, current):
        self.realm, self.index, self.stats = realm, index, current
        self.uid, self.room = BASE + index, index // realm.args.group + 1
        self.seq, self.next_packet = 1, 100
        self.pending, self.last = {}, {}
        self.seen = Counter()
        self.alive = False

    def frame(self, code, packet, message):
        return self.realm.encode(code, message.SerializeToString(), packet)

    def room_for(self, sender):
        return (sender - BASE) // self.realm.args.group + 1

    def first_x(self, sender):
        return (sender - BASE + 1) * 10000

    async def receive(self):
        n = int.from_bytes(await self.reader.readexactly(2), "big")
        assert 1 <= n <= 128
        h = self.realm.pb.PacketHead.FromString(await self.reader.readexactly(n))
        assert h.flag == 0 and h.body_len <= 2097152
        if h.msg_id in (1002, 1004, 1006, 1008):
            assert h.seq_id == 0
        else:
            assert h.seq_id == self.seq, "out of sequence"
            self.seq += 1
        return h.msg_id, h.packet_id, await self.reader.readexactly(h.body_len)

    async def login(self):
        p = self.realm.pb
        self.reader, self.writer = await asyncio.open_connection(
            "127.0.0.1", self.realm.port, ssl=self.realm.context, server_hostname="localhost")
        self.writer.write(b"OF-SF/1 GAME\n")
        async def expect(code, packet, message):
            for _ in range(500):
                kind, ident, data = await self.receive()
                if kind == code and ident == packet:
                    reply = message.FromString(data)
                    assert reply.status == 1
                    return reply
            raise AssertionError("missing login response")
        self.writer.write(self.frame(1001, 1, p.VerifyLoginTokenReq(login_token=self.realm.tickets[self.index])))
        assert (await expect(1002, 1, p.VerifyLoginTokenRsp)).user_id == self.uid
        label = "Android" if self.index % 4 == 0 else "Windows"
        self.writer.write(self.frame(1003, 2, p.PlayerLoginReq(os_name=label, is_reconnect=True)))
        login = await expect(1004, 2, p.PlayerLoginRsp)
        assert (login.scene_id, login.channel_id) == (9999, self.room)
        self.writer.write(self.frame(1005, 3, p.PlayerMainDataReq()))
        assert (await expect(1006, 3, p.PlayerMainDataRsp)).player_id == self.uid
        snapshot = (await expect(1016, 0, p.SceneDataNotice)).data
        assert snapshot.channel_id == self.room and snapshot.scene_id == 9999
        self.writer.write(self.frame(1007, 4, p.PlayerPingReq()))
        await expect(1008, 4, p.PlayerPingRsp)
        self.alive = True

    def send(self, due, kind, code, message, key=None, expected=None):
        packet = self.next_packet
        self.next_packet += 1
        data = self.frame(code, packet, message)
        now = monotonic()
        self.writer.write(data)
        self.pending[key if key is not None else packet] = (self.stats, due, now, kind, expected)
        self.stats.lag.add(now - due)
        self.stats.issued[kind] += 1

    def consume(self, code, packet, body):
        received = monotonic()
        pb = self.realm.pb
        if code in (1206, 1970, 1922):
            if code == 1206:
                message = pb.PlayerSceneSyncDataNotice.FromString(body)
                event, = message.data
                sender, name = event.player_id, "movement"
            elif code == 1970:
                message = pb.SendActionNotice.FromString(body)
                assert message.action_id == 3385
                sender, name = message.from_player_id, "action"
            else:
                message = pb.SceneInterActionPlayStatusNotice.FromString(body)
                assert message.push_type == 1 and message.action_status.id == 39
                sender, name = message.player_id, "pose"
            if self.room_for(sender) != self.room:
                self.stats.errors["wrong_room"] += 1
                return
            assert message.status == 1 and packet == 0
            self.stats.delivered[name] += 1
            self.seen[name, sender] += 1
            if code != 1206:
                return
            x = event.data[0].char_recorder_data_lst[0].pos.x
            if x != self.last.get(sender, self.first_x(sender)) + 1:
                self.stats.errors["position_gap"] += 1
            self.last[sender] = x
            if sender != self.uid:
                return
            packet = -x
        elif code not in (1008, 1968, 1920, 1212, 1214):
            return
        info = self.pending.pop(packet, None)
        if not info:
            self.stats.errors["unexpected_response"] += 1
            return
        stats, due, sent, name, expected = info
        if code != 1206:
            reply = self.replies[code][1].FromString(body)
            if self.replies[code][0] != name or reply.status != 1:
                stats.errors["rejected_" + name] += 1
                return
            if name in ("set", "get") and (reply.key != KEY or reply.value != expected):
                stats.errors["wrong_setting"] += 1
                return
        stats.actual[name].add(received - sent)
        stats.scheduled[name].add(received - due)

    async def listen(self):
        p = self.realm.pb
        self.replies = {1008: ("ping", p.PlayerPingRsp), 1968: ("action", p.SendActionRsp),
                        1920: ("pose", p.SceneInterActionPlayStatusRsp),
                        1212: ("set", p.SetArchiveInfoRsp), 1214: ("get", p.GetArchiveInfoRsp)}
        try:
            while True:
                self.consume(*await self.receive())
        except Exception as exc:
            self.alive = False
            self.stats.errors["read_" + type(exc).__name__] += 1

    async def drive(self, start, tick0, ticks):
        pb = self.realm.pb
        offset = (self.index * 37 % self.realm.args.players) / self.realm.args.players / 4
        try:
            for i in range(ticks):
                due = start + offset + i / 4
                await wait_until(due)
                if not self.alive:
                    return
                tick = tick0 + i
                x = (self.index + 1) * 10000 + tick + 1
                actor = pb.CharacterRecorderData(char_id=101001, pos=pb.Vector3(x=x))
                move = pb.PlayerSceneRecordReq(data=pb.PlayerRecorderData(char_recorder_data_lst=[actor]))
                self.send(due, "movement", 1203, move, key=-x)
                if tick % 4 == 0:
                    self.send(due, "ping", 1007, pb.PlayerPingReq())
                if tick % 4 == 1:
                    self.send(due, "action", 1967, pb.SendActionReq(action_id=3385))
                if tick % 4 == 2:
                    pose = pb.SceneInterActionPlayStatusReq(push_type=1, action_status=pb.ScenePlayerActionStatus(id=39))
                    self.send(due, "pose", 1919, pose)
                value = f"{self.index}-{tick // 20}"
                if tick % 20 == 2:
                    self.send(due, "set", 1211, pb.SetArchiveInfoReq(key=KEY, value=value), expected=value)
                if tick % 20 == 3:
                    self.send(due, "get", 1213, pb.GetArchiveInfoReq(key=KEY), expected=value)
                await self.writer.drain()
        except Exception as exc:
            self.stats.errors["write_" + type(exc).__name__] += 1


async def join(players):
    gate = asyncio.Semaphore(16)
    async def one(player):
        async with gate:
            await asyncio.wait_for(player.login(), 40)
    await asyncio.gather(*(one(player) for player in players))
    return [asyncio.create_task(player.listen()) for player in players]


async def stop(players, readers):
    for task in readers:
        task.cancel()
    await asyncio.gather(*readers, return_exceptions=True)
    for player in players:
        player.writer.close()


async def drive_rooms(realm, indices, pipe):
    """Each worker owns whole rooms and shares a common QPC start instant."""
    args = realm.args
    players = [Player(realm, i, Window({})) for i in indices]
    readers = await join(players)
    try:
        pipe.send("ready")
        start = pipe.recv()
        for second in range(0, args.seconds, args.window):
            current = Window({k: round(len(players) * args.window * hz) for k, hz in RATES.items()})
            for p in players:
                p.stats = current
                p.seen.clear()
            await asyncio.gather(*(p.drive(start + second, 4 * second, args.window * 4) for p in players))
            targets = {k: args.group * current.planned[k] for k in ("movement", "action", "pose")}
            deadline = monotonic() + 5
            while monotonic() < deadline and not current.errors:
                if not any(p.pending for p in players) and all(current.delivered[k] >= n for k, n in targets.items()):
                    break
                await asyncio.sleep(.01)
            if any(p.pending for p in players):
                current.errors["unanswered"] = sum(len(p.pending) for p in players)
            for key, count in targets.items():
                if current.delivered[key] != count:
                    current.errors[key + "_delivery_difference"] = abs(current.delivered[key] - count)
            for player in players:
                first = BASE + (player.room - 1) * args.group
                for source in range(first, first + args.group):
                    for kind in targets:
                        if player.seen[kind, source] != args.window * RATES[kind]:
                            current.errors[kind + "_pair_mismatch"] += 1
            pipe.send((current, sum(p.alive for p in players)))
            if current.errors:
                break
        # Keep all sessions open until the controller has sampled the last window.
        pipe.recv()
    finally:
        await stop(players, readers)


def worker(args, pipe, indices, port, tmp, tickets):
    with pipe:
        if os.name == "nt":
            psutil.Process().nice(psutil.BELOW_NORMAL_PRIORITY_CLASS)
        of_rebuild.load_legacy(args.legacy)
        sys.path.insert(0, str(args.legacy / "tests"))
        from test_game_realm import pb, encode
        realm = SimpleNamespace(args=args, pb=pb, encode=encode, port=port, tickets=tickets,
                                context=ssl.create_default_context(cafile=str(tmp / "certs/ca.pem")))
        asyncio.run(drive_rooms(realm, indices, pipe))


def run(realm):
    args, report = realm.args, realm.report
    total = Window({})
    report.update(duration_seconds=args.seconds, window_seconds=args.window, rates_per_player=RATES,
                  client_priority="below_normal" if os.name == "nt" else "inherited",
                  client_processes=args.drivers, planned_requests=round(args.players * args.seconds * sum(RATES.values())))
    ctx = multiprocessing.get_context("spawn")
    size = args.players // args.drivers
    processes = []
    pipes = []
    def sample():
        snapshot = realm.sample()
        times = [psutil.Process(p.pid).cpu_times() for p in processes]
        snapshot["client_cpu_seconds"] = [round(t.user + t.system, 3) for t in times]
        return snapshot
    try:
        for i in range(0, args.players, size):
            front, back = ctx.Pipe()
            child = ctx.Process(target=worker, args=(args, back, range(i, i + size), realm.port,
                                                      realm.tmp, realm.tickets))
            child.start()
            back.close()
            processes.append(child)
            pipes.append(front)
        for pipe in pipes:
            assert pipe.poll(65) and pipe.recv() == "ready"
        report["after_login"] = sample()
        start = monotonic() + .1
        for pipe in pipes:
            pipe.send(start)
        for end in range(args.window, args.seconds + 1, args.window):
            current = Window({})
            alive = 0
            for pipe in pipes:
                assert pipe.poll(args.window + 20), "load driver stalled"
                part, active = pipe.recv()
                current.merge(part)
                alive += active
            total.merge(current)
            sampled = sample()
            result = current.export()
            report["windows"].append(dict(end=end, sample=sampled, **result))
            print("window", end, "private", sampled["private_bytes"], "ping p99",
                  result["requests"]["ping"]["actual"].get("p99_ms"), "errors", result["errors"], flush=True)
            realm.save()
            if current.errors or sampled["pressure_closes"]:
                break
        report["elapsed_seconds"] = round(monotonic() - start, 3)
        report["totals"] = total.export()
        report["alive_before_close"] = alive
        realm.save()
        if not total.errors and end == args.seconds:
            for pipe in pipes:
                pipe.send("finish")
            for child in processes:
                child.join(timeout=10)
                assert child.exitcode == 0
    finally:
        for child in processes:
            if child.is_alive():
                child.terminate()
            child.join(timeout=10)
        for pipe in pipes:
            pipe.close()
    sleep(3)
    report["after_close"] = realm.sample()
    settings = realm.query(f"""SELECT count(*) FROM of_native_archive WHERE key=convert_to('{KEY}','UTF8')
        AND value=convert_to((uid-{BASE})::text||'-'||'{args.seconds//5-1}','UTF8')""")
    report["verified_final_settings"] = int(settings[0])
    actual = realm.query("SELECT encode(position,'hex') FROM of_native_players ORDER BY uid")
    expected = [realm.pb.Vector3(x=(i+1)*10000+4*args.seconds).SerializeToString().hex()
                for i in range(args.players)]
    report["verified_final_positions"] = sum(v == w for v, w in zip(actual, expected))
    realm.save()
    assert not total.errors and report["alive_before_close"] == args.players
    assert report["windows"][-1]["end"] == args.seconds
    for key, row in report["totals"]["requests"].items():
        assert row["not_sent"] == row["missing_or_failed"] == 0, key
    for kind in ("movement", "action", "pose"):
        assert total.delivered[kind] == total.planned[kind] * args.group, kind
    assert report["verified_final_settings"] == args.players
    assert actual == expected
    assert not report["after_close"]["pressure_closes"]
    assert not report["after_close"]["connections"] and not report["after_close"]["queued_bytes"]
    report["complete"] = True
    realm.save()


def cli():
    parser = ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--pg-bin", type=Path, default=ROOT / ".local/pg/bin")
    parser.add_argument("--legacy", type=Path, default=ROOT.parent / "OverField-Server")
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--workers", type=int, default=8)
    parser.add_argument("--players", type=int, default=200)
    parser.add_argument("--group", type=int, default=40)
    parser.add_argument("--window", type=int, default=60)
    parser.add_argument("--seconds", type=int, default=1200)
    return parser


if __name__ == "__main__":
    parser = cli()
    parser.add_argument("--drivers", type=int, default=1)
    options = parser.parse_args()
    assert 1 <= options.group <= options.players <= 400 and options.players % options.group == 0
    assert 1 <= options.drivers <= 5 and options.players % (options.group * options.drivers) == 0
    assert 5 <= options.window <= options.seconds <= 1800
    assert options.window % 5 == options.seconds % options.window == 0
    with server(options, options.players) as service:
        run(service)
