"""Run a private, destructive rehearsal ONLY on newly created loopback fixtures."""
import argparse
from concurrent.futures import ThreadPoolExecutor, wait
from contextlib import nullcontext
from datetime import datetime, timezone
import json
from pathlib import Path
import re
import socket
import sys
import time

# Work with python -I -B. Import fixture modules from beside this file.
sys.path.insert(0, str(Path(__file__).resolve().parent))
from pg_lab import Cluster, HERE, HOST, NODES, check, local, wait_for
from fixture_player import Native, fields
from verify_failover import verify


def snapshot(c, node):
    # Capture receipts and actual game inventory, excluding credentials/tickets.
    row = json.loads(c.sql(node, """SELECT json_build_object(
        'uid', uid, 'level', level, 'name', name,
        'buys', (SELECT coalesce(sum(bought),0) FROM of_native_econ_shop_counts),
        'receipts', (SELECT count(*) FROM of_native_econ_gift_receipts),
        'orders', (SELECT coalesce(json_agg(request ORDER BY request),'[]') FROM of_native_econ_gift_receipts),
        'replies', (SELECT encode(sha256(coalesce(string_agg(reply, ''::bytea ORDER BY request),
                                         ''::bytea)), 'hex') FROM of_native_econ_gift_receipts),
        'asset', (SELECT encode(payload,'hex') FROM of_native_econ_inventory
                   WHERE NOT instance AND item_key=108),
        'overrides', (SELECT coalesce(json_object_agg(instance::text || '/' || item_key,
                                     encode(sha256(payload),'hex')),'{}') FROM of_native_econ_items),
        'inventory', (SELECT encode(sha256(convert_to(coalesce(string_agg(
            concat_ws('/', instance, item_key, encode(payload,'hex')), ',' ORDER BY instance,item_key),''),'UTF8')),
            'hex') FROM of_native_econ_inventory)
    ) FROM of_native_players;"""))
    check(row["buys"] == row["receipts"] == len(row["orders"]), "shop count and receipts disagree")
    raw = row.pop("asset")
    item = fields(fields(fields(bytes.fromhex(raw))[1])[5]) if raw else {}
    check(item.get(1, 108) == 108, "unexpected gift item")
    row["units"] = item.get(2, 0)
    return row


def expected(c, mark):
    return dict(system_id=c.system, realm_db="postgres", db_ip=HOST, db_port=c.ports[c.primary],
                timeline=c.timeline, writer=c.roles[c.writer], game_ip=HOST, peer="ha_" + c.sync,
                replicator=c.roles["rep_" + c.sync], peer_ip=HOST, lsn=mark)


def observe(c, mark):
    variables = expected(c, mark)
    arguments = ", ".join(f":'{k}'" for k in variables)
    value = json.loads(c.sql(c.primary, f"SELECT ofsf_ha.observe({arguments});",
                             "monitor", variables=variables))
    check(re.fullmatch("[a-f0-9]{64}", value.get("generation", "")),
          f"owner observation failed ({value.get('blocked')})")
    return value["generation"]


def probe(c, mark, generation, blocked=None, *, endpoint=None, **changes):
    variables = dict(expected(c, mark), generation=generation)
    variables.update(changes)
    args, env = c.conn(endpoint or c.primary, "monitor", variables=variables)
    result = c.invoke([*args, "-f", local(HERE / "probe.sql")], env=env, allow_error=True, timeout=8)
    if blocked:
        check(result.returncode == 3 and not result.stdout.strip() and
              ("BLOCK " + blocked).encode("ascii") in result.stderr, "expected BLOCK " + blocked)
    else:
        check(result.returncode == 0 and result.stdout.strip() == b"READY", "probe not ready")


