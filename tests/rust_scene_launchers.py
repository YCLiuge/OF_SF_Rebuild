"""Compare Windows PC loopback gateways on one isolated Rust realm.

The clients speak native protobuf. Missing the immediate ENTER during loading is
simulated by consuming it before the first valid movement, without spawning Unity.
Requires an isolated loopback OFSF_DATABASE_URL and local TapTap test resources.
Pass --launcher a portable ZIP with its .sha256, a portable folder or its EXE.
"""
from argparse import ArgumentParser
from contextlib import ExitStack, closing, contextmanager
import ctypes
from hashlib import file_digest
from itertools import count
import os
from pathlib import Path
import secrets
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory, TemporaryFile
from time import monotonic, sleep
from urllib.parse import urlsplit
from zipfile import ZipFile

from archive_roundtrip import ROOT, of_rebuild, test_ports
from rust_native_tls import serving
from rust_scene_federation import database, request


def unpack(archive, destination, prefixes):
    with archive.open("rb") as source:
        actual = file_digest(source, "sha256").hexdigest()
    assert actual == archive.with_suffix(".zip.sha256").read_text(encoding="utf-8-sig").split()[0]
    with ZipFile(archive) as package:
        for name in package.namelist():
            if name.startswith(prefixes):
                package.extract(name, destination)


def cpp_package(launcher, destination):
    path = launcher.resolve(strict=True)
    if path.suffix.lower() == ".zip":
        unpack(path, destination, ("OFLauncher.exe", "OverField-Server/", "stock-client/resources/"))
        return destination
    if path.is_file() and path.name.lower() == "oflauncher.exe":
        path = path.parent
    if not (path / "OverField-Server/of.py").is_file() or not (path / "stock-client/resources/index.json").is_file():
        raise ValueError("Select a complete portable launcher package")
    return path


def cpp_bridge(exe):
    # Load the released PE as data only. IDR_LEGACY_GATEWAY = RCDATA 104.
    api = ctypes.WinDLL("kernel32", use_last_error=True)
    ptr = ctypes.c_void_p
    api.LoadLibraryExW.argtypes = [ctypes.c_wchar_p, ptr, ctypes.c_uint]
    api.LoadLibraryExW.restype = ptr
    api.FindResourceW.argtypes = [ptr, ptr, ptr]
    api.FindResourceW.restype = ptr
    api.LoadResource.argtypes = [ptr, ptr]
    api.LoadResource.restype = ptr
    api.LockResource.argtypes = [ptr]
    api.LockResource.restype = ptr
    api.SizeofResource.argtypes = [ptr, ptr]
    api.FreeLibrary.argtypes = [ptr]
    image = api.LoadLibraryExW(str(exe), None, 2)
    if not image:
        raise ctypes.WinError(ctypes.get_last_error())
    try:
        handle = api.FindResourceW(image, 104, 10)
        assert handle
        size = api.SizeofResource(image, handle)
        assert size > 0
        raw = api.LockResource(api.LoadResource(image, handle))
        assert raw
        return ctypes.string_at(raw, size)
    finally:
        api.FreeLibrary(image)


def stage_assets(client, root):
    # r36 checks the length of every stock bundle before serving the dispatch.
    # Use read-only inputs from the installed game and put all mutable files,
    # including generated manifests, under the disposable fixture.
    package = Path("launcher_Data/StreamingAssets/yoo/DefaultPackage")
    cache = Path("launcher_Data/yoo/DefaultPackage")
    (root / package).mkdir(parents=True)
    shutil.copyfile(client / "version", root / "version")
    for path in (client / package).glob("PackageManifest_DefaultPackage*"):
        shutil.copyfile(path, root / package / path.name)
    for folder in (Path(".of-plaza-stock"), cache / "ManifestFiles"):
        shutil.copytree(client / folder, root / folder)
    for path in (client / package).glob("*.bundle"):
        (root / package / path.name).hardlink_to(path)
    for path in (client / cache / "CacheFiles").glob("*/*/__data"):
        destination = root / path.relative_to(client)
        destination.parent.mkdir(parents=True)
        destination.hardlink_to(path)


