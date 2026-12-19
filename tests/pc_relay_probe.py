"""PC .NET 6 and Android .NET 8 probes. Run with --isolated for a fresh local PostgreSQL cluster."""
from concurrent.futures import ThreadPoolExecutor, as_completed
from contextlib import ExitStack
from hashlib import sha256
from importlib.util import module_from_spec, spec_from_file_location
import json
from pathlib import Path
import re
import shutil
import subprocess


def game_sources(candidate, src):
    # Same complete directory pin and source adaptations as the managed build.
    # The test skips the Unity scene, renderer and module loader.
    selected = {
        "ChineseChessModule": {"ChessRuntime.cs"},
        "DrawGuessModule": {"MainLogic.cs", "ChannelSync.cs", "BoardRuntime.cs", "FreePaintingRuntime.cs"},
    }
    for folder, module, _, expected in candidate.authors.MODULES:
        if folder not in selected:
            continue
        root = candidate.SCREEN.parent / folder
        files = {p.relative_to(root).as_posix(): p.read_text(encoding="utf-8-sig") for p in sorted(root.rglob("*"))
                 if p.suffix in (".cs", ".csproj")}
        payload = b"".join(name.encode() + b"\0" + content.encode() + b"\0" for name, content in files.items())
        if sha256(payload).hexdigest() != expected:
            raise ValueError("Pinned author module changed: " + folder)
        for name, content in files.items():
            if name not in selected[folder] and not name.startswith("Core/"):
                continue
            path = src / folder / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(candidate.authors.adapt(module, name, content, candidate.replace),
                            encoding="utf-8", newline="\n")
            yield path


def build_pc_probe(root, files, env):
    """Use the candidate's pinned staging code, in the disposable fixture only."""
    adapter = root.parent / "OF_Launcher_Cpp/compat/managed-relay/build_relay.py"
    spec = spec_from_file_location("pc_candidate", adapter)
    candidate = module_from_spec(spec)
    spec.loader.exec_module(candidate)
    src = files / "pc-source"
    candidate.stage(root / ".local/managed-mod/exact-source", src)
    dotnet = Path(shutil.which("dotnet")).resolve(strict=True)
    runtime = dotnet.parent / "shared/Microsoft.NETCore.App/6.0.36"
    sdk = subprocess.check_output([dotnet, "--version"], text=True, env=env).strip()
    csc = dotnet.parent / "sdk" / sdk / "Roslyn/bincore/csc.dll"

    def compile_file(target, sources, *flags):
        options = ["-nologo", "-nostdlib+", "-nullable:enable", "-langversion:latest",
                   f'-out:"{target}"', *flags]
        options.extend(f'-r:"{path}"' for path in candidate.base.assemblies(runtime.resolve(strict=True)))
        options.extend(f'"{path}"' for path in sources)
        response = target.with_suffix(".rsp")
        response.write_text("\n".join(options), encoding="utf-8")
        subprocess.run([dotnet, csc, "@" + str(response)], check=True, env=env, timeout=60)

    fixture = root / "tests/pc_relay"
    json_lib = shutil.copyfile(candidate.MELOADER / "net6/Newtonsoft.Json.dll", files / "Newtonsoft.Json.dll")
    host = files / "PcHost.dll"
    client = sorted((src / "服务器/Chat.Client").glob("*.cs"))
    protocol = sorted((src / "服务器/Chat.Protocol").glob("*.cs"))
    sources = [src / "mod/st/NetChater.cs", fixture / "Host.cs"]
    sources.extend(sorted((src / "mod/Network").glob("*.cs")))
    sources.extend(p for p in client + protocol if p.name not in ("ChatClient.cs", "LineReader.cs"))
    compile_file(host, sources, "-target:library")
    test = files / "PcRelay.dll"
    sources = [src / "mod" / (name + ".cs") for name in
               ("PlayerProtocol", "PlayerSession", "LauncherRoleControl", "RelayLink", "RelaySocket")]
    sources.extend(client)
    sources.extend([src / "服务器/Chat.Protocol/LineReader.cs", src / "Logic/Network/BusinessNetworkRuntime.cs",
                    fixture / "Program.cs", fixture / "Games.cs", fixture / "PaintingSystem.cs",
                    root / "tests/android_relay/CrossPeer.cs"])
    sources.extend(game_sources(candidate, src))
    compile_file(test, sources, "-target:exe", "-define:LOGIC_NETWORK_TRANSPORT",
                 f'-r:"{host}"', f'-r:"{json_lib}"')
    test.with_suffix(".runtimeconfig.json").write_text(json.dumps({"runtimeOptions": {
        "tfm": "net6.0", "framework": {"name": "Microsoft.NETCore.App", "version": runtime.name}
    }}), encoding="ascii")
    return test