def negatives(c, mark, generation):
    cases = [
        ("database", dict(system_id="0")), ("database", dict(db_port=1)),
        ("database", dict(realm_db="other")), ("timeline", dict(timeline=c.timeline + 1)),
        ("sync_policy", dict(peer="wrong")), ("realm_owner", dict(writer=c.roles["monitor"])),
        ("realm_owner", dict(game_ip="127.0.0.2")), ("sync_peer", dict(replicator="wrong")),
        ("sync_peer", dict(peer_ip="127.0.0.2")), ("watermark", dict(lsn="FFFFFFFF/FFFFFFFF")),
        ("watermark", dict(lsn="0/0")),
    ]
    for reason, changes in cases:
        probe(c, mark, generation, reason, **changes)
    probe(c, mark, "0" * 64, "generation")
    probe(c, mark, generation, "database", endpoint=c.sync, db_port=c.ports[c.sync])
    for statement in ("SELECT * FROM of_native_players;", "DELETE FROM of_native_econ_items;",
                      "INSERT INTO of_native_gm(uid) VALUES(1);", "UPDATE public.ha_barrier SET generation=0;",
                      f"SET ROLE {c.roles['inspector']};", f"SET ROLE {c.roles['owner']};"):
        c.denied(c.primary, "monitor", statement)
    c.denied(c.primary, c.writer, "UPDATE public.ha_barrier SET generation=0;")
    c.denied(c.primary, c.writer, f"SET ROLE {c.roles['inspector']};")
    return dict(mismatches=len(cases)+2, privilege_denials=8)


def start_game(c, game):
    mark = c.mark()
    c.cover(c.sync, mark)
    probe(c, mark, "0" * 64, "realm_owner")
    game.start()
    game.reject_second_owner()
    mark = c.mark()
    c.cover(c.sync, mark)
    generation = observe(c, mark)
    probe(c, mark, generation)
    return mark, generation


def expect_disconnect(sock, pending=0):
    deadline = time.monotonic() + 3
    try:
        while True:
            sock.settimeout(max(0.01, deadline-time.monotonic()))
            data = sock.recv(65536)
            if not data:
                return
            pending -= len(data)
            check(pending >= 0 and time.monotonic() < deadline, "withdrawn route still forwarding")
    except (ConnectionResetError, ConnectionAbortedError):
        pass


def enter_game(c, game, mark, generation):
    routes = game.routes
    if routes is None:
        return game.login()
    from gateway_lab import MAX_NS
    epoch = len(routes.history) + 1
    target = "game-" + c.primary
    voters = ("data-" + c.primary, "data-" + c.sync)
    selected = routes.gates[(epoch-1) % len(routes.gates)]

    def publish(action):
        issued = time.monotonic_ns()
        if action == "serve":
            # Bind each READY to this admission's original DB generation and WAL floor.
            check(game.healthy(), "wrong game session")
            probe(c, mark, generation)
        responses = []
        for gate in routes.gates:
            proof = routes.authority.issue(gate, epoch, target, generation, action=action,
                                           voters=voters, issued=issued, expires=issued+MAX_NS)
            status, live, closed = gate.apply(proof)
            check(status == ("serving" if action == "serve" else "withdrawn-ok"),
                  f"{gate.name}: {status}")
            responses.append(live if action == "serve" else closed)
        return responses

    check(publish("serve") == [0, 0], "previous sessions survived")
    with ThreadPoolExecutor(max_workers=1) as pool:
        session = pool.submit(game.login, selected)
        try:
            while not wait([session], timeout=1).done:
                publish("serve")
            ticket = session.result()
            active = publish("serve")
        finally:
            dropped = publish("withdraw")
    check(active == dropped == [int(g is selected) for g in routes.gates],
          "native session escaped route control")
    expect_disconnect(game.player, pending=2*1024*1024)
    for gate in routes.gates:
        with socket.create_connection((HOST, gate.port), timeout=3) as client:
            expect_disconnect(client)
    check(game.healthy(), "target stopped before withdrawal was verified")
    routes.history.append(dict(epoch=epoch, target=target, ingress=selected.name,
                               live=active, closed=dropped))
    print(f"PASS GAME {epoch} via {selected.name} to {target}, both withdrawn, target healthy", flush=True)
    return ticket


def confirm(c, generation, wanted, *, include_spare=False):
    mark = c.mark()
    proof = c.cover(c.sync, mark)
    if include_spare:
        spare, = set(NODES) - {c.primary, c.sync}
        c.cover(spare, mark)
    for node in c.running:
        current = snapshot(c, node)
        mismatch = [k for k in wanted if current[k] != wanted[k]]
        check(not mismatch, f"replica or receipt mismatch on {node}: {mismatch}")
    probe(c, mark, generation)
    return proof