@contextmanager
def gateway(kit, root, ports, public, ca, cpp, client):
    http, game = ports
    root.mkdir()
    entry = root / "launcher.exe"
    entry.touch()
    (root / ".of-private-client.json").write_text("{}", encoding="ascii")
    tag = secrets.token_hex(16)
    env = {k: v for k, v in os.environ.items() if not k.upper().startswith(("OF_", "OFSF_", "PG"))}
    env.update(OF_BIND="127.0.0.1", OF_GAME_HOST="127.0.0.1", OF_HTTP_HOSTS="localhost,127.0.0.1",
               OF_GAME_PORT=str(game), OF_HTTP_PORT=str(http), OF_DISPATCH_URL=f"http://127.0.0.1:{http}",
               OF_NATIVE_SESSION=tag, OF_ACCOUNT_NATIVE="1", OF_REMOTE_ACCOUNT_NATIVE="1",
               OF_PLAYER_REALM_TLS=f"https://localhost:{public}", OF_PLAYER_REALM_CA=str(ca),
               OF_PRIVATE_CLIENT_EXE=str(entry))
    command = [kit / "runtime-win64/python.exe", "-B"]
    if cpp:
        script = root / "bridge.py"
        script.write_bytes(cpp_bridge(kit.parent / "OFLauncher.exe"))
        env.update(OF_LAUNCHER_ASSET_DIR=str(client.resolve()), OF_LAUNCHER_CHANNEL="taptap")
        command += ["-I", script, kit, root / "state", str(os.getpid()), root / "lease.json",
                    kit.parent / "stock-client/resources"]
    else:
        stage_assets(client, root)
        env["OF_CLIENT_ROOT"] = str(root)
        command += [kit / "of.py", "--state", root / "state", "start"]
    with TemporaryFile() as log:
        proc = subprocess.Popen(command, cwd=kit, env=env, stdin=subprocess.DEVNULL,
                                stdout=log, stderr=subprocess.STDOUT, creationflags=subprocess.CREATE_NO_WINDOW)
        try:
            deadline = monotonic() + 24
            while proc.poll() is None and monotonic() < deadline:
                try:
                    status, info = request(http, "GET", "/healthz")
                    if status == 200 and info.get("nativeSession") == tag:
                        break
                except OSError:
                    pass
                sleep(.1)
            else:
                log.seek(0)
                raise RuntimeError(f"{root.name} failed to start: " + log.read().decode(errors="replace")[-1100:])
            yield http, game
        finally:
            if proc.poll() is None:
                proc.terminate()
            proc.wait(10)