def exercise(pc, android, env, post, move_pc, move_mobile, social, names,
             physical, label, pin, rust, compat, alice, bob):
    def stop(child):
        if child.poll() is None:
            child.kill()
        child.wait(timeout=5)
        for stream in (child.stdin, child.stdout, child.stderr):
            stream.close()

    def fail(child, name):
        if child.poll() is None:
            child.wait(timeout=3)
        detail = child.stderr.read(160).decode("ascii", "replace").strip()
        if not re.fullmatch(r"FAIL [a-zA-Z -]+ \([a-zA-Z0-9]+\)", detail):
            detail = "relay probe failed"
        raise RuntimeError(name + " " + detail)

    with ThreadPoolExecutor(max_workers=2) as pool, ExitStack() as cleanup:
        def send(child, fields):
            child.stdin.write(json.dumps(fields).encode("ascii") + b"\n")
            child.stdin.flush()

        def start(path, fields):
            child = subprocess.Popen(["dotnet", str(path)], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                     stderr=subprocess.PIPE, env=env)
            cleanup.callback(stop, child)
            send(child, dict(fields, names=names))
            return child

        def grant_for(channel):
            grant = post("mod-bind", account_port=compat, **bob)
            return dict(physical=channel, ticket=grant["ticket"], epoch=int(grant["session_generation"]))

        # No role credentials in argv, environment, disk fixture or diagnostics.
        desktop = start(pc, dict(grant_for(physical), pin=pin, port=compat, module=bob["module_id"]))
        if pool.submit(desktop.stdout.readline).result(timeout=15).strip() != b"PLAYING":
            fail(desktop, "PC")
        mobile = start(android, dict(cross=True, physical=physical, pin=pin, rust=dict(alice, port=rust)))
        probes = [(desktop, "PC"), (mobile, "Android")]

        def expect(*steps):
            reads = {pool.submit(child.stdout.readline): (child, name, step)
                     for (child, name), step in zip(probes, steps, strict=True) if step}
            for result in as_completed(reads, timeout=33):
                child, name, step = reads[result]
                if result.result().strip() != step:
                    fail(child, name)

        for phase in (b"PCSCREEN", b"MOBILESCREEN", b"CHESS", b"CANVAS", b"ROOM", b"GUESS", b"CLOSED"):
            expect(phase, phase)
            for child, _ in probes:
                send(child, "CONTINUE")
        expect(b"READY", b"READY")
        moved = move_pc(2 if label != 2 else 1)
        try:
            assert moved != physical
            expect(b"MOVED", b"ALONE")
            # Move both native players, including a real map change. The old
            # WSS streams must close before either side requests a fresh grant.
            distant = move_mobile(3 if label != 3 else 4, scene=2)
            assert distant != physical and distant != moved
            expect(None, b"MOVED")
            social("befriend")
            send(desktop, grant_for(moved))
            send(mobile, dict(physical=distant))
            expect(b"BOUND", b"BOUND")
            for child, _ in probes:
                send(child, "GO")
            for child, name in probes:
                if child.wait(timeout=15) or child.stdout.read().strip() != f"PASS {name} cross".encode():
                    fail(child, name)
            social("delete")
        finally:
            assert move_mobile(label) == physical
            assert move_pc(label) == physical
        print("PASS .NET 6 PC RelayLink/BusinessNetworkRuntime/NetChater + .NET 8 Android RealmRelayEndpoint on Rust, "
              "ChineseChessModule and MobileChessRoom both owners, DrawGuessModule and PaintingSession "
              "two-way multi-packet strokes, game room, private words and guesses, both directions "
              "18KB BOARD, nearby/world markers, foreign JOIN/BOARD/SCREEN denied, both SCREEN owners, "
              "late and post-game snapshots, setVideo/play/pause/seek/remove, viewer denied, native move clears SCREEN and WSS, "
              "new grants, separate rosters and cross-map friend private emoji after rebind")


