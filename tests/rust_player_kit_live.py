"""Child of rust_native_management. Each published player runtime gets its own import state."""
import json
from pathlib import Path
import secrets
import sys
from zipfile import ZipFile


def cpp_launcher(exe,legacy,temp,certs,public,tls,http):
    from hashlib import sha256
    import os, ssl, subprocess
    from uuid import uuid4
    from rust_native_tls import http_json
    sys.path.insert(0,str(exe.parents[2]/"tests"))
    from home_ui import put, text, user, wait, window_for
    account = dict(username="launcher_fixture",password="a synthetic test credential")
    with tls.open(http) as channel:
        code, _ = http_json(channel,"POST","/local/v1/accounts/register",dict(account,nickname="CxxProbe"))
    assert code == 201
    pem = (certs/"server.pem").read_text()
    fingerprint = sha256(ssl.PEM_cert_to_DER_cert(pem)).hexdigest()
    invite = f"https://localhost:{public}#ofsf={fingerprint}"
    state = temp/"cpp-ui"
    state.mkdir()
    receipt = state/"entered.json"
    instance = dict(id=str(uuid4()),name="Realm compatibility",mode="ofsf",realm=invite,
        entry=str(legacy/"runtime-win64/python.exe"),workingDirectory=str(state),
        arguments=["-B",str(Path(__file__).resolve()),"--cpp-scene",str(legacy),str(certs/"ca.pem"),str(public),str(receipt)])
    (state/"instances.json").write_text(json.dumps({"schemaVersion":1,"selected":instance["id"],"instances":[instance]}))
    env = {k:v for k,v in os.environ.items() if k not in ("OFSF_DATABASE_URL","OFSF_OPERATOR_DATABASE_URL","OF_ADMIN_TOKEN")}
    startup = subprocess.STARTUPINFO()
    startup.dwFlags |= subprocess.STARTF_USESHOWWINDOW
    startup.wShowWindow = 0
    proc = subprocess.Popen([str(exe),"--state-dir",str(state)],startupinfo=startup,env=env)
    try:
        home = wait(lambda: window_for(proc.pid,"开放空间 · OF Launcher"),"C++ home did not open")
        field = lambda i:user.GetDlgItem(home,i)
        wait(lambda:user.IsWindowEnabled(field(1)),"C++ client discovery did not complete")
        put(field(203),invite)
        put(field(400),account["username"])
        put(field(401),account["password"])
        user.PostMessageW(home,0x111,1,field(1))
        try:
            profile = wait(lambda:window_for(proc.pid,"首次角色资料") or receipt.is_file(),
                           "C++ first-character confirmation missing",timeout=20)
            if profile is not True:
                put(user.GetDlgItem(profile,404),"CxxProbe")
                put(user.GetDlgItem(profile,405),"2001-01-15")
                user.PostMessageW(profile,0x111,1,user.GetDlgItem(profile,1))
            wait(receipt.is_file,"C++ child did not enter scene",timeout=35)
        except AssertionError:
            raise AssertionError("C++ launch status: "+text(field(219))) from None
        assert json.loads(receipt.read_bytes())["entered"]
    finally:
        if proc.poll() is None:
            if "home" in locals():
                user.PostMessageW(home,0x10,0,0)
            try: proc.wait(timeout=3)
            except subprocess.TimeoutExpired:
                proc.terminate()
                proc.wait(timeout=5)
    print("PASS released C++ 0.7.9 EXE authenticates, issues game ticket and launches a child that joins the native TLS scene")


