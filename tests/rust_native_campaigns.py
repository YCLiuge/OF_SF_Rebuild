"""Run with rust_native_management.py --campaigns inside its disposable realm."""
from concurrent.futures import ThreadPoolExecutor
from uuid import uuid4

from rust_native_tls import http_json,connection


def exercise_campaigns(op,owner,worker,old,other,player,entered,pb,encode,receive,player_account,password,tls,http,dsn):
    def call(peer,msg,req,rsp,sequence):
        peer.stream.sendall(encode(msg,req.SerializeToString(),sequence))
        while True:
            head,body=receive(peer.stream)
            if head.msg_id==msg+1:
                return rsp.FromString(body)
    def redeem(peer,input,sequence,inherit=False):
        if inherit:return call(peer,3001,pb.InheritCodeUseReq(code=input),pb.InheritCodeUseRsp,sequence)
        return call(peer,2151,pb.UseRedemptionCodeReq(code=input),pb.UseRedemptionCodeRsp,sequence)
    def issue(code,quota=0,kind="redemption"):
        return op("codes.issue",dict(code=code,quota=quota,kind=kind,rewards=[{"item":101,"quantity":3}]),token=owner)
    def inbox(peer):
        return call(peer,1121,pb.GetMailsReq(),pb.GetMailsRsp,743).mails
    def letter(scope,**kwargs):
        return dict(request_id=str(uuid4()),scope=scope,title=scope+" mail",body="operator test",days=10,
                    rewards=[{"item":101,"quantity":4}],**kwargs)
    assert issue("OF-QUOTA",1)[0]==200
    assert issue("of-quota",1)[0]==409
    assert issue("PER-ROLE",kind="inherit")[0]==200
    assert issue("DISABLED")[0]==200
    assert op("codes.withdraw",dict(code="disabled"),token=owner)[0]==200
    codes=op("codes.list?include_names=true",token=owner)[1]["result"]
    assert codes["item_names"]["101"] and any(r["code"]=="DISABLED" and not r["enabled"] for r in codes["codes"])
    assert redeem(player,"per-role",660).status==890 and redeem(player,"disabled",661).status==890
    ack=redeem(player,"per-role",662,True)
    assert ack.status==1 and ack.code_str=="per-role" and ack.rewards[0].main_item.base_item.num==3
    assert ack==redeem(player,"per-role",662,True) and redeem(player,"per-role",663,True).status==891
    target=letter("account",username="player-route")
    cohort=letter("existing")
    ongoing=letter("ongoing")
    with connection(dsn) as query:
        existing_recipients=int(query("SELECT count(*) FROM of_native_players")[0])
    assert existing_recipients>=2
    assert op("mail.send",target,cookie=worker)[0]==403
    for data in (target,cohort,ongoing):
        sent=op("mail.send",data,token=owner)
        assert sent[0]==200,sent[:2]
        assert sent[1]["result"]["recipients_at_issue"]==(1 if data is target else existing_recipients)
        assert op("mail.send",data,token=owner)[1]["result"]==sent[1]["result"]
        assert op("mail.send",dict(data,title="conflicting"),token=owner)[0]==409
    def visible(peer):
        return {m.title:m for m in inbox(peer) if m.content=="operator test"}
    first=visible(player)
    assert set(first)=={d["title"] for d in (target,cohort,ongoing)}
    assert all(m.overdue_day==10 and m.items[0].num==4 for m in first.values())
    mail=first[target["title"]]
    claim=call(player,1125,pb.OperateMailsReq(operate_type=5,mail_id=mail.mail_id),pb.OperateMailsRsp,667)
    assert claim.status==1 and claim.mails[0].mail_state==3
    assert visible(player)[mail.title].mail_state==3
    with old.connect(old.reserve(other["slot"],other["ticket"])) as second:
        entered(second)
        assert set(visible(second))=={cohort["title"],ongoing["title"]}
        with ThreadPoolExecutor(max_workers=2) as pool:
            simultaneous=[pool.submit(redeem,client,"OF-QUOTA",700) for client in (player,second)]
            results=[f.result(timeout=20).status for f in simultaneous]
        assert sorted(results)==[1,892],results
        assert redeem(second,"per-role",701,True).status==1
    with tls.open(http) as channel:
        status,new=http_json(channel,"POST","/local/v1/accounts/register",dict(username="future-player",nickname="FutureMember",password=password))
    assert status==201
    with old.connect(old.reserve(new["slot"],new["ticket"])) as future:
        entered(future)
        assert set(visible(future))=={ongoing["title"]}
    history=op("mail.list?include_names=true",token=owner)[1]["result"]
    assert len(history["batches"])==3 and history["item_names"]["101"]
    with connection(dsn) as query:
        assert query("SELECT used FROM of_native_codes WHERE code='OF-QUOTA'")==["1"]
        assert query("SELECT count(*) FROM of_native_code_claim WHERE code='OF-QUOTA'")==["1"]
        assert query("SELECT count(*) FROM of_native_code_claim WHERE code='PER-ROLE'")==["2"]
    print("PASS native campaigns: inheritance and redemption distinction, replay, concurrent last-slot quota, attachments, audience snapshots and future accounts")
