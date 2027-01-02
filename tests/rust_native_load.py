"""Measure the standalone Rust realm through real native TCP clients in a new disposable PG database."""
import argparse
from contextlib import ExitStack
import hashlib
import json
import os
from pathlib import Path
import secrets
import socket
import subprocess
import sys
from tempfile import TemporaryDirectory, TemporaryFile
from time import monotonic, sleep
from urllib.parse import urlsplit, urlunsplit
from uuid import uuid4

sys.path.insert(0, str(Path(__file__).resolve().parent))
from archive_retirement import ROOT, connection
from archive_roundtrip import test_ports


def fixture(query, token_file, players, group):
    assert query("SELECT count(*) FROM of_native_players") == ["0"]
    # Stage accounts and unconsumed game tickets only in this new database.
    # Every peer still executes the normal game-ticket transaction and receives
    # the native starter inventory, main data and room membership over the wire.
    query(f"""INSERT INTO of_native_players(uid,slot,username,name,name_key,salt,verifier,scene,channel,last_join)
              SELECT 1000001+i,'ofp_'||lpad(to_hex(i),32,'0'),'load-'||i,'Player'||i,'player'||i,
                     decode(repeat('00',16),'hex'),decode(repeat('00',32),'hex'),9999,1+i/{group},1
              FROM generate_series(0,{players-1}) i""")
    assert query("SELECT count(*) FROM of_native_econ_starters") == ["1"]
    query("INSERT INTO of_native_econ_roots(uid,version) SELECT uid,version FROM of_native_players CROSS JOIN of_native_econ_starters")
    with token_file.open("w", encoding="ascii") as f:
        for offset in range(0, players, 400):
            rows = []
            for i in range(offset, min(offset + 400, players)):
                token = "oft_" + secrets.token_urlsafe(32)
                f.write(token + "\n")
                digest = hashlib.sha256(token.encode("ascii")).hexdigest()
                rows.append(f"(decode('{digest}','hex'),{1000001+i},'game',now()+interval '20 minutes')")
            query("INSERT INTO of_native_tickets(digest,uid,kind,expires) VALUES " + ",".join(rows))


def process_cpu(process):
    """Cumulative userspace + kernel seconds. Windows keeps exited process handles valid."""
    if os.name == "nt":
        import ctypes
        from ctypes import wintypes
        times = [wintypes.FILETIME() for _ in range(4)]
        get_times = ctypes.WinDLL("kernel32", use_last_error=True).GetProcessTimes
        get_times.argtypes = [wintypes.HANDLE] + [ctypes.POINTER(wintypes.FILETIME)] * 4
        if not get_times(int(process._handle), *(ctypes.byref(t) for t in times)):
            raise ctypes.WinError(ctypes.get_last_error())
        return sum((t.dwHighDateTime << 32) + t.dwLowDateTime for t in times[2:]) / 10_000_000
    stat = Path(f"/proc/{process.pid}/stat")
    if stat.is_file():
        ticks = stat.read_text().rsplit(")", 1)[1].split()
        return (int(ticks[11]) + int(ticks[12])) / os.sysconf("SC_CLK_TCK")
    return None


def db_counters(query):
    raw = query("""SELECT json_build_object('commits',xact_commit,'rollbacks',xact_rollback,
        'buffer_hits',blks_hit,'blocks_read',blks_read,'rows_inserted',tup_inserted,
        'rows_updated',tup_updated,'temp_bytes',temp_bytes)::text
        FROM pg_stat_database WHERE datname=current_database()""")
    return json.loads(raw[0])