def cpp_scene():
    import os, socket, ssl
    from hashlib import sha256
    legacy,ca,public,receipt = sys.argv[2:]
    root = Path(legacy)
    sys.path[:0] = [str(root/"app"),str(root/"app/upstream"),str(root/"vendor/common"),str(root/"vendor/win64"),str(root/"tests")]
    from test_game_realm import MsgId,encode,join,next_msg,pb
    with socket.create_connection(("localhost",int(public)),timeout=12) as sock:
        with ssl.create_default_context(cafile=ca).wrap_socket(sock,server_hostname="localhost") as channel:
            assert sha256(channel.getpeercert(True)).hexdigest()==os.environ["OF_SF_CERT_SHA256"]
            channel.sendall(b"OF-SF/1 GAME\n")
            verify = pb.VerifyLoginTokenReq(sdk_uid=os.environ["OF_SF_SLOT"],login_token=os.environ["OF_SF_TICKET"])
            channel.sendall(encode(MsgId.VerifyLoginTokenReq,verify.SerializeToString(),1))
            assert next_msg(channel,MsgId.VerifyLoginTokenRsp,pb.VerifyLoginTokenRsp).status==1
            req=pb.PlayerLoginReq(client_version="cpp-0.7.9",resource_version="unrestricted.mods")
            channel.sendall(encode(MsgId.PlayerLoginReq,req.SerializeToString(),2))
            assert next_msg(channel,MsgId.PlayerLoginRsp,pb.PlayerLoginRsp).status==1
            main, scene=join(channel)
            assert main.scene_id==scene.data.scene_id
    Path(receipt).write_text(json.dumps({"entered":True,"scene":main.scene_id}))


def run():
    kit, legacy, temp, ca = map(Path, sys.argv[1:5])
    public, http, game, upgraded = map(int, sys.argv[5:])
    work = temp / ("feature-kit-" + str(upgraded))
    work.mkdir()
    with ZipFile(kit) as archive:
        for name in archive.namelist():
            if name.startswith(("OverField-Server/app/", "OverField-Server/resources/data/")) and name.endswith((".py", ".json")):
                archive.extract(name, work)
    app = work/"OverField-Server/app"
    sys.path[:0] = [str(app), str(app/"upstream"), str(legacy/"vendor/common"), str(legacy/"vendor/win64"), str(legacy/"tests")]
    from local_game_service import MsgId, pb
    from local_game_wire import receive, encode
    from local_identity import LocalIdentity
    from player_tls_channels import PlayerTlsChannels
    from realm_maintenance import SelectedFeed
    from remote_password import RemotePassword
    from rust_native_tls import http_json
    from test_game_realm import join
    channels = PlayerTlsChannels(f"https://localhost:{public}", str(ca), account_port=http, game_port=game)
    remote = RemotePassword(LocalIdentity(work/"player.sqlite3"), channels, http, game)
    feed = SelectedFeed(remote)
    assert feed.resource_release() == "auto" and feed.resource_settings()[0] == "auto"
    if upgraded:
        from art_bundle import validate
        from hashlib import sha256
        from realm_resource_versions import remote_read
        from realm_feature_assets import inventory
        doc = json.loads(remote_read(remote,"/private/resource-plan",32768,headers={"X-OF-Resource-Plan":"plaza"}))
        pointer = doc["feature_assets"]
        content = remote_read(remote,pointer["url"],65536)
        assert sha256(content).hexdigest() == pointer["revision"]
        packs = json.loads(content)["packs"]
        assert set(inventory()) == {p["id"] for p in packs}
        for group in packs:
            for f in group["files"]:
                body = remote_read(remote,f["url"],f["size"])
                assert sha256(body).hexdigest() == f["sha256"]
                validate(body,f["name"],f["unity_crc"])
    with channels.open(http) as channel:
        status, account = http_json(channel,"POST","/local/v1/accounts/register",dict(
            username="kit-" + str(upgraded), nickname="Kit" + str(upgraded), password=secrets.token_urlsafe(20)))
    assert status == 201
    with remote.connect(remote.reserve(account["slot"],account["ticket"])) as client:
        screen = pb.PlayerLoginReq(client_version="custom.client",resource_version="unrestricted.mods")
        client.stream.sendall(encode(MsgId.PlayerLoginReq,screen.SerializeToString(),2))
        head, raw = receive(client.stream)
        assert head.msg_id == MsgId.PlayerLoginRsp and pb.PlayerLoginRsp.FromString(raw).status == 1
        main, scene = join(client.stream)
        assert main.scene_id == scene.data.scene_id and main.characters
    print("PASS released " + ("feature r36 verifies all native TLS assets and joins scene" if upgraded else "original r36 reads extended plan and joins scene"))


if __name__ == "__main__":
    if sys.argv[1] == "--cpp-scene":
        cpp_scene()
    else:
        run()
