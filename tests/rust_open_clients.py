"""Exercise two independent client distributions against the same public TLS entry."""
import hashlib
import json
import secrets


def verify_open_clients(account, launcher, tls, game):
    from local_game_service import MsgId, pb
    from local_game_wire import encode, receive
    from test_game_archive import get, put
    from test_game_realm import join

    # Unknown extension field 100 carries a normal length-delimited mod manifest.
    # Tags for build/resource version come from the original client descriptor.
    digest=hashlib.sha256(b"modified disposable client").hexdigest()
    manifest=json.dumps({"package_sha256":digest,"mods":["community.unlisted.ui","custom.maps"]}).encode()
    custom=b"\xa2\x06\x80\x20"+manifest.ljust(4096,b" ")
    variants=[
        ("custom",{"client_version":"改版.42."*40,"resource_version":"custom.unsynced.pack",
                   "version_number":"99999-community-build"},custom,
         {"client_version":"community-client","build":"unpublished","package_sha256":digest,
          "client_mods":["community.unlisted.ui","custom.maps"]}),
        ("minimal",{},b"",{}),
    ]
    def enter(stream,grant,continued,fields,extension):
        token=pb.VerifyLoginTokenReq(login_token=grant.ticket).SerializeToString()
        stream.sendall(encode(MsgId.VerifyLoginTokenReq,token+extension,1))
        header,data=receive(stream)
        assert (header.msg_id,header.packet_id)==(MsgId.VerifyLoginTokenRsp,1)
        auth=pb.VerifyLoginTokenRsp.FromString(data)
        assert auth.status==pb.StatusCode_OK and auth.sdk_uid==grant.slot
        login=pb.PlayerLoginReq(is_reconnect=continued,**fields).SerializeToString()
        stream.sendall(encode(MsgId.PlayerLoginReq,login+extension,2))
        header,data=receive(stream)
        assert (header.msg_id,header.packet_id)==(MsgId.PlayerLoginRsp,2)
        assert pb.PlayerLoginRsp.FromString(data).status==pb.StatusCode_OK
        main,scene=join(stream)
        assert main.player_id==auth.user_id and main.scene_id==scene.data.scene_id and main.scene_id>0
        return main.player_id,main.scene_id

    for label,fields,extension,metadata in variants:
        username="open-client-"+label
        password=secrets.token_urlsafe(24)
        status,created=account("register",{"username":username,"nickname":"Open"+label,"password":password,**metadata})
        assert status==201,(label,status)
        status,logged=account("login",{"username":username,"password":password,**metadata})
        assert status==200 and logged["slot"]==created["slot"]
        prepared=launcher.prepare(logged["slot"],logged["ticket"])
        grant=launcher.activate(prepared)
        key="community.unlisted.open-client."+label
        value="本地模组\x00原始数据\n"+digest
        with tls.open(game) as stream:
            owner=enter(stream,grant,False,fields,extension)
            # A client-only mod may emit an undeclared optional message. The next
            # normal game request must still work on this same authenticated stream.
            stream.sendall(encode(99000123,b"\x00mod\xff"+bytes(range(64)),28))
            assert put(stream,key,value).status==pb.StatusCode_OK and get(stream,key).value==value
        # Close the live transport without logging out. Resume requires a fresh
        # ticket from the ACCOUNT route before opening the second GAME stream.
        renewed=launcher.resume(grant)
        assert renewed.ticket!=grant.ticket
        with tls.open(game) as stream:
            assert enter(stream,renewed,True,fields,extension)==owner
            assert get(stream,key).value==value
            stream.sendall(encode(MsgId.PlayerOfflineReq,pb.PlayerOfflineReq().SerializeToString(),3))
            header,data=receive(stream)
            assert (header.msg_id,header.packet_id)==(MsgId.PlayerOfflineRsp,3)
            assert pb.PlayerOfflineRsp.FromString(data).status==pb.StatusCode_OK
    print("PASS 2 TLS registrations/password logins, 4 game ticket verifications/logins/scene joins, 2 transport-loss resumes, custom and absent build/version/manifest, persisted mod values")
