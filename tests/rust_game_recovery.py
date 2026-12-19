"""Verify surviving player sessions after a bounded loopback TLS pressure wave.

Eight permanent probes are split between two busy and two quiet channels.
Only the synthetic load driver disconnects at the end of its scheduled work
or its first socket/protocol error. The game server remains up throughout.
"""
import asyncio
from collections import Counter
from hashlib import sha256
import json
import os
from pathlib import Path
from time import perf_counter as monotonic

from rust_game_endurance import (
    BASE, KEY, RATES, ROOT, Distribution, Player, Window, cli, join, server, stop, wait_until,
)


class Probe(Player):
    def __init__(self, realm, index, rooms):
        self.rooms = rooms
        self.start_index = realm.args.players
        self.room = rooms[index]
        self.loading = self.room in rooms[:4]
        self.track = True
        self.ping_trace = []
        super().__init__(realm, self.start_index + index, Window({}))
        self.room = rooms[index]

    def room_for(self, sender):
        index = sender - BASE
        if index >= self.start_index:
            return self.rooms[index - self.start_index]
        return super().room_for(sender)

    def first_x(self, sender):
        if sender - BASE < self.start_index:
            return (sender - BASE + 1) * 1000  # native_load coordinate()
        return super().first_x(sender)

    def consume(self, code, packet, body):
        if code == 1208:
            batch = self.realm.pb.ServerSceneSyncDataNotice.FromString(body)
            for row in batch.data:
                if row.player_id >= BASE:
                    if self.room_for(row.player_id) != self.room:
                        self.stats.errors["wrong_room_presence"] += 1
                    self.stats.delivered["presence_rows"] += 1
            return
        if code == 1008 and packet in self.pending:
            received = monotonic()
            _, due, sent, _, _ = self.pending[packet]
            if self.realm.pb.PlayerPingRsp.FromString(body).status == 1:
                self.ping_trace.append((due, sent, received))
        super().consume(code, packet, body)

    async def heartbeat(self):
        ping = self.realm.pb.PlayerPingReq()
        next_tick = monotonic()
        while True:
            await wait_until(next_tick)
            if not self.track:
                return
            self.stats.planned["ping"] += 1
            if self.alive:
                try:
                    self.send(next_tick, "ping", 1007, ping)
                    await self.writer.drain()
                except OSError as exc:
                    self.stats.errors["write_" + type(exc).__name__] += 1
                    self.alive = False
            next_tick += .1


