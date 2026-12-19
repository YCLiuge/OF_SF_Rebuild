"""Instrument the disposable rust_action_loops fixture. No live endpoints."""
from concurrent.futures import ThreadPoolExecutor
from hashlib import sha256
from itertools import chain
from threading import Barrier, Event, Thread
from time import perf_counter, sleep
import gc
import json

from rust_manager_mod_browser import request
from rust_paired_actions import percentiles


def check_study(players, query):
    # Statement trigger also counts no-op UPDATEs. No timing threshold or
    # PostgreSQL extension is needed to detect a return to per-login writes.
    query("CREATE TABLE test_study_updates (observed bool)")
    query("""CREATE FUNCTION count_study_updates() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN INSERT INTO test_study_updates VALUES(true); RETURN NULL; END $$""")
    query("""CREATE TRIGGER test_updates AFTER UPDATE ON of_native_life_study
             FOR EACH STATEMENT EXECUTE FUNCTION count_study_updates()""")
    for index, player in enumerate(players):
        events = [v for _ in range(4) for k, v in player.drain() if k == "LifeSkillLevelUpNotice"]
        if index == 0:
            notice, = events
            skill, = notice.life_skills
            entry, = skill.life_skill_info
            assert (skill.life_type, entry.skill_id, entry.lv, entry.start_study_time) == (3, 34300, 1, 0)
        else:
            assert not events
    updates = query("SELECT count(*) FROM test_study_updates")
    assert updates == ["1"], updates
    assert query("SELECT level || '/' || due FROM of_native_life_study ORDER BY uid") == ["1/0", "0/4102444800"]
    print(f"PASS {len(players)} roles, 4 pings each, one due UPDATE and one 1376 notice")


def diagnose(players, query, admin, token, args):
    actor, *listeners, outside = players
    pb = actor.wire.pb
    report = dict(binary_sha256=sha256(args.binary.read_bytes()).hexdigest(),
                  observers=len(listeners), hz=50, rounds=100, phases=[])

    def snapshot():
        status, data = request(admin, "GET", "/admin/v1/operations/realm.telemetry", token)
        assert status == 200
        return data["result"]["network"]

    def phase(name, active, stagger):
        before = snapshot()
        ready = Barrier(len(players) + 1)
        stopped = Event()
        pauses, dispatch_lag, sql, scheduler, drain_ms = [], [], [], [], []
        collected = [0]

        def gc_event(stage, _):
            if stage == "start":
                collected[0] = perf_counter()
            else:
                pauses.append((perf_counter() - collected[0]) * 1000)

        def timer():
            last = perf_counter()
            while not stopped.wait(.003):
                now = perf_counter()
                scheduler.append((now - last) * 1000)
                last = now

        def postgres():
            while not stopped.wait(.020):
                started = perf_counter()
                values = query("SELECT count(*) FILTER (WHERE state='active') || '|' || "
                               "count(*) FILTER (WHERE wait_event_type='Lock') || '|' || count(*) "
                               "FROM pg_stat_activity WHERE datname=current_database() AND pid<>pg_backend_pid()")
                sql.append(((perf_counter() - started) * 1000, *map(int, values[0].split('|'))))

        def worker(index):
            player = players[index]
            ready.wait(10)
            start = perf_counter() + (index / len(players) / 50 if stagger else 0)
            times = []
            for i in range(100):
                due = start + i / 50
                sleep(max(0, due - perf_counter()))
                began = perf_counter()
                dispatch_lag.append((began - due) * 1000)
                if player is actor and active:
                    player.call("SendAction", action_id=3385)
                    player.call("SceneInterActionPlayStatus", push_type=1,
                                action_status=pb.ScenePlayerActionStatus(id=39))
                else:
                    player.call("PlayerPing")
                times.append((perf_counter() - began) * 1000)
            return times

        clock = Thread(target=timer)
        clock.start()
        gc.callbacks.append(gc_event)
        try:
            with ThreadPoolExecutor(len(players) + 1) as pool:
                monitor = pool.submit(postgres)
                try:
                    # A 1008 can precede the post-reply work. No HTTP
                    # request between this ping and the next measured one.
                    for player in players:
                        began = perf_counter()
                        player.drain()
                        drain_ms.append((perf_counter() - began) * 1000)
                    futures = [pool.submit(worker, i) for i in range(len(players))]
                    ready.wait(10)
                    times = [f.result() for f in futures]
                finally:
                    stopped.set()
                    ready.abort()
                monitor.result()
        finally:
            stopped.set()
            clock.join()
            gc.callbacks.remove(gc_event)
        after = snapshot()
        if active:
            actor.call("SendAction", action_id=0)
        for player in players:
            notices = player.drain()
            visible = [k for k, _ in notices if k in ("SendActionNotice", "SceneInterActionPlayStatusNotice")]
            assert bool(visible) == (active and player is not outside)
        stages = {k: dict(over_100ms=v["over_100ms"] - before["slow_stages"][k]["over_100ms"],
                          last_message_id=v.get("last_message_id"),
                          cumulative_peak_ms=v["peak_ms"]) for k, v in after["slow_stages"].items()}
        stages["dispatch"]["heartbeat"] = {
            name: dict(over_100ms=data["over_100ms"] - before["slow_stages"]["dispatch"]["heartbeat"][name]["over_100ms"],
                       cumulative_peak_ms=data["peak_ms"])
            for name, data in after["slow_stages"]["dispatch"].get("heartbeat", {}).items()
        }
        detail = dict(phase=name, preflight_ms=percentiles(drain_ms),
                      actor=percentiles(times[0]), control=percentiles(times[-1]),
                      same_room=percentiles(list(chain.from_iterable(times[1:-1]))),
                      client_launch_lag=percentiles(dispatch_lag), timer_gap=percentiles(scheduler),
                      gc_max_ms=round(max(pauses, default=0), 3), server=stages,
                      pg_probe=percentiles([s[0] for s in sql]), pg_peak_active=max(s[1] for s in sql),
                      pg_peak_lock_waiters=max(s[2] for s in sql),
                      pg_peak_connections=max(s[3] for s in sql),
                      over_100ms=[dict(peer=p, turn=i, ms=round(duration, 3))
                                  for p, values in enumerate(times) for i, duration in enumerate(values)
                                  if duration >= 100][:100])
        report["phases"].append(detail)
        print(name, detail["same_room"], "control max", detail["control"]["max_ms"],
              "timer max", detail["timer_gap"]["max_ms"], "GC max", detail["gc_max_ms"],
              "server", {k:v["over_100ms"] for k,v in stages.items()}, flush=True)
        if args.output:
            args.output.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")

    if args.idle_first:
        phase("idle_first", False, False)
    phase("actions", True, False)
    phase("idle", False, False)
    phase("actions_again", True, False)
    phase("staggered_actions", True, True)
    phase("staggered_idle", False, True)
