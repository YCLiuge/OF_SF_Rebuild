"""Exercise admission, expiry and cross-ingress replay against one private Rust fixture."""
from concurrent.futures import ThreadPoolExecutor, wait
import socket
import time

from gateway_lab import HOST, MAX_NS
from pg_lab import check, wait_for


def disconnected(sock, pending=0, *, timeout=3):
    """Allow already queued GAME data. A read timeout is never proof of a closed route."""
    deadline = time.monotonic() + timeout
    try:
        while True:
            sock.settimeout(max(0.01, deadline - time.monotonic()))
            data = sock.recv(65536)
            if not data:
                break
            pending -= len(data)
            check(pending >= 0 and time.monotonic() < deadline, "withdrawn route still forwarding")
    except (ConnectionResetError, ConnectionAbortedError):
        pass
    return time.monotonic_ns()


def check_closed(gates):
    count = 0
    for gate in gates:
        for port in (gate.port, gate.api_port):
            with socket.create_connection((HOST, port), timeout=3) as client:
                disconnected(client)
            count += 1
    return count


def lose_renewals(cluster, game, peer, publish, ready):
    # Keep a GAME connection on A and an idle HTTP socket on B. The Rust HTTP
    # header timeout is 8 s, longer than the 4 s lease plus the test tolerance.
    with socket.create_connection((HOST, peer.api_port), timeout=3) as http:
        def lease():
            counts, issued = publish("serve")
            return issued if counts == [1, 1] else None

        issued = wait_for(lease, "both client connections", seconds=3)
        # No withdrawal or renewal on either control pipe until the two clients
        # have observed EOF/reset and all four listeners have refused fresh work.
        with ThreadPoolExecutor(max_workers=2) as readers:
            player = readers.submit(disconnected, game.player, 2 * 1024 * 1024, timeout=6)
            api = readers.submit(disconnected, http, timeout=6)
            elapsed = [f.result() - issued for f in (player, api)]
        check(all(MAX_NS <= n <= MAX_NS + 2_000_000_000 for n in elapsed), "unexpected lease expiry")
    rejected = check_closed(game.routes.gates)
    check(game.healthy(), "owner died during control silence")
    ready()
    # Lease expiry alone must not qualify a database for promotion.
    try:
        cluster.verify_fence()
    except RuntimeError as error:
        check(str(error) == "writer not fenced", "unexpected fencing result")
    else:
        raise RuntimeError("a live primary passed the pre-promotion fence")
    print("PASS no renewals, GAME and HTTP closed, 4 listeners refused, writer still owns realm", flush=True)
    return dict(lease_ms=MAX_NS // 1_000_000, game_ms=elapsed[0] // 1_000_000,
                http_ms=elapsed[1] // 1_000_000, rejected=rejected, owner_ready=True, fence_blocked=True)


def exercise_entry(cluster, game, generation, ready, replay):
    routes = game.routes
    epoch = len(routes.history) + 1
    target = "game-" + cluster.primary
    voters = ("data-" + cluster.primary, "data-" + cluster.sync)
    index = (epoch - 1) % 2
    selected, peer = routes.gates[index], routes.gates[1 - index]
    expected = [int(g is selected) for g in routes.gates]

    def publish(action):
        issued = time.monotonic_ns()
        if action == "serve":
            check(game.healthy(), "wrong game session")
            ready()
        responses = []
        for gate in routes.gates:
            proof = routes.authority.issue(gate, epoch, target, generation, action=action,
                                           voters=voters, issued=issued, expires=issued + MAX_NS)
            status, live, closed = gate.apply(proof)
            check(status == ("serving" if action == "serve" else "withdrawn-ok"),
                  f"{gate.name}: {status}")
            responses.append(live if action == "serve" else closed)
        return responses, issued

    def visit():
        ticket = game.login(selected)
        # A health response must come from this exact process, including on the spare route.
        for gate in routes.gates:
            response = game.request("/healthz", gateway=gate)
            check(response.get("ok") is True and response.get("nativeSession") == game.session,
                  "wrong HTTP target")
        if replay:
            game.replay(*replay, gateway=peer)
        return ticket

    check(publish("serve")[0] == [0, 0], "previous sessions survived")
    try:
        with ThreadPoolExecutor(max_workers=1) as pool:
            session = pool.submit(visit)
            while not wait([session], timeout=1).done:
                publish("serve")
            ticket = session.result()
        # Short HTTP sessions may still be draining after a successful response.
        wait_for(lambda: publish("serve")[0] == expected, "exactly one GAME client", seconds=3)
        if epoch == 1:
            routes.silence = lose_renewals(cluster, game, peer, publish, ready)
    finally:
        dropped, _ = publish("withdraw")
    check(dropped == ([0, 0] if epoch == 1 else expected), "client outlived its admission")
    if epoch != 1:
        disconnected(game.player, pending=2 * 1024 * 1024)
    check_closed(routes.gates)
    check(game.healthy(), "target stopped before withdrawal was verified")
    routes.history.append(dict(epoch=epoch, target=target, ingress=selected.name,
                               http_login=selected.name, http_retry=peer.name if replay else None,
                               game_live=expected, withdrawn=dropped))
    print(f"PASS HTTP + GAME {epoch} via {selected.name} to {target}, both closed", flush=True)
    return ticket