def run(args):
    base = os.environ["OFSF_DATABASE_URL"]
    name = "ofnative_load_" + uuid4().hex
    dsn = urlunsplit(urlsplit(base)._replace(path="/" + name))
    game, http, public, admin_port = test_ports(4)
    exe = ".exe" if os.name == "nt" else ""
    server = args.build_dir / ("of-game-server" + exe)
    driver = getattr(args, "driver", None) or args.build_dir / "examples" / ("native_load" + exe)
    if not (server.is_file() and driver.is_file()):
        raise ValueError("Build of-game-server and its native_load example in the requested directory")
    artifacts = {path.name: hashlib.sha256(path.read_bytes()).hexdigest() for path in (server, driver)}
    workers=["--workers",args.workers] if args.workers is not None else []
    probe=subprocess.run([str(server),*workers,"--runtime-info"],capture_output=True)
    scheduler=json.loads(probe.stdout) if probe.returncode==0 else None
    if workers and scheduler is None:
        raise ValueError("The requested executable does not accept the specified worker setting")
    with ExitStack() as lifetime:
        admin = lifetime.enter_context(connection(base))
        admin("CREATE DATABASE " + name)
        lifetime.callback(admin, "DROP DATABASE " + name + " WITH (FORCE)")
        query = lifetime.enter_context(connection(dsn))
        pg_settings=json.loads(query("""SELECT json_build_object('version',current_setting('server_version'),
                 'fsync',current_setting('fsync'),'synchronous_commit',current_setting('synchronous_commit'),
                 'full_page_writes',current_setting('full_page_writes'))::text""")[0])
        log = lifetime.enter_context(TemporaryFile())
        temp = Path(lifetime.enter_context(TemporaryDirectory(prefix="of-native-load-")))
        tls_options=[]
        driver_env=os.environ.copy()
        driver_env.pop("OFSF_BENCH_CA",None)
        if args.tls:
            # Use the same trusted test CA and game route as the national launcher.
            from archive_roundtrip import of_rebuild
            legacy=args.resources.parent
            of_rebuild.load_legacy(legacy)
            sys.path.insert(0,str(legacy/"tests"))
            from test_native_player_gateway import certificates
            certs=certificates(temp)
            if not certs: raise RuntimeError("OpenSSL required for TLS capacity test")
            driver_env["OFSF_BENCH_CA"]=str(certs/"ca.pem")
            tls_options=["--tls-listen",f"127.0.0.1:{public}","--cert",str(certs/"server.pem"),"--key",str(certs/"server.key")]
        server_env = dict(os.environ, OFSF_DATABASE_URL=dsn)
        driver_env.pop("OFSF_TEST_MOTION_SAMPLE", None)
        driver_env.pop("OFSF_TEST_MOTION_FENCE", None)
        if args.movement_probe:
            driver_env["OFSF_TEST_MOTION_FENCE"] = str(temp)
            server_env["OFSF_MOVEMENT_PROBE"] = "1"
            driver_env["OFSF_TEST_MOTION_SAMPLE"] = "1"
        if args.scene_actions or args.movement_probe:
            from rust_manager_browser import request
            token = secrets.token_urlsafe(32)
            server_env.update(OF_ADMIN_PORT=str(admin_port), OF_ADMIN_TOKEN=token,
                              OFSF_ADMIN_INITIAL_PASSWORD=secrets.token_urlsafe(24))
        proc = subprocess.Popen([str(server), "--game", f"127.0.0.1:{game}", "--http", f"127.0.0.1:{http}",
                                 "--resources", str(args.resources),
                                 *tls_options,*workers,
                                 "--connections", str(args.players + 10), "--pg-connections", str(args.pg_connections)],
                                env=server_env, cwd=ROOT, stdout=log, stderr=subprocess.STDOUT)
        def stop():
            if proc.poll() is None:
                proc.terminate()
            proc.wait(timeout=20)
        lifetime.callback(stop)
        deadline = monotonic() + 60
        while query("SELECT to_regclass('of_native_econ_starters') IS NOT NULL") != ["t"] or query(
                    "SELECT count(*) FROM of_native_econ_starters") == ["0"]:
            if proc.poll() is not None or monotonic() >= deadline:
                log.seek(0)
                raise RuntimeError("Rust realm did not start: " + log.read().decode(errors="replace")[-2500:])
            sleep(.1)
        # Resource loading continues after schema migration. Drive traffic only
        # when the same listener the players will use is accepting connections.
        while True:
            try:
                with socket.create_connection(("127.0.0.1",public if args.tls else game),timeout=.4):
                    break
            except OSError:
                if proc.poll() is not None or monotonic()>=deadline:
                    log.seek(0)
                    raise RuntimeError("Realm listener did not become ready: "+log.read().decode(errors="replace")[-1800:])
                sleep(.1)
        tickets = temp / "tickets"
        fixture(query, tickets, args.players, args.group)
        if args.campaign_burst:
            from archive_roundtrip import of_rebuild
            of_rebuild.load_legacy(args.resources.resolve().parent)
            from local_game_service import pb
            def quantity(encoded):
                return pb.ItemDetail.FromString(bytes.fromhex(encoded)).main_item.base_item.num
            baseline=query("SELECT encode(payload,'hex') FROM of_native_econ_starter_items WHERE NOT instance AND item_key=101")
            starting_quantity=quantity(baseline[0]) if baseline else 0
            query("""INSERT INTO of_native_codes(code,kind,quota,rewards) VALUES ('LOAD-CAMPAIGN','redemption',0,'{"101":3}')""")
        if args.reads_only or args.preseed_settings:
            query("""INSERT INTO of_native_archive(uid,key,value) SELECT uid,convert_to('native-load-setting','UTF8'),
                  convert_to((uid-1000001)::text||'-0','UTF8') FROM of_native_players""")
        cmd = [str(driver), f"127.0.0.1:{public if args.tls else game}", str(tickets), str(args.group), str(args.rounds),str(args.rate),
               str(args.admissions), args.source_ip, str(args.first_port)]
        if args.campaign_burst:
            cmd.append("campaign")
        elif args.burst:
            cmd.append("burst")
        elif args.writes_only:
            cmd.append("writes")
        elif args.reads_only:
            cmd.append("reads")
        elif args.scene_actions:
            cmd.append("actions")
        elif args.movement_only:
            cmd.append("movement")
        before = db_counters(query)
        server_start = process_cpu(proc)
        measured_start = monotonic()
        if os.name != "nt":
            import resource
            def child_cpu():
                usage = resource.getrusage(resource.RUSAGE_CHILDREN)
                return usage.ru_utime + usage.ru_stime
            child_start = child_cpu()
        # Sample the completed workload before closing sockets. Otherwise
        # 1208 also contains the mass disconnect's expected failed offers.
        diagnostics = {}
        with subprocess.Popen(cmd,stdout=subprocess.PIPE,text=True,env=driver_env) as done:
            try:
                if args.movement_probe:
                    deadline = measured_start + 960
                    while not (temp / "ready").is_file():
                        if done.poll() not in (None, 0):
                            raise RuntimeError(f"Native load driver failed before the live check ({done.returncode})")
                        if done.returncode == 0 or monotonic() >= deadline:
                            raise RuntimeError("Missing live counters fence; rebuild native_load")
                        sleep(.02)
                    # A TCP read may finish before the writer records its flush.
                    deadline = monotonic() + 4
                    while True:
                        code, data = request(admin_port, "GET", "/admin/v1/operations/realm.telemetry", token)
                        assert code == 200
                        live = data["result"]["network"]
                        frames = live["performance"]["delivery"]["frames"]
                        if not any(f["unconfirmed"] for f in frames.values()) or monotonic() >= deadline:
                            break
                        sleep(.02)
                    diagnostics["network"] = live
                    (temp / "release").touch()
                output, _ = done.communicate(timeout=960)
            except BaseException:
                if done.poll() is None:
                    done.kill()
                done.communicate()
                raise
            driver_cpu = process_cpu(done) if os.name == "nt" else child_cpu() - child_start
        measured = monotonic() - measured_start
        server_end = process_cpu(proc)
        after = db_counters(query)
        # Keep teardown separate. These queries never run inside a measured tick.
        if (args.scene_actions or args.movement_probe) and proc.poll() is None:
            code, value = request(admin_port, "GET", "/admin/v1/operations/realm.telemetry", token)
            assert code == 200
            network = value["result"]["network"]
            if args.movement_probe:
                diagnostics["after_close_frames"] = network["performance"]["delivery"]["frames"]
            else:
                diagnostics["network"] = network
        if done.returncode:
            if args.scene_actions:
                print(json.dumps(dict(driver_exit_code=done.returncode, binaries_sha256=artifacts,
                                      scheduler=scheduler, **diagnostics)), flush=True)
            log.seek(0)
            raise RuntimeError("Native load driver failed; realm output: " + log.read().decode(errors="replace")[-1800:])
        result = json.loads(output)
        result.update(diagnostics)
        result["admission_and_load"] = dict(wall_seconds=round(measured,3),
            server_cpu_seconds=None if server_start is None or server_end is None else round(server_end-server_start,3),
            driver_cpu_seconds=round(driver_cpu,3),postgres={k:after[k]-v for k,v in before.items()})
        assert result["players"] == args.players
        no_movement = args.campaign_burst or args.burst or args.writes_only or args.reads_only
        assert result["verified_movement_deliveries"] == (0 if no_movement else args.players*args.rounds*args.group)
        if args.movement_probe:
            delivery = result["network"]["performance"]["delivery"]
            probe = delivery["movement_probe"]
            expected = result["verified_movement_deliveries"]
            assert result["verified_self_enters"] == args.players
            assert result["verified_visible_pairs"] == args.players * (args.group - 1)
            assert result["network"]["pressure_closes"] == 0
            for key, count in (("movement_1206", expected),
                               ("snapshot_1016", args.players),
                               ("presence_1208", result["verified_presence_frames"])):
                counters = delivery["frames"][key]
                assert counters["attempted"] == counters["queued"] == counters["flushed"] == count, (key, counters)
                assert not any(counters[k] for k in ("rejected", "skipped", "unconfirmed", "write_failed")), counters
            # The first recorder transitions the sender out of the loading state.
            assert probe["enabled"] and probe["ready_publications"] == args.players*(args.rounds-1)
            assert probe["overlapping_publications"] <= probe["ready_publications"]
            assert probe["candidate_frames"] == probe["ready_publications"]*(args.group-1)
            assert probe["adjacent_frames"] <= probe["candidate_frames"]
        final_round = 0 if args.burst or args.reads_only else args.rounds-1
        verified_settings = int(query(f"""SELECT count(*) FROM of_native_archive WHERE key=convert_to('native-load-setting','UTF8')
             AND value=convert_to((uid-1000001)::text||'-'||'{final_round}','UTF8')""")[0])
        assert verified_settings == (0 if args.movement_only or args.scene_actions or args.campaign_burst else args.players)
        if args.scene_actions:
            assert result["mode"] == "scene-actions"
            assert result["completed_requests"] == 3 * args.players * args.rounds
            for event in ("action", "pose"):
                assert args.players * args.group <= result[f"verified_{event}_deliveries"] <= result["verified_movement_deliveries"]
        if args.campaign_burst:
            receipts=int(query("SELECT count(*) FROM of_native_code_claim WHERE code='LOAD-CAMPAIGN'")[0])
            rows=query("SELECT encode(payload,'hex') || ':' || count(*) FROM of_native_econ_items WHERE NOT instance AND item_key=101 GROUP BY payload")
            balances=0
            for row in rows:
                encoded,count=row.split(":")
                assert quantity(encoded)==starting_quantity+3
                balances+=int(count)
            assert receipts==balances==args.players,(receipts,balances,args.players)
            result.update(checked_claim_receipts=receipts,checked_inventory_balances=balances)
        assert query("SELECT count(*) FROM of_native_tickets WHERE kind='game'") == ["0"]
        expected_poses = []
        # The Vector3 fixture sets protobuf int32 field 1 (positive x) only.
        for i in range(0 if no_movement else args.players):
            n = (i+1)*1000+args.rounds
            expected = bytearray([8])
            while n>=128:
                expected.append((n&127)|128)
                n >>= 7
            expected.append(n)
            expected_poses.append(expected.hex())
        if expected_poses:
            deadline = monotonic() + 90
            while query("SELECT encode(position,'hex') FROM of_native_players ORDER BY uid") != expected_poses:
                if monotonic() >= deadline:
                    raise RuntimeError("Final position checkpoints do not match client acknowledgments")
                sleep(.2)
        result.update(checked_settings=verified_settings, checked_positions=len(expected_poses), binaries_sha256=artifacts,
                      settings_preseeded=args.reads_only or args.preseed_settings,postgres_settings=pg_settings,
                      scheduler=scheduler,pg_connections=args.pg_connections, cold_admission_parallelism=args.admissions,
                      ticket_issuance="preseeded in disposable database", transport="public TLS loopback" if args.tls else "native TCP loopback")
        print(json.dumps(result, indent=2))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--build-dir", type=Path, default=ROOT / "target" / "release")
    parser.add_argument("--driver", type=Path, help="Use one driver executable to compare multiple builds")
    parser.add_argument("--resources", type=Path, default=ROOT.parent / "OverField-Server" / "resources")
    parser.add_argument("--players", type=int, default=200)
    parser.add_argument("--group", type=int, default=20)
    parser.add_argument("--rounds", type=int, default=6)
    parser.add_argument("--rate", type=int, default=2500)
    parser.add_argument("--admissions", type=int, default=96)
    parser.add_argument("--pg-connections", type=int, default=32)
    parser.add_argument("--workers",help="Set the Rust authority's Tokio worker count or auto")
    parser.add_argument("--source-ip", default="127.0.0.1")
    parser.add_argument("--tls",action="store_true",help="Connect through the verified public TLS player route")
    parser.add_argument("--preseed-settings",action="store_true",help="Measure established keys rather than first-time creation")
    parser.add_argument("--first-port", type=int, default=0)
    parser.add_argument("--movement-probe", action="store_true",
                        help="Verify ordinary 1203 samples and actual 1206 deliveries against telemetry")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--campaign-burst",action="store_true",help="Simultaneously redeem one shared unlimited campaign with real item awards, then reconcile all receipts and balances")
    mode.add_argument("--burst", action="store_true", help="Issue one simultaneous 1211 per online player")
    mode.add_argument("--writes-only", action="store_true", help="Pace only 1211, verify every commit and report one-second ACK counts")
    mode.add_argument("--reads-only", action="store_true", help="Read preseeded PG settings without a preceding SET")
    mode.add_argument("--movement-only", action="store_true", help="Verify every reported position at every room member")
    mode.add_argument("--scene-actions", action="store_true", help="Each round sends an action, a pose and a position")
    args = parser.parse_args()
    args.build_dir = args.build_dir.resolve()
    if args.movement_probe and (not args.movement_only or args.rounds < 2):
        parser.error("--movement-probe requires --movement-only and at least two rounds")
    if args.group < 1 or not 1 <= args.players <= 30000 or args.players%args.group or min(args.rounds,args.rate,args.admissions,args.pg_connections)<1:
        parser.error("Choose equal rooms, 1..30000 players and positive load parameters")
    if args.preseed_settings and (args.movement_only or args.scene_actions or args.campaign_burst):
        parser.error("Preseeded settings require a settings workload")
    run(args)