def claimed(c, previous, order):
    current = snapshot(c, c.primary)
    check(current["orders"] == sorted([*previous["orders"], order["request_id"]])
          and current["inventory"] != previous["inventory"]
          and current["units"] == previous["units"] + (120 if previous["receipts"] == 0 else 60)
          and current["receipts"] == previous["receipts"] + 1, "gift not applied exactly once")
    return current


def replace_sync(c, game, generation, ticket):
    """Lose only B. Show a real game COMMIT waits, then C protects ongoing writes."""
    node, failed = c.primary, c.sync
    spare, = set(NODES) - {node, failed}
    order = game.order(ticket)
    initial = snapshot(c, node)
    proof = confirm(c, generation, initial, include_spare=True)
    c.stop(failed)
    probe(c, proof["mark"], generation, "sync_peer")
    check(game.healthy(), "unexpected loss of HTTP process")
    # The synthetic injection intentionally bypasses routing to exercise SQLx's commit wait.
    with ThreadPoolExecutor(max_workers=1) as executor:
        result = executor.submit(game.claim, order)
        wait_for(lambda: c.sql(node, f"""SELECT count(*) FROM pg_stat_activity
            WHERE usename='{c.roles[c.writer]}' AND datname='postgres' AND application_name='ofsf-game'
              AND state='active' AND wait_event='SyncRep' AND wait_event_type='IPC'
              AND btrim(query,' ;')='COMMIT';""") == "1", "native gift commit waiting for a replica",
                 seconds=10)
        check(not result.done(), "gift returned early")
        transfer = c.swap_sync(spare)
        successor = result.result(timeout=10)
    wanted = claimed(c, initial, order)
    confirm(c, generation, wanted)
    c.start(failed)
    c.cover(failed, c.mark())
    # Restore the documented A/B/C ordering only after B has caught up again.
    restored = c.swap_sync(failed)
    confirm(c, generation, wanted, include_spare=True)
    print("PASS synchronous member loss, game commit held, protected replacement and return", flush=True)
    return successor, wanted, dict(wait="IPC/SyncRep", transfer=transfer, restored=restored)


def transition(c, game, generation, ticket, wanted, divergent):
    old, new = c.primary, c.sync
    spare, = set(NODES) - {old, new}
    order = game.order(ticket)
    if divergent:
        c.stop(spare)
    with ThreadPoolExecutor(max_workers=2) as executor:
        replies = list(executor.map(game.claim, [order, order]))
    check(replies[0] == replies[1], "parallel replay disagrees")
    wanted = claimed(c, wanted, order)
    proof = confirm(c, generation, wanted, include_spare=not divergent)
    print(f"PASS {old} confirmed receipt {wanted['receipts']} on {new}, duplicate unchanged", flush=True)
    started = time.monotonic()
    if divergent:
        c.stop(new)
        probe(c, proof["mark"], generation, "sync_peer")
        game.stop()
        c.revoke()
        marker = c.fork_marker()
        c.fence()
    else:
        marker = None
        c.fence(game)
    check(game.child is None and c.writer is None and not c.running, "old writer may still be active")
    switch = c.promote(old, spare, proof, marker)
    check(snapshot(c, new) == snapshot(c, spare) == wanted, "missing confirmed transaction after promotion")
    mark, next_generation = start_game(c, game)
    probe(c, mark, generation, "generation")
    check(next_generation != generation, "stale realm generation")
    next_ticket = enter_game(c, game, mark, next_generation)
    recovered_ms = round(1000 * (time.monotonic() - started))
    check(snapshot(c, new) == wanted, "asset or receipt changed on re-login")
    # The harness retained the earlier response for comparison only. Retry the
    # same business request with its original ticket after re-authenticating.
    check(game.claim(order) == replies[0], "original result changed")
    conflict = game.request("claim-gift", dict(order, grid=2), 409)
    check(conflict.get("error") == "gift_ticket_used", "changed input was accepted")
    confirm(c, next_generation, wanted)
    rejoin = c.rebuild(old)
    check(game.healthy(), "game stopped during backup")
    final = confirm(c, next_generation, wanted, include_spare=True)
    print(f"PASS {old}->{new} timeline {c.timeline}, native re-login, identical receipt, "
          f"conflict denied, {old} rebuilt async", flush=True)
    evidence = dict(confirmed=proof, marker=marker, takeover=switch, rejoin=rejoin, final=final,
                    shutdown="game handle then PG" if divergent else "PG then lease loss",
                    through_scene_ms=recovered_ms, buys=wanted["buys"], receipts=wanted["receipts"],
                    inventory=wanted["inventory"], replies=wanted["replies"], units=wanted["units"])
    return next_generation, next_ticket, wanted, evidence


