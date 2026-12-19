"""Compare personal backup admission and actual restored gameplay with the original launcher protocol."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from copy import deepcopy
import json
from http.client import HTTPConnection
from pathlib import Path
from tempfile import TemporaryDirectory
from time import monotonic,sleep


def verify(port,game,sql,serving,legacy):
    from save_import_data import project
    from test_native_save_import import synthetic,world
    from test_game_realm import MsgId,encode,login,join,next_msg,pb
    from test_native_gacha import call
    data=project(synthetic());data["identity"]["public_label"]=data["identity"].pop("uid")
    from rust_personal_assets import enrich,verify_rows,verify_undone,verify_character_grant
    enrich(data)
    data["profile_birthday"]={"date":"2001-1-2","hidden":True}
    data["profile_sign"]={"text":"原版签名","hidden":False}
    label=data["identity"]["public_label"]
    def post(server,action,v=None,raw=None):
        with closing(HTTPConnection("127.0.0.1",server,timeout=90)) as conn:
            conn.request("POST","/local/v1/accounts/"+action,raw if raw is not None else json.dumps(v).encode(),{"Content-Type":"application/json"})
            r=conn.getresponse();return r.status,json.loads(r.read())
    def credentials(i):return {"username":"personal_import_"+str(i),"password":"personal-test-xxyy","nickname":"新区账户"+str(i)}
    with TemporaryDirectory() as old:
        with world(Path(old),legacy/"resources") as (old_port,old_game):
            status,reg=post(old_port,"register",credentials(0));assert status==201
            _,original=post(old_port,"import-preview",{"import_ticket":reg["import_ticket"],"data":data})
            assert original.get("eligible"),original
            status,ap=post(old_port,"import-apply",{"import_ticket":reg["import_ticket"],"preview_id":original["preview_id"]});assert status==200,ap
            original_counts,expected_identity=original["counts"],original["identity"]
            sock,_,_=login(old_game.port,reg["ticket"])
            with closing(sock): old_main,_=join(sock)
            original_roster={c.character_id for c in old_main.characters}
    with serving():
        register=lambda i:post(port,"register",credentials(i))[1]
        a,b=map(register,[0,1]);auth={"import_ticket":a["import_ticket"]};other={"import_ticket":b["import_ticket"]}
        def check(action,body,code=200):
            got,v=post(port,action,body);assert got==code,(action,code,got,v);return v
        assert a["import_expires_in"]==600 and a["import_ticket"]!=a["ticket"]
        check("import-preview",{"import_ticket":a["ticket"],"data":data},401)
        check("import-preview",{**auth,"data":{**data,"gm":999}},400)
        check("import-preview",{**auth,"data":{**data,"stacks":[[1,True]]}},400)
        check("import-preview",{**auth,"data":data,"slot":b["slot"]},400)
        old=check("import-preview",{**auth,"data":data})["preview_id"]
        preview=check("import-preview",{**auth,"data":data})
        assert preview["eligible"] and preview["identity"]==expected_identity,preview
        assert preview["counts"]==original_counts,(preview["counts"],original_counts)
        check("import-apply",{**auth,"preview_id":old},409)
        key={"preview_id":preview["preview_id"]};check("import-apply",{**other,**key},409)
        competing=check("import-preview",{**other,"data":data})
        contenders=[{**auth,**key},{**other,"preview_id":competing["preview_id"]}]
        with ThreadPoolExecutor(2) as threads:results=list(threads.map(lambda payload:post(port,"import-apply",payload),contenders))
        assert sorted(code for code,_ in results)==[200,409],results
        win=next(i for i,(code,_) in enumerate(results) if code==200)
        owner=(a,b)[win];winner={"import_ticket":owner["import_ticket"]};applied=contenders[win]
        first=results[win][1];assert check("import-apply",applied)==first
        uid=int(sql(f"SELECT uid FROM of_native_players WHERE slot='{owner['slot']}'")[0])
        delta=int(sql(f"SELECT count(*) FROM of_native_import_delta WHERE uid={uid}")[0]);assert delta>1
        verify_rows(sql,uid)
        sql(f"UPDATE of_native_players SET level=99 WHERE uid={uid}")
        assert check("import-undo",winner,409)["error"]=="import_progress_changed"
        sql(f"UPDATE of_native_players SET level=20 WHERE uid={uid}")
        assert check("import-undo",winner)==check("import-undo",winner)
        verify_undone(sql,uid)
        assert sql(f"SELECT level||':'||name FROM of_native_players WHERE uid={uid}")==["10:"+credentials(win)["nickname"]]
        assert not sql(f"SELECT id FROM of_native_import_previews WHERE uid={uid}")
        # Exercise a cross-discipline save only after the unmodified old/new parity and undo checks.
        imported_weapon = next(row for row in data["gear"] if row[:2] == [1, 1101104])
        imported_weapon[1] = 1302103
        fresh=check("import-preview",{**winner,"data":data});apply={**winner,"preview_id":fresh["preview_id"]}
        assert check("import-apply",apply)["identity"]["uid"]==label
    with serving():
        owner=check("login",credentials(win));auth={"import_ticket":owner["import_ticket"]}
        assert check("import-apply",{**auth,"preview_id":fresh["preview_id"]})["identity"]["uid"]==label
        grant=check("launch",{"ticket":owner["ticket"],"slot":owner["slot"]})
        sock,_,_=login(game,grant["ticket"])
        with closing(sock):
            main,_=join(sock);assert main.player_label==label and main.level==20 and main.exp==322 and main.world_level==2,main
            verify_rows(sql,uid,main)
            pet_id=main.pet_instance_id
            nickname="OFP_雪团"
            request=pb.PetRenameReq(pet_instance_id=pet_id,name=nickname)
            sock.sendall(encode(MsgId.PetRenameReq,request.SerializeToString(),8180))
            renamed=next_msg(sock,MsgId.PetRenameRsp,pb.PetRenameRsp)
            assert (renamed.status,renamed.pet_instance_id,renamed.name)==(1,pet_id,nickname),renamed
            assert main.birthday=="2001-01-02" and main.is_hide_birthday and main.sign=="原版签名"
            assert {c.character_id for c in main.characters}==original_roster,(sorted(c.character_id for c in main.characters),sorted(original_roster))
            verify_character_grant(sock,sql,uid,call,main)
            assert main.team.char1==101001
            hero=next(h for h in main.characters if h.character_id==101001);assert (hero.level,hero.max_level,hero.exp,hero.star)==(17,20,21,1)
            equipped = hero.equipment_presets[hero.in_use_equipment_preset_index].weapon
            bow = next(w for w in call(sock, "GetWeapon", 8190).weapons if w.instance_id == equipped)
            assert (bow.weapon_id, bow.wearer_id, bow.level, bow.star) == (1302103, 101001, 11, 2), bow
            assert not check("import-preview",{**auth,"data":data})["eligible"]
            check("import-undo",auth,409)
            assert call(sock,"PlayerPing",811).status==1
        until=monotonic()+10
        while check("import-undo",auth,409).get("error")!="import_progress_changed":
            assert monotonic()<until;sleep(.05)
        assert sql(f"SELECT state||':'||sealed FROM of_native_personal_receipts WHERE uid={uid}")==["applied:true"]
        assert sql(f"SELECT count(*) FROM of_native_import_delta WHERE uid={uid}")==["0"]
        returning=check("login",credentials(win))
        ticket=check("launch",{"ticket":returning["ticket"],"slot":returning["slot"]})["ticket"]
        sock,_,_=login(game,ticket)
        with closing(sock):
            main,_=join(sock)
            assert main.pet_instance_id==pet_id
            pets=call(sock,"GetPet",8181,start_index=0,end_index=100)
            assert any(pet.instance_id==pet_id and pet.name==nickname for pet in pets.pets)
        changed=check("change-password",{**credentials(win),"new_password":"changed-personal-password"})
        assert changed["changed"]
        check("import-undo",auth,401)
        preview_limit = 8 * 1024 * 1024
        assert post(port,"import-preview",raw=b"x"*preview_limit)[0]==400
        assert post(port,"import-preview",raw=b"x"*(preview_limit+1))[0]==413
        assert post(port,"import-apply",raw=b"x"*2049)[0]==413
    print("PASS original launcher projection, competing identities, exact rollback, replay, restart, imported pet rename and fresh login, sealing and password revocation")
