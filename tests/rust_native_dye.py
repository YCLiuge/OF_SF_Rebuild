"""Stock Unity swatches, fixed, customized and guaranteed dye plus positive medal grants."""
from rust_native_tls import connection


def exercise(legacy,peer,dsn,pb,connect):
    from private_dye_palette import colors
    from test_native_gacha import call
    from utils.pb_create import make_item
    from proto import net_pb2
    assert pb is net_pb2
    uid=peer.player_id;clothes=4011023
    with connection(dsn) as query:
        def set_balance(item,quantity):
            # Use the original BaseItem wire shape even for a stack that reaches zero.
            m=pb.ItemDetail(main_item=pb.ItemInfo(item_id=item,base_item=pb.BaseItem(item_id=item,num=quantity)))
            query(f"INSERT INTO of_native_econ_items VALUES({uid},false,{item},decode('{m.SerializeToString().hex()}','hex')) ON CONFLICT(uid,instance,item_key) DO UPDATE SET payload=excluded.payload")
        def request(name,num,**fields):
            return call(peer.stream,name,num,outfit_id=clothes,**fields)
        def amount(item):
            raw=query(f"SELECT encode(payload,'hex') FROM of_native_econ_inventory WHERE uid={uid} AND item_key={item} AND NOT instance")
            return pb.ItemDetail.FromString(bytes.fromhex(raw[0])).main_item.base_item.num if raw else 0
        # The service supports original outfits imported from older restores in which the starter piece is absent.
        native=pb.ItemDetail(main_item=pb.ItemInfo(item_id=clothes,item_tag=21,outfit=pb.Outfit(outfit_id=clothes,dye_schemes=[pb.OutfitDyeScheme(is_un_lock=True)])))
        query(f"INSERT INTO of_native_econ_items VALUES({uid},false,{clothes},decode('{native.SerializeToString().hex()}','hex')) ON CONFLICT(uid,instance,item_key) DO UPDATE SET payload=excluded.payload")
        for item,n in [(401,3),(404,1),(102,100),(108,100)]:set_balance(item,n)
        channel=pb.CommonParam(param_type=pb.COMMON_PARAM_TYPE_INT,int_value=2)
        original_channel=call(peer.stream,"GenericGameA",201,generic_msg_id=8)
        assert original_channel.status==1 and original_channel.generic_msg_id==8
        assert list(original_channel.params)==[pb.CommonParam(param_type=pb.COMMON_PARAM_TYPE_INT)]
        rejected=call(peer.stream,"GenericGameA",202,generic_msg_id=9)
        assert rejected.status==pb.StatusCode_BAD_REQ and rejected.generic_msg_id==9
        updated=call(peer.stream,"GenericGameA",203,generic_msg_id=9,params=[channel])
        assert updated.status==1 and updated.generic_msg_id==9 and list(updated.params)==[channel]
        a=request("OutfitDyeUnlockIndex",10,index=1)
        assert a.status==1 and request("OutfitDyeUnlockIndex",10,index=1)==a
        assert request("OutfitDyeUnlockIndex",11,index=1).status==1405
        assert request("OutfitDyeUnlockIndex",12,index=2).status==13
        assert request("OutfitColorantSelect",14,colorant_item_id=99999).status==12
        assert request("OutfitColorantSelect",15,colorant_item_id=404).status==1
        assert request("OutfitRandomColor",16,uvy=.25).status==1400
        # Region IDs are independent of the 1-based preferred swatch index.
        params=dict(pos=5,scheme_index=1,add_rate_color_index=1,uvy=.5)
        invalid=(dict(pos=64),dict(pos=0xffffffff),dict(pos=5,add_rate_color_index=6))
        for seq,bad in enumerate(invalid,210):
            assert request("OutfitDye",seq,**bad).status==pb.StatusCode_BAD_REQ
        assert amount(404)==1
        fixed=request("OutfitDye",17,**params)
        assert fixed.status==1 and fixed.pos_color==pb.PosColor(pos=5,red=255,green=135,blue=182),fixed
        assert request("OutfitDye",17,**params)==fixed
        assert (amount(404),amount(102))==(0,0)
        other,_=connect(True,"dye-witness")
        assert call(other.stream,"GenericGameA",201,generic_msg_id=8)==original_channel
        assert call(other.stream,"OutFitDyeSave",18,outfit_id=clothes,pos=5,scheme_index=1,is_save_dye_result=True).status!=1
        peer.stream.close();peer,main=connect(False)
        stored=call(peer.stream,"GenericGameA",201,generic_msg_id=8)
        assert stored.status==1 and list(stored.params)==[channel]
        assert main.un_save_outfit_dye_scheme.pos==5 and main.un_save_outfit_dye_scheme.color==fixed.pos_color
        assert request("OutFitDyeSave",213,pos=6,scheme_index=1,is_save_dye_result=True).status==1404
        saved=request("OutFitDyeSave",18,pos=5,scheme_index=1,is_save_dye_result=True)
        assert saved.status==1 and saved.pos_color==fixed.pos_color and len(saved.items)==1
        assert list(saved.items[0].main_item.outfit.dye_schemes[1].colors)==[fixed.pos_color]
        assert request("OutFitDyeSave",18,pos=5,scheme_index=1,is_save_dye_result=True)==saved
        assert request("OutFitDyeSave",19,pos=5,scheme_index=1,is_save_dye_result=True).status==1404
        sel=request("OutfitColorantSelect",20,colorant_item_id=401)
        assert sel.status==1 and len(sel.param.params)==64 and request("OutfitColorantSelect",21,colorant_item_id=401).param==sel.param
        rgb=colors(legacy/"resources/swirlnoisetexture",sel.param,.5)
        key=pb.CommonParam(int_value=clothes,param_type=1)
        assert call(peer.stream,"GenericGameA",22,generic_msg_id=5,params=[key]).status==1 and amount(108)==0
        sample=request("OutfitRandomColor",23,uvy=.5).pos_color
        assert (sample.red,sample.green,sample.blue) in rgb
        assert request("OutfitRandomColor",24,uvy=float("nan")).status==3
        custom=pb.PosColor(red=12,green=15,blue=18)
        assert request("OutfitDye",25,specify_color=custom).status==13 and amount(401)==3
        query(f"UPDATE of_native_players SET dye_misses=5 WHERE uid={uid}")
        params.update(pos=6,add_rate_color_index=5)
        guaranteed=request("OutfitDye",26,**params)
        assert guaranteed.status==1 and guaranteed.total_guarantee_dye_num==0
        v=guaranteed.pos_color;assert v.pos==6 and (v.red,v.green,v.blue)==rgb[4]
        assert request("OutFitDyeSave",27,pos=6,scheme_index=1,is_save_dye_result=False).status==1
        set_balance(102,100)
        expected=pb.PosColor(pos=6,red=12,green=15,blue=18)
        assert request("OutfitDye",28,pos=6,specify_color=custom).pos_color==expected
        applied=request("OutFitDyeSave",29,pos=6,scheme_index=0,is_save_dye_result=True)
        assert applied.pos_color==expected
        schemes=applied.items[0].main_item.outfit.dye_schemes
        assert list(schemes[0].colors)==[expected] and list(schemes[1].colors)==[fixed.pos_color]
        assert (amount(401),amount(102))==(1,0)
        assert call(peer.stream,"GenericGameA",30,generic_msg_id=7,params=[key]).status==1
        assert request("OutfitRandomColor",31,uvy=.5).status==3
        info=call(peer.stream,"GetCharacterAchievementList",32,character_id=101001)
        assert info.status==1 and info.character_achievement_lst
        assert call(peer.stream,"GetCharacterAchievementUnlockPayment",33,character_id=101001).is_unlock
        goal=41010010
        query(f"INSERT INTO of_native_econ_achievements VALUES({uid},{goal},5) ON CONFLICT(uid,achievement) DO UPDATE SET count=5")
        pre=amount(51101)
        award=call(peer.stream,"GetCharacterAchievementBadgeAward",34,character_id=101001,achievement_id=goal)
        assert award.status==1 and goal in award.rewarded_achievement_id_lst and len(award.update_items)>0,(award,info)
        assert amount(51101)==pre+1
        assert not call(peer.stream,"GetCharacterAchievementBadgeAward",35,character_id=101001,achievement_id=goal).update_items
    print("PASS original PC dye swatches, three color modes, costs, guarantee and restart pending roll; live character medal award and idempotent re-read")