def isolated_bridge(root, release, pg_bin, legacy):
    """No operator DSN, existing PG data directory, or public listener is used."""
    import os
    import secrets
    import socket
    import sys
    from uuid import uuid4

    parent = (root / "target/tmp").resolve()
    if not parent.is_relative_to(root):
        raise ValueError("Expected a temporary directory in the local project")
    parent.mkdir(parents=True, exist_ok=True)
    # Windows initdb runs with a restricted token. Inherit the build folder's
    # ACL instead of tempfile's current-user-only directory permissions.
    stage = parent / ("watch-pg-" + uuid4().hex)
    stage.mkdir()
    data = stage / "db"
    env = dict(os.environ, PYTHONUTF8="1", PYTHONDONTWRITEBYTECODE="1", NO_PROXY="localhost,127.0.0.1",
               OFSF_TEST_LIBPQ=str(pg_bin / "libpq.dll"))
    env.pop("OFSF_DATABASE_URL", None)

    def pg(program, *args):
        subprocess.run([pg_bin / (program + ".exe"), "-D", data, *args], check=True, env=env,
                       timeout=90, stdout=subprocess.DEVNULL)

    try:
        with socket.socket() as listener:
            listener.bind(("127.0.0.1", 0))
            port = listener.getsockname()[1]
        password = secrets.token_hex(24)
        generated = stage / "bootstrap"
        generated.write_text(password + "\n", encoding="ascii")
        pg("initdb", "-U", "role_test", "--encoding=UTF8", "--locale=C", "--auth=scram-sha-256",
           "--pwfile", generated, "--no-sync")
        generated.unlink()
        pg("pg_ctl", "-l", stage / "pg.log", "-w", "-t", "30", "-o", f"-h 127.0.0.1 -p {port} -F", "start")
        dsn = f"postgresql://role_test:{password}@127.0.0.1:{port}/postgres"
        subprocess.run([sys.executable, "-B", root / "tests/rust_mod_bridge.py",
                        "--game-bin", release / "of-game-server.exe", "--mod-bin", release / "of-mod-service.exe",
                        "--legacy", legacy, "--tls", "--relay-ingress", release / "rebuild-mod-ingress.exe",
                        "--android-relay", "--pc-relay"], env=dict(env, OFSF_DATABASE_URL=dsn), check=True)
    finally:
        if (data / "postmaster.pid").exists():
            pg("pg_ctl", "-m", "fast", "-w", "stop")
        if stage.resolve() == stage and stage.parent == parent and stage.name.startswith("watch-pg-"):
            shutil.rmtree(stage)


if __name__ == "__main__":
    from argparse import ArgumentParser
    root = Path(__file__).resolve().parents[1]
    parser = ArgumentParser(description=__doc__)
    parser.add_argument("--isolated", action="store_true", required=True)
    parser.add_argument("--release", type=Path, default=root / "target/release")
    parser.add_argument("--pg-bin", type=Path, default=root / ".local/pg/bin")
    parser.add_argument("--legacy", type=Path, default=root.parent / "OverField-Server")
    args = parser.parse_args()
    isolated_bridge(root, args.release.resolve(strict=True), args.pg_bin.resolve(strict=True), args.legacy.resolve(strict=True))