def restart_game(c, game, generation, wanted):
    """A control run isolates the one-time story grant from all later failovers."""
    old_boot = c.boot(c.primary)
    started = time.monotonic()
    game.stop()
    c.rotate_game()
    check(c.boot(c.primary) == old_boot and c.timeline == 1, "unexpected database restart")
    mark, current = start_game(c, game)
    probe(c, mark, generation, "generation")
    check(snapshot(c, c.primary) == wanted, "game restart changed committed assets")
    ticket = enter_game(c, game, mark, current)
    wait_for(lambda: c.sql(c.primary, "SELECT awarded FROM of_native_intro;") == "t",
             "first plaza story grant")
    elapsed = round(1000 * (time.monotonic() - started))
    entered = snapshot(c, c.primary)
    changed = {key for key in entered if wanted[key] != entered[key]}
    check(changed <= {"inventory", "overrides"}, "shop or player changed on first plaza entry")
    # story.rs::INITIAL is issued once when this synthetic player first reaches
    # the plaza. Existing items must not disappear. Later inventory checks are exact.
    initial = {100000021, 100000000, 100000001, 100000002, 100000003, 100000006,
               100000009, 100000010, 100000011, 101000003, 101000001, 100000025,
               4050, 100000027, 100000035, 100000036, 100000037}
    left, right = wanted["overrides"], entered["overrides"]
    keys = {k for k in left.keys() | right.keys() if left.get(k) != right.get(k)}
    check(left.keys() <= right.keys() and keys <= {f"false/{k}" for k in initial},
          f"unexpected item changes on first plaza entry: {sorted(keys)}")
    confirm(c, current, entered, include_spare=True)
    print("PASS game-only restart, same PG boot, prior login denied, first plaza grant", len(keys), flush=True)
    return current, ticket, entered, dict(ms=elapsed, units=entered["units"], story_items=len(keys))


def exercise(args):
    started = datetime.now(timezone.utc).isoformat(timespec="seconds")
    gateways = nullcontext()
    if args.gateways:
        from gateway_lab import Lab
        gateways = Lab()
    with Cluster(args) as c, gateways as routes, Native(c, args, routes) as game:
        c.initialize()
        c.admit()
        mark, generation = start_game(c, game)
        tests = negatives(c, mark, generation)
        ticket = enter_game(c, game, mark, generation)
        check(snapshot(c, c.primary)["receipts"] == 0, "unexpected preexisting asset")
        print("PASS real registration, game login and scene, owner lock, probe and privilege denials", flush=True)
        ticket, wanted, sync = replace_sync(c, game, generation, ticket)
        generation, ticket, wanted, restart = restart_game(c, game, generation, wanted)
        report = dict(schema=1, loopback=True, synthetic=True, postgres=c.version, started=started,
                      negatives=tests, sync=sync, game_restart=restart, rounds=[])
        for i in range(args.rounds):
            generation, ticket, wanted, evidence = transition(c, game, generation, ticket, wanted, i % 2 == 1)
            report["rounds"].append(evidence)
        check(wanted["receipts"] == args.rounds + 1, "lost or duplicate receipts")
        if routes:
            report.update(schema=2, routes=routes.history)
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for flag in ("pg-bin", "psql", "server", "resources", "work"):
        parser.add_argument("--" + flag, type=Path, required=True)
    parser.add_argument("--rounds", type=int, choices=range(1, 4), default=3)
    parser.add_argument("--gateways", action="store_true", help="route native GAME through two private relays")
    args = parser.parse_args()
    report = exercise(args)
    check(verify(report) == args.rounds, "incomplete rehearsal report")
    destination = local(args.work) / ("evidence-" + datetime.now(timezone.utc).strftime("%Y%m%d-%H%M%S-%f") + ".json")
    with destination.open("x", encoding="utf-8") as out:
        json.dump(report, out, sort_keys=True, indent=2)
        out.write("\n")
    print("PASS all native processes stopped, temporary databases removed", destination)


if __name__ == "__main__":
    main()
