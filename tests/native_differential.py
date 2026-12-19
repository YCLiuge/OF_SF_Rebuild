"""Run identical original-client requests against a clean legacy realm and Rust."""
from contextlib import closing
import secrets


def compare(native, legacy, state):
    from local_game_service import LocalGameService
    from local_identity import LocalIdentity
    import realm_accounts
    from test_game_realm import login,join,encode,receive,MsgId,pb

    def exchange(sock,name,fields,pid):
        request=getattr(pb,name+"Req")(**fields)
        sock.sendall(encode(getattr(MsgId,name+"Req"),request.SerializeToString(),pid))
        expected=getattr(MsgId,name+"Rsp")
        for _ in range(500):
            h,b=receive(sock)
            if (h.msg_id,h.packet_id)==(expected,pid):
                return getattr(pb,name+"Rsp").FromString(b)
        raise AssertionError(f"no {name} response")

    state.mkdir()
    identity=LocalIdentity(state/"identity.sqlite3")
    server=LocalGameService(identity,state,legacy/"resources",port=0)
    server.start()
    try:
        account=realm_accounts.register(identity,{"username":"native-parity","nickname":"协议对照","password":secrets.token_urlsafe(24)},False)
        stream,_,_=login(server.port,account["ticket"])
        with closing(stream):
            join(stream)
            actions=[
                ("PlayerEnergyInfo",{}),("PlayerEnergyBuy",{}),("PlayerVitality",{}),("PlayerVitalityBuy",{}),
                ("BuyGameCoin",{}),("BuyGameCoin",{"buy_count":3}),
                ("SetArchiveInfo",{"key":"mod\x00绘图","value":"A\x00中"}),
                ("GetArchiveInfo",{"key":"mod\x00绘图"}),("GetArchiveInfo",{"key":"unseen.foreign.key"}),
                ("SetArchiveInfo",{"key":"BeginnerGuideKey","value":"1,2"}),
                ("SetArchiveInfo",{"key":"BeginnerGuideKey","value":"2,3"}),
                ("GetArchiveInfo",{"key":"BeginnerGuideKey"}),
                ("UpdateTeam",{"char1":101002,"char2":101001}),
                ("CharacterGatherWeaponUpdate",{"character_id":101001,"weapon_id":2}),
                ("CharacterGatherWeaponUpdate",{"character_id":101001,"weapon_id":0}),
                ("LockEquip",{"instance_id":1,"equip_type":0}),("LockEquip",{"instance_id":1,"equip_type":0}),
                ("PosterIllustrationList",{}),
                ("DailyTaskExchange",{}),("DailyTaskExchange",{"exchange_all":True}),("DailyTaskExchange",{}),
                ("Friend",{"type":2}),
            ]
            for index,(name,fields) in enumerate(actions,8100):
                actual=exchange(native,name,fields,index)
                original=exchange(stream,name,fields,index)
                assert actual==original, f"{name} differs for {fields}: original={str(original)[:750]} rust={str(actual)[:750]}"
            print(f"PASS {len(actions)} original/Rust request pairs, including complete reply fields")
    finally:
        server.stop()