def run(args):
    assert urlsplit(os.environ["OFSF_DATABASE_URL"]).hostname == "127.0.0.1"
    of_rebuild.load_legacy(args.legacy)
    sys.path.insert(0, str(args.legacy / "tests"))
    from test_game_realm import encode, join_after_intro, login, MsgId, next_msg, pb, receive
    from test_native_player_gateway import certificates

    serial = count(200)

    def send(stream, name, **fields):
        packet = next(serial)
        body = getattr(pb, name + "Req")(**fields)
        stream.sendall(encode(getattr(MsgId, name + "Req"), body.SerializeToString(), packet))
        return packet

    def fence(stream):
        ticket = send(stream, "PlayerPing")
        frames = []
        for _ in range(300):
            head, body = receive(stream)
            if head.msg_id == MsgId.PlayerPingRsp and head.packet_id == ticket:
                return frames
            if head.msg_id == MsgId.ServerSceneSyncDataNotice:
                for row in pb.ServerSceneSyncDataNotice.FromString(body).data:
                    for action in row.server_data:
                        if action.action_type in (pb.SceneActionType_ENTER, pb.SceneActionType_LEAVE):
                            if action.action_type == pb.SceneActionType_ENTER:
                                assert action.player.player_id == row.player_id and action.player.team.char1.char_id
                            frames.append((row.player_id, action.action_type))
            if head.msg_id == MsgId.PlayerSceneSyncDataNotice:
                for row in pb.PlayerSceneSyncDataNotice.FromString(body).data:
                    frames.append((row.player_id, "move"))
        raise AssertionError("No heartbeat reply")

    def change(stream, target):
        send(stream, "ChangeSceneChannel", scene_id=9999, channel_label=target)
        assert next_msg(stream, MsgId.ChangeSceneChannelRsp, pb.ChangeSceneChannelRsp).status == 1
        scene = next_msg(stream, MsgId.SceneDataNotice, pb.SceneDataNotice).data
        assert (scene.scene_id, scene.channel_id) == (9999, target)
        return {p.player_id for p in scene.players}

    def move(stream, leader):
        actor = pb.CharacterRecorderData(char_id=leader, pos=pb.Vector3(x=2415, y=-1, z=959))
        send(stream, "PlayerSceneRecord", data=pb.PlayerRecorderData(char_recorder_data_lst=[actor]))

    with ExitStack() as stack:
        (ROOT / "target/tmp").mkdir(parents=True, exist_ok=True)
        root = Path(stack.enter_context(TemporaryDirectory(prefix="scene-", dir=ROOT / "target/tmp")))
        certs = certificates(root)
        assert certs, "OpenSSL required"
        cpp = cpp_package(args.launcher, root / "cpp")
        unpack(args.r36, root / "r36", ("OverField-Server/",))
        ports = test_ports(10)
        game, http, public, manager = ports[:4]
        dsn, _ = stack.enter_context(database())
        stack.enter_context(serving(args, dsn, certs, (game, http, public, manager), False, secrets.token_hex(24)))
        def prepare(name, selected):
            modern = name != "r36"
            kit = (cpp if modern else root / "r36") / "OverField-Server"
            client = args.assets if modern else args.r36_assets
            dispatch, port = stack.enter_context(gateway(kit, root / (name + "-run"), selected,
                                                         public, certs / "ca.pem", modern, client))
            status, region = request(dispatch, "POST", "/dispatch/region_info", {})
            assert status == 200 and region["gate_tcp_port"] == port
            status, update = request(dispatch, "POST", "/dispatch/client_hot_update", {})
            assert status == 200 and update["currentVersion"] == region["currentVersion"]
            version = update["currentVersion"].split("_")[-1]
            if modern:
                assert version == update["ofLauncherPatch"]
            status, account = request(http, "POST", "/local/v1/accounts/register",
                                      dict(username="scene-" + name, nickname="场景" + name, password=secrets.token_hex(20)))
            assert status == 201, (name, status, account.get("error"))
            return dispatch, port, version, account

        # Complete both packages' cold resource validation before timing any
        # scene loads. A slow disk must not trigger the idle heartbeat retry.
        clients = {name: prepare(name, ports[i:i+2]) for i, name in ((4, "cpp"), (6, "r36"), (8, "cpp2"))}

        def enter(name):
            dispatch, port, version, account = clients[name]
            slot = account["slot"]
            status, receipt = request(dispatch, "POST", "/local/v1/accounts/prepare",
                                      dict(slot=slot, ticket=account["ticket"]))
            assert status == 200 and receipt["ok"], (name, status, receipt.get("error"))
            stream, _, uid = login(port, receipt["pending"], sdk_uid=slot, resource_version=version)
            stack.enter_context(closing(stream))
            main, notice = join_after_intro(stream)
            assert notice.data.scene_id == 9999 and main.player_id == uid
            found = {p.player_id for p in notice.data.players}
            if notice.data.channel_id != 1:
                found = change(stream, 1)
            print(name, version, "scene=9999 channel=1 players=", len(found), flush=True)
            return stream, uid, main.team.char1, found

        print("Launcher", args.launcher, flush=True)
        a, aid, alead, initial = enter("cpp")
        assert initial == {aid}
        fence(a)
        b, bid, blead, late = enter("r36")
        assert late == {aid, bid}
        enter_a = (aid, pb.SceneActionType_ENTER)
        enter_b = (bid, pb.SceneActionType_ENTER)
        assert enter_a in fence(b)

        def loading(observer, uid, leader, other, changes):
            # Drain the live notifications as though Unity discarded them while loading.
            assert fence(observer) == changes
            move(observer, leader)
            frames = fence(observer)
            assert (uid, "move") in frames and (uid, "move") in fence(other)
            assert [event for event in frames if event[0] != uid] == ([] if args.baseline else changes), frames
            move(observer, leader)
            assert fence(observer) == [(uid, "move")]
            assert (uid, "move") in fence(other)

        loading(a, aid, alead, b, [enter_b])
        assert change(b, 1) == {aid, bid}
        fence(b)
        assert change(a, 2) == {aid}
        assert change(a, 1) == {aid, bid}
        assert enter_b in fence(a)
        loading(b, bid, blead, a, [(aid, pb.SceneActionType_LEAVE), enter_a])

        # Repeat with two copies of the same C++ release. The r36 client is
        # now in another physical channel and must receive neither join nor motion.
        assert change(b, 2) == {bid}
        assert change(a, 1) == {aid}
        fence(a)
        fence(b)
        c, cid, _, snapshot = enter("cpp2")
        assert snapshot == {aid, cid} and enter_a in fence(c)
        loading(a, aid, alead, c, [(cid, pb.SceneActionType_ENTER)])
        assert not fence(b)
        print("REPRO missing loading deltas" if args.baseline else "PASS loading deltas recovered",
              "C++ / r36 and C++ / C++ over TLS, same UID reentry, channel isolation")


if __name__ == "__main__":
    parser = ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--legacy", type=Path, required=True)
    parser.add_argument("--baseline", action="store_true")
    parser.add_argument("--launcher", "--cpp", type=Path, required=True)
    parser.add_argument("--r36", type=Path, required=True, help="r36 ZIP with its .sha256")
    parser.add_argument("--assets", type=Path, required=True, help="C++ client resource directory")
    parser.add_argument("--r36-assets", type=Path, required=True, help="r36 client resource directory")
    parser.set_defaults(manager=False, package=None, workers=2)
    options = parser.parse_args()
    options.binary = options.binary.resolve()
    options.legacy = options.legacy.resolve()
    run(options)