class Trial:
    def __init__(self, realm):
        self.realm = realm
        self.args = realm.args
        groups = self.args.players // self.args.group
        rooms = (1, 1, groups, groups, groups + 1, groups + 1, groups + 2, groups + 2)
        self.probes = [Probe(realm, i, rooms) for i in range(len(rooms))]
        self.phases = {}
        self.report = realm.report
        self.report.update(pressure_actors=self.args.players, actors_per_busy_room=self.args.group,
                           probe_rooms=rooms, probe_ping_hz=10, phases={})
        for player in self.probes:
            realm.query(f"UPDATE of_native_players SET channel={player.room} WHERE uid={player.uid}")

    def begin(self, stage):
        now = monotonic()
        if self.phases:
            previous = self.phases[next(reversed(self.phases))]
            previous["seconds"] = round(now - previous["start"], 3)
        windows = {"busy": Window({}), "quiet": Window({})}
        for player in self.probes:
            player.stats = windows["busy" if player.loading else "quiet"]
            if stage == "after_recovery":
                player.track = player.alive
        self.phases[stage] = dict(start=now, windows=windows)
        print("phase", stage, flush=True)

    def save(self):
        for name, phase in self.phases.items():
            self.report["phases"][name] = dict(
                seconds=phase.get("seconds", round(monotonic() - phase["start"], 3)),
                **{key: stats.export() for key, stats in phase["windows"].items()})
        self.realm.save()

    def recovery_trace(self):
        # Only confirmed replies enter latency distributions. The phase report
        # separately accounts for unanswered and unsent probes.
        rows = []
        for second in range(5):
            row = dict(start_seconds=second)
            for group in ("busy", "quiet"):
                actual, scheduled = Distribution(), Distribution()
                for probe in self.probes:
                    if probe.loading != (group == "busy"):
                        continue
                    for due, sent, received in probe.ping_trace:
                        if second <= sent - self.withdrawal < second + 1:
                            actual.add(received - sent)
                            scheduled.add(received - due)
                row[group] = dict(actual=actual.export(), scheduled=scheduled.export())
            rows.append(row)
        self.report["ping_by_second_after_driver_exit"] = rows

    async def wave(self):
        a = self.args
        driver = a.driver.resolve(strict=True)
        assert driver.is_relative_to((ROOT / "target/tmp").resolve())
        self.report["driver_sha256"] = sha256(driver.read_bytes()).hexdigest()
        tickets = self.realm.tmp / "actors"
        tickets.write_text("\n".join(self.realm.tickets[:a.players]) + "\n", encoding="ascii")
        env = dict(os.environ, OFSF_BENCH_CA=str(self.realm.tmp / "certs/ca.pem"))
        command = [str(driver), f"127.0.0.1:{self.realm.port}", str(tickets), str(a.group),
                   str(a.rounds), str(a.players * 3 * a.hz), "96", "127.0.0.1", "0", "counted-actions"]
        self.begin("actor_login")
        job = await asyncio.create_subprocess_exec(*command, cwd=ROOT, env=env,
                                                   stdout=asyncio.subprocess.PIPE,
                                                   stderr=asyncio.subprocess.PIPE)
        try:
            first = await asyncio.wait_for(job.stderr.readline(), 75)
            assert first.strip() == b"native_load: ready", "load clients did not complete login"
            self.begin("pressure")
            stdout, stderr = await asyncio.wait_for(job.communicate(), 45)
        finally:
            if job.returncode is None:
                job.terminate()
                await job.wait()
        self.begin("withdrawal")
        self.withdrawal = monotonic()
        result = json.loads(stdout)
        failure = None
        if job.returncode:
            failure = "driver_error"
            if b"10054" in stderr or b"10053" in stderr:
                failure = "socket_reset"
            elif b"early eof" in stderr.lower() or b"unexpected end" in stderr.lower():
                failure = "socket_eof"
        self.report["wave"] = dict(driver_exit_code=job.returncode, first_error=failure,
                                   rounds=a.rounds, per_type_hz=a.hz,
                                   partial=result["partial"], accounting=result["accounting"])
        self.save()

    async def recover(self):
        self.report["withdrawal_samples"] = []
        until = self.withdrawal + 30
        while monotonic() < until:
            sample = await asyncio.to_thread(self.realm.sample)
            sample["since_exit_seconds"] = round(monotonic() - self.withdrawal, 3)
            self.report["withdrawal_samples"].append(sample)
            if sample["connections"] == sum(p.alive for p in self.probes) and not sample["queued_bytes"]:
                self.report.setdefault("drain_observed_by_seconds", sample["since_exit_seconds"])
                if monotonic() - self.withdrawal >= 5:
                    break
            await asyncio.sleep(.5)
        else:
            raise AssertionError("the realm did not return to probe-only connections")
        self.begin("after_recovery")
        active = [p for p in self.probes if p.alive]
        self.report["surviving_probes"] = len(active)
        self.report["remaining_by_room"] = dict(Counter(p.room for p in active))
        for p in active:
            p.stats.planned.update({k: int(hz * 5) for k, hz in RATES.items()})
        start = monotonic() + .05
        await asyncio.gather(*(p.drive(start, 0, 20) for p in active))
        await asyncio.sleep(10)
        self.report["after_recovery"] = await asyncio.to_thread(self.realm.sample)
        self.recovery_trace()
        self.report["verified_probe_settings"] = int(self.realm.query(
            f"""SELECT count(*) FROM of_native_archive WHERE key=convert_to('{KEY}','UTF8')
                AND value=convert_to((uid-{BASE})::text||'-0','UTF8')""")[0])

    def check(self):
        report = self.report
        wave, after = report["wave"], report["after_recovery"]
        counts = wave["accounting"]
        assert counts["planned"] == self.args.players * self.args.rounds * 3
        assert counts["planned"] == counts["attempted"] + counts["not_started"]
        assert counts["attempted"] == counts["write_completed"] + counts["write_incomplete"]
        assert counts["write_completed"] == counts["confirmed"] + counts["unresolved"] + counts["rejected"]
        assert counts["confirmed"] > 0 and not counts["rejected"]
        if wave["partial"]:
            assert wave["first_error"] in ("socket_reset", "socket_eof") and after["pressure_closes"] > 0
        else:
            assert not wave["driver_exit_code"] and counts["confirmed"] == counts["planned"]
            assert counts["verified_movement_deliveries"] == counts["target_movement_deliveries"]
        assert report["surviving_probes"] == report["verified_probe_settings"] == after["connections"]
        assert report["surviving_probes"] >= 4
        for phase, window in self.phases.items():
            for group, data in window["windows"].items():
                assert not data.errors["wrong_room"] and not data.errors["wrong_room_presence"]
                assert not data.errors["position_gap"]
                assert all(e.startswith(("read_IncompleteRead", "read_Connection", "write_Connection",
                                         "read_OSError", "write_OSError", "write_BrokenPipe"))
                           for e in data.errors), (phase, group, data.errors)
                if phase in ("actor_login", "pressure", "withdrawal") and group == "quiet":
                    assert not any(data.delivered[key] for key in ("movement", "action", "pose"))
                if phase in ("before", "after_recovery") or group == "quiet":
                    assert not data.errors, (phase, group, data.errors)
                    assert all(row["missing_or_failed"] == row["not_sent"] == 0
                               for row in data.export()["requests"].values())
        assert self.phases["pressure"]["windows"]["busy"].delivered["movement"] > 0
        for cohort, data in self.phases["after_recovery"]["windows"].items():
            rooms = Counter(p.room for p in self.probes if p.alive and p.loading == (cohort == "busy"))
            assert rooms
            pairs = sum(size * size for size in rooms.values())
            for event in ("action", "pose", "movement"):
                assert data.delivered[event] == pairs * int(RATES[event] * 5), (cohort, event, data.delivered)
        report["complete"] = True

    async def run(self):
        readers = await join(self.probes)
        self.begin("before")
        tickers = [asyncio.create_task(p.heartbeat()) for p in self.probes]
        try:
            await asyncio.sleep(5)
            self.report["before_wave"] = await asyncio.to_thread(self.realm.sample)
            await self.wave()
            await self.recover()
        finally:
            for ticker in tickers:
                ticker.cancel()
            await asyncio.gather(*tickers, return_exceptions=True)
            await asyncio.sleep(.5)
            self.save()
            await stop(self.probes, readers)
        self.check()
        self.save()


if __name__ == "__main__":
    parser = cli()
    parser.add_argument("--driver", type=Path, required=True)
    parser.add_argument("--hz", type=int, default=25)
    parser.add_argument("--rounds", type=int, default=125)
    parser.set_defaults(workers=4, players=800, group=80)
    args = parser.parse_args()
    assert 2 * args.group <= args.players <= 800 and 1 <= args.group <= 80 and args.players % args.group == 0
    assert 1 <= args.hz <= 30 and 1 <= args.rounds <= 180
    with server(args, args.players + 8) as realm:
        asyncio.run(Trial(realm).run())
