"""Retail Gomoku requests shared by the two-process native house fixture."""
def exercise(a,b,watcher,owner,guest,call,next_msg,pb,MsgId,place,stock,query):
    fid=750305
    good=[0]*169
    for col in range(5):good[col]=1
    for col in (0,2,4,6):good[13+col]=2
    kwargs=dict(board=good,self=1,lastRow=0,lastCol=4,is_use_game_coin=True)
    assert call(a,"GomokuSinglePlayerReward",300,board=[0],self=1).status==3
    stock(query,owner,117,3)
    before=call(a,"MPPlayRoomRewardInfo",301).score_week_remain
    paid=call(a,"GomokuSinglePlayerReward",302,**kwargs)
    assert paid.status==1 and paid.isSelfWin and paid.items[0].main_item.base_item.num==4500,paid
    assert call(a,"GomokuSinglePlayerReward",303,**kwargs)==paid
    assert call(a,"MPPlayRoomRewardInfo",304).score_week_remain==before-4500
    assert call(a,"GomokuOnlinePlayerWatch",305,id=fid).status==1706
    stock(query,owner,5044010,1)
    assert place(a,5044010,fid,306).status==1
    def board(c):return call(c,"GetGomokuOnlineChessboard",307,id=fid)
    def event(c,name,n=308,**extra):return call(c,"GomokuOnlinePlayer"+name,n,id=fid,**extra)
    assert event(a,"Ready",coin_num=1).status==3
    assert event(watcher,"Watch").status==1
    assert event(a,"Ready").status==1
    assert event(a,"StartPlay").status==3
    assert event(b,"Ready").status==1
    assert event(a,"StartPlay").turn_deadline>0
    snap=board(watcher)
    assert {v.player_id for v in snap.chest_players}=={owner,guest}
    assert len(snap.watch_players)==1 and len(snap.board)==169
    first,second=(a,b) if snap.next_player_id==owner else (b,a)
    assert event(second,"PlaceStone",row=0,col=1).status==3
    for col in range(5):
        r=event(first,"PlaceStone",row=0,col=col)
        assert r.status==1 and r.is_win==(col==4)
        if col!=4:
            assert event(second,"PlaceStone",row=1,col=2*col).status==1
    win=next_msg(watcher,MsgId.GomokuOnlinePlayerRemoveNotice,pb.GomokuOnlinePlayerRemoveNotice)
    assert (win.over_reason,win.winner_id)==(pb.EGomokuOverReason_Win,snap.next_player_id)
    assert board(watcher).boardState==pb.EGomokuChessBoardStatus_Over
    for c in (a,b):assert event(c,"Ready").status==1
    assert event(a,"StartPlay").status==1
    assert call(a,"TakeOutFurniture",311,furniture_id=fid,is_put_in_package=True).status==1
    end=next_msg(watcher,MsgId.GomokuOnlinePlayerRemoveNotice,pb.GomokuOnlinePlayerRemoveNotice)
    assert end.over_reason==pb.EGomokuOverReason_Furniture and not end.winner_id
    assert board(watcher).status==1706
    return kwargs,paid
