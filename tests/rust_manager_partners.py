"""Offline Manager acceptance with a temporary DB and the master switch kept off."""
from argparse import ArgumentParser
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
from copy import deepcopy
import json
from ipaddress import IPv4Address
import os
import secrets
from pathlib import Path
from subprocess import Popen
from tempfile import TemporaryDirectory
from unittest.mock import patch

from websocket import WebSocketTimeoutException

from rust_manager_sakura import Realm
from rust_manager_mod_browser import ROOT, isolated_postgres, edge_page, wait
from rust_scene_federation import database, native_process, test_ports

VIEW, MANAGE = 'partners.view', 'partners.manage'
READ, EDIT = 'operations/' + VIEW, 'operations/' + MANAGE
PLAZA=9999


def room_rows(rows):
    return [(r.get('scene',PLAZA),r['local'],r['peer'],r['dir']) for r in rows]


def stage_map(report):
    maps={m['id']:m['label'] for m in report['maps']}
    assert len(maps)==len(report['maps']) and '广场' in maps[PLAZA]
    return next(key for key,name in maps.items() if '舞台' in name)


def fixtures():
    return [
        dict(id='pair1', label='合作服一', prefix='', protocol='pending_tcp',
             addresses=[dict(ip='192.0.2.1', port=11000)],
             note='尚未收到 UDP 版本应答。请先确认 RemoteLink v2 与 UDP 转发。'),
        dict(id='pair2', label='伙伴二', prefix='Example', protocol='link_v2',
             addresses=[dict(ip='192.0.2.2', port=11000),dict(ip='192.0.2.3',port=11000)],
             note='已收到 RemoteLink v2 协商应答。仅核对版本，尚未入网。'),
    ]


def permissions(a):
    a.create(a.root, 'no-read', [MANAGE], 400, 'partners_view_required')
    a.create(a.root, 'readers', [VIEW])
    a.create(a.root, 'editor', [VIEW, MANAGE, 'operators.create', 'operators.delete'])
    a.create(a.root, 'outsider', ['realm.status'])
    reader,editor=a.login('readers'),a.login('editor')
    a.call(a.login('outsider'), READ, expect=403)
    a.call(reader, EDIT, dict(action='disconnect'), 403)
    a.create(editor,'indirect',[VIEW],403)
    data=a.call(reader, READ)
    assert data['available'], data
    assert data['registry']==fixtures()
    stage=stage_map(data)
    assert data['max_pairs']>=8
    assert all(st['state']=='off' and st['nodes']==[] and not st['standby']
               and st['relayed']==st['relay_chat']==0 for st in data['status'])
    assert not data['plan']['enabled'] and not data['plan']['mesh'] and data['plan']['ignored']==[]
    for p in data['plan']['partners']:
        assert not p['enabled'] and p['nearby'] and p['presence'] and p['world']
        assert room_rows(p['rooms'])==[(PLAZA,1,1,'both')]
        assert p['channels']==[dict(local=1,peer=1,dir='both')]
    body=dict(action='save',revision=data['revision'],plan=data['plan'],confirm=False)
    for case,err in [('unapproved','partner_address'),('collision','partner_world'),
                     ('protocol','partner_protocol'),('over','partner_limits'),
                     ('confirm','partner_confirm'),('owner','partner_room'),
                     ('private','partner_room'),('same-map','partner_room'),
                     ('overflow','partner_room'),('world-visible','partner_world')]:
        bad=deepcopy(body)
        first=bad['plan']['partners'][0]
        if case=='unapproved':
            first['address']['ip']='192.0.2.99'
        elif case=='collision':
            first['channels'].append(dict(local=2,peer=1,dir='send'))
        elif case=='protocol':
            first['enabled']=True
        elif case=='over':
            first['limits']['movement']=100
        elif case=='confirm':
            bad['plan']['enabled']=True
        elif case=='owner':
            first['rooms'][0]['local']=1000001
        elif case=='private':
            first['rooms'][0]['scene']=4294967295
        elif case=='same-map':
            first['rooms'].append(dict(scene=PLAZA,local=2,peer=1,dir='both'))
        elif case=='overflow':
            first['rooms']=[dict(scene=stage,local=n,peer=n,dir='receive')
                            for n in range(1,data['max_pairs']+2)]
        elif case=='world-visible':
            first['channels'][0]['dir']='visible'
        a.call(editor,EDIT,bad,400,err)
    for names in (['East','east'], ['East&session'], [' east'], ['<x>'], ['East\u202e'],
                  ['服'*33], [str(n) for n in range(129)]):
        bad=deepcopy(body)
        bad['plan'].update(mesh=True,ignored=names)
        a.call(editor,EDIT,bad,400,'partner_ignore')
    assert a.call(editor,READ)['revision']==data['revision']
    # Never enable the master switch in this test.
    body['plan'].update(mesh=True,ignored=['临时服'])
    # The old plaza row and a stage row can reuse both numbers.
    first=body['plan']['partners'][0]
    first['rooms'].append(dict(scene=stage,local=1,peer=1,dir='visible'))
    second=body['plan']['partners'][1]
    second.update(enabled=True,address=fixtures()[1]['addresses'][1])
    second['channels'][0].update(peer=4,dir='receive')
    legacy=deepcopy(body)
    legacy['plan']['partners'][0]['rooms'][0].pop('scene',None)
    with ThreadPoolExecutor(2) as pool:
        results=list(pool.map(lambda _:a.call(editor,EDIT,legacy,(200,409)),range(2)))
    assert results.count('partner_revision')==1,results
    updated=a.call(reader,READ)
    assert updated['plan']==body['plan'] and updated['revision']==data['revision']+1
    assert room_rows(updated['plan']['partners'][0]['rooms'])==[(PLAZA,1,1,'both'),(stage,1,1,'visible')]
    assert all(s['state']=='off' for s in updated['status'])
    stopped=a.call(editor,EDIT,dict(action='disconnect'))
    assert not any(p['enabled'] for p in stopped['plan']['partners'])
    assert not stopped['plan']['enabled']
    assert stopped['plan']['mesh'] and stopped['plan']['ignored']==['临时服']
    logs=a.query("SELECT detail FROM of_native_management_audit WHERE operation='partners.manage' ORDER BY seq")
    assert [json.loads(item)['action'] for item in logs]==['save','disconnect']
    assert '192.0.2.' not in str(logs)
    print('PASS scopes, owner delegation, foreign targets, mesh, ignore rules, legacy plaza, stage, mapping limits, concurrent edits, cutoff and audit',flush=True)


def register_body(report,ip="9.9.9.9",port=12345,prefix="North",label="测试三"):
    plan=deepcopy(report["plan"])
    assert not plan["enabled"]
    address=dict(ip=ip,port=port)
    key=f"web_{int(IPv4Address(ip)):08x}_{port}"
    row=deepcopy(plan["partners"][0])
    row.update(id=key,address=address,label=label,protocol="link_v2",enabled=False)
    plan["partners"].append(row)
    return dict(action="save",confirm=True,revision=report["revision"],plan=plan,
                directory=dict(add=[dict(address=address,prefix=prefix)],remove=[]))


def directory_lifecycle(args):
    """Use two boots of the same isolated databases. Never select the master switch."""
    with ExitStack() as stack:
        game_db,query=stack.enter_context(database())
        manager_db,_=stack.enter_context(database())
        a=Realm.__new__(Realm)
        a.password=secrets.token_urlsafe(24)
        http,game,a.port=test_ports(3)
        env=dict(os.environ,OFSF_DATABASE_URL=game_db,OFSF_OPERATOR_DATABASE_URL=manager_db,
                 OF_ADMIN_PORT=str(a.port),OF_ADMIN_TOKEN=secrets.token_urlsafe(32),
                 OFSF_ADMIN_INITIAL_PASSWORD=a.password)
        def boot():
            return native_process(args.binary,args.resources,env,http,game)
        with boot():
            a.root=a.login("root")
            a.create(a.root,"direct-editor",[VIEW,MANAGE])
            editor=a.login("direct-editor")
            old=a.call(a.root,READ)
            assert old["can_register"] and old["base_count"]==2 and not a.call(editor,READ)["can_register"]
            cmd=register_body(old)
            a.call(editor,EDIT,cmd,403)
            a.call(a.root,EDIT,dict(cmd,confirm=False),400,'partner_confirm')
            a.call(a.root,EDIT,dict(cmd,directory=dict(add=[],remove=['pair1'])),400,'partner_protected')
            a.call(a.root,EDIT,register_body(old,ip="192.0.2.3",port=11000),400,'partner_duplicate')
            a.call(a.root,EDIT,register_body(old,prefix="Example"),400,'partner_duplicate')
            for value in ("127.0.0.1","192.168.3.5","169.254.169.254","10.0.0.1","224.1.2.3"):
                a.call(a.root,EDIT,register_body(old,ip=value),400,'partner_public')
            for value in ("spoof&tag","  untrimmed","x"*65):
                a.call(a.root,EDIT,register_body(old,prefix=value),400,'partner_public')
            invalid=deepcopy(cmd)
            invalid["plan"]["partners"][-1]["address"]=dict(ip="9.9.9.8",port=12345)
            a.call(a.root,EDIT,invalid,400,'partner_registry')
            assert a.call(a.root,READ)["revision"]==old["revision"]
            cmd["plan"]["partners"][-1]["enabled"]=True
            saved=a.call(a.root,EDIT,cmd)
            a.call(a.root,EDIT,cmd,409,"partner_revision")
            assert saved["plan"]==cmd["plan"] and saved["plan"]["partners"][:2]==old["plan"]["partners"]
            assert saved["registry"][:2]==old["registry"] and saved["registry"][-1]["prefix"]=="North"
            assert all(s["state"]=="off" for s in saved["status"]) and len(saved["status"])==3
            assert len(query("SELECT detail FROM of_native_management_audit WHERE operation='partners.manage' AND outcome='ok'"))==1
        with boot():
            a.root=a.login("root")
            loaded=a.call(a.root,READ)
            assert not loaded["review"] and not loaded["plan"]["enabled"]
            assert all(loaded[field]==saved[field] for field in ("registry","plan","revision"))
            drop=dict(action="save",confirm=True,revision=loaded["revision"],plan=old["plan"],
                      directory=dict(add=[],remove=[loaded["registry"][-1]["id"]]))
            a.call(a.root,EDIT,drop,400,"partner_protected")
            loaded["plan"]["partners"][-1]["enabled"]=False
            changed=a.call(a.login('direct-editor'),EDIT,dict(action="save",confirm=False,
                           revision=loaded["revision"],plan=loaded["plan"]))
            final=a.call(a.root,EDIT,dict(drop,revision=changed["revision"]))
            assert final["registry"]==old["registry"] and final["plan"]==old["plan"]
            assert query("SELECT extra_routes FROM of_native_partner_plan WHERE singleton")==["[]"]
    print("PASS owner-only enrollment, endpoint safety, prefix, stale writes, two boots, protected removal and audit",flush=True)


def offline_nodes(page):
    # Only decorate reads from the local test Manager. Block activation even if the
    # browser stops honouring the cancelled confirmation in a future change.
    def node(origin,hops,confirmed=True,ignored=False,visitors=0,dropped=0):
        return dict(origin=origin,hops=hops,confirmed=confirmed,ignored=ignored,
                    visitors=visitors,dropped=dropped)
    nodes=[node('Aurora&restart',1),node('North&restart',2,visitors=7,dropped=9),
           node('临时服&restart',3,False,True),node('x'*96+'&restart',3,False),
           node('192.0.2.91:11000&restart',1),node('<b data-injected>伪装</b>',2)]
    page.js("""(()=>{
        const localFetch=window.fetch.bind(window);
        window.pairProbe={reads:0,activations:0,nodes:"""+json.dumps(nodes)+"""};
        window.fetch=async(path,init)=>{
            if(path==='/admin/v1/operations/partners.manage' && JSON.parse(init.body).plan?.enabled){
                pairProbe.activations++;
                throw Error('offline fixture');
            }
            const response=await localFetch(path,init);
            if(path!=='/admin/v1/operations/partners.view'||!response.ok)return response;
            const body=await response.json();
            Object.assign(body.result.status[0],{nodes:[pairProbe.nodes[0]],standby:true});
            Object.assign(body.result.status[1],{nodes:pairProbe.nodes,relayed:3,relay_chat:21});
            if(body.result.can_register)body.result.status[1].suggestions=[{ip:'9.9.9.9',port:12000}];
            if(pairProbe.fault){
                const {state,fault}=pairProbe.fault;
                Object.assign(body.result.status[1],{
                    state, fault:state==='online'?null:fault, retry_at:state==='retry'?Date.now()+12000:0,
                    last_failure:fault?{fault,at:Date.now()-15000,was_online:false}:null,
                    id_drops:pairProbe.fault.drops||[0,0],last_udp:pairProbe.fault.udp||null
                });
            }
            pairProbe.reads++;
            return Response.json(body);
        };
    })()""")


def node_controls(page):
    js=page.js
    def refresh():
        previous=js("pairProbe.reads")
        page.click('.wb-header button','刷新')
        wait(lambda:js("pairProbe.reads")>previous and js("!document.querySelector('.wb-header button').disabled"))

    def type_name(value):
        js("""(value=>{
            const entry=document.querySelector('.pair-ignore-entry input');
            entry.value=value;entry.dispatchEvent(new Event('input',{bubbles:true}));
        })("""+json.dumps(value)+")")

    def names():
        return js("Array.from(document.querySelectorAll('.pair-ignore-name bdi'),n=>n.textContent)")

    for state,fault,label in [
        ('retry','negotiation_conflict','换新会话重试'),
        ('retry','alias_rotation','访客临时编号需要更新'),
        ('blocked','negotiation_conflict','已到重试上限'),
        ('blocked','version_rejected','合作服拒绝'),
        ('blocked','version_mismatch','版本与本服 v2 不一致'),
        ('blocked','outbound_frame','本服发送内容校验失败'),
        ('online','negotiation_conflict','现已恢复'),
    ]:
        js("pairProbe.fault="+json.dumps(dict(state=state,fault=fault)))
        refresh()
        wait(lambda:js("document.querySelector('.pair-summary').innerText.includes("+json.dumps(label)+")"))
        assert js("document.querySelector('.pair-summary').innerText.includes('首个有效心跳前')")
    for kept,op,cause,code,text in [
        (True,'receive','reset',10054,'当时保留了会话'),
        (False,'send','unreachable',10051,'当时已结束会话'),
    ]:
        issue=dict(kept=kept,op=op,cause=cause,os_code=code)
        udp=dict(at=1798632000000,events=3,issue=issue)
        js("pairProbe.fault="+json.dumps(dict(state='online' if kept else 'retry',fault=None if kept else 'transport',udp=udp)))
        refresh()
        wait(lambda:js("document.querySelector('.pair-summary').innerText.includes("+json.dumps(text)+")"))
        rendered=js("document.querySelector('.pair-summary').innerText")
        assert '系统码 '+str(code) in rendered and '累计 3 次' in rendered
        assert ('现已恢复' not in rendered) and ('预计' in rendered)==(not kept)
    js("pairProbe.fault={state:'online',drops:[2,17]}")
    refresh()
    wait(lambda:js("document.querySelector('.pair-summary').innerText.includes('直连来源 2 · 转发来源 17')"))
    js("pairProbe.fault=null")
    refresh()
    assert not js("document.querySelector('.pair-summary').innerText.includes('最近一次 UDP 异常')")
    assert not js("document.querySelector('.pair-summary').innerText.includes('编号异常的消息')")
    # A clean poll must not detach the current line's input handlers from the draft.
    refresh()
    page.click('.pair-scope button','＋ 添加线路')
    assert js("document.querySelectorAll('.pair-scope .pair-map input').length===6")
    assert js("""(()=>{
        const section=document.querySelector('.pair-nodes'),text=section.innerText;
        return section.querySelectorAll('.pair-node').length===6 &&
          !section.querySelector('.pair-warning') && section.childNodes.length===section.children.length &&
          ['North','2 跳','已确认','待确认','已忽略','访客 7 人','已丢弃 9 条',
           '转发访客 3 人','已转发文字 21 条'].every(t=>text.includes(t)) &&
          !text.includes('restart')&&!text.includes('192.0.2.')&&!section.querySelector('[data-injected]') &&
          !section.querySelector('.pair-node:nth-child(n+5) button');
    })()""")
    assert names()==['临时服']
    page.click('.pair-ignore-name button')
    assert names()==[]
    page.click('.pair-network .pair-toggle input')
    assert js("!document.querySelector('.pair-network .pair-toggle input').checked")
    type_name('South')
    refresh()
    assert js("""!document.querySelector('.pair-network .pair-toggle input').checked &&
        document.querySelector('.pair-ignore-entry input').value==='South'""")
    assert names()==[]
    page.click('.pair-ignore-entry button')
    assert names()==['South']
    for invalid in ('south','South&session','服'*33,'<b>','192.0.2.44:11000'):
        type_name(invalid)
        page.click('.pair-ignore-entry button')
        assert js("!document.querySelector('.pair-ignore [role=alert]').hidden") and names()==['South']
    type_name('')
    page.click('.pair-network .pair-toggle input')
    page.click('.pair-node:nth-child(2) button','忽略')
    assert names()==['South','North']
    assert js("document.querySelector('.pair-node:nth-child(2) button').disabled")
    page.click('.pair-node:nth-child(4) button','忽略')
    assert names()[-1]=='x'*96
    for width in (390,320):
        page.viewport(width,844)
        page.fits('long server names '+str(width))
        assert js("""Array.from(document.querySelectorAll('.pair-ignore-list,.pair-node-list'))
            .every(el=>el.scrollWidth<=el.clientWidth+1)""")
        if width==320:
            js("document.querySelector('.pair-nodes').scrollIntoView({block:'center'})")
            page.screenshot('partners-nodes-320')
    page.viewport(1366,960)
    page.click('.pair-ignore-name:last-child button')
    assert names()==['South','North']


def batch_controls(page,stage,limit):
    js=page.js
    def select_map(scene):
        js("""(id=>{
            const el=document.querySelector('.pair-scene');
            el.value=id;el.dispatchEvent(new Event('change',{bubbles:true}));
        })("""+str(scene)+")")
        assert js("Number(document.querySelector('.pair-scene').value)")==scene

    def rows(scope):
        return js("""Array.from(document.querySelectorAll('.pair-scope[data-scope="""+scope+"""] .pair-map:not(.pair-note)'),
            row=>[...Array.from(row.querySelectorAll('input'),el=>el.valueAsNumber),row.querySelector('select').value])""")

    def open_batch(scope,remove=False):
        page.click('.pair-scope[data-scope='+scope+'] .pair-batch-'+('remove' if remove else 'add'))
        wait(lambda:js("!!document.querySelector('.pair-batch[open]')"))

    def fill(local,peer='',direction='both'):
        return js("""(([local,peer,dir])=>{
            const box=document.querySelector('.pair-batch');
            const set=(selector,value,event)=>{
                const field=box.querySelector(selector);
                if(field){field.value=value;field.dispatchEvent(new Event(event,{bubbles:true}));}
            };
            set('.pair-batch-local',local,'input');set('.pair-batch-peer',peer,'input');
            set('.pair-batch-dir',dir,'change');
            return [box.querySelector('.panel-foot button:last-child').disabled,
              Array.from(box.querySelectorAll('.pair-batch-preview>div'),row=>row.textContent)];
        })("""+json.dumps([local,peer,direction])+")")

    def finish(action):
        page.click('.pair-batch .panel-foot button',action)
        wait(lambda:js("!document.querySelector('.pair-batch')"))

    plaza=[[1,1,'both'],[2,2,'both']]
    assert rows('rooms')==plaza and rows('channels')==[[1,4,'receive']]
    open_batch('rooms')
    for local,peer in [('1','9'),('3','2'),('3-5,5',''),('3-4','9,9'),('3-5','7-8'),
                       ('8-3',''),('0',''),('3.5',''),('3','100000'),('1-4294967295',''),
                       ('3-'+str(limit+1),''),('8'*4096,'')]:
        assert fill(local,peer)==[True,[]],(local[:20],peer)
    assert fill('3-4,7')==[False,['3 → 3双向','4 → 4双向','7 → 7双向']]
    finish('取消')
    assert rows('rooms')==plaza
    select_map(stage)
    assert rows('rooms')==[]
    open_batch('rooms')
    assert fill('1-3，5、8','1-3,15,18','send')==[False,[
        '1 → 1只发送','2 → 2只发送','3 → 3只发送','5 → 15只发送','8 → 18只发送']]
    for width in (1366,320):
        page.viewport(width,844)
        page.fits('mapping preview '+str(width))
        assert js("""Array.from(document.querySelectorAll('.pair-batch,.pair-batch .panel-body,.pair-batch-preview'))
            .every(el=>el.scrollWidth<=el.clientWidth+1)""")
        page.screenshot('partners-batch-'+str(width))
    finish('加入草稿')
    assert len(rows('rooms'))==5
    page.fits('stage mappings 320')
    page.viewport(1366,960)
    open_batch('rooms',True)
    assert js("document.querySelector('.pair-batch-local').value")== '1,2,3,5,8'
    assert fill('1,7')==[True,[]]
    assert fill('5,8')==[False,['5 → 15只发送','8 → 18只发送']]
    finish('从草稿移除')
    assert rows('rooms')==[[n,n,'send'] for n in range(1,4)]
    open_batch('rooms',True)
    finish('从草稿移除')
    assert rows('rooms')==[]
    select_map(PLAZA)
    assert rows('rooms')==plaza
    select_map(stage)
    open_batch('rooms')
    assert not fill('1-3,8','1-3,18','send')[0]
    finish('加入草稿')
    open_batch('channels')
    assert js("!document.querySelector('.pair-batch-dir option[value=visible]')")
    for local,peer in [('2','4'),('10000',''),('2','10000')]:
        assert fill(local,peer)==[True,[]]
    assert not fill('2-3,5','6-7,9','receive')[0]
    finish('加入草稿')
    open_batch('channels',True)
    assert fill('5')==[False,['5 → 9只接收']]
    finish('从草稿移除')
    assert rows('channels')==[[1,4,'receive'],[2,6,'receive'],[3,7,'receive']]
    assert rows('rooms')==[[n,n,'send'] for n in range(1,4)]+[[8,18,'send']]


def root_directory(a,page):
    js=page.js
    start=a.call(a.root,READ)
    def set_value(selector,value,event="input"):
        js("((el)=>{el.value="+json.dumps(value)+";el.dispatchEvent(new Event('"+event+"',{bubbles:true}))})(document.querySelector("+json.dumps(selector)+"))")
    def finish():
        page.click('.pair-register .panel-foot .solid-btn')
        wait(lambda:js("!document.querySelector('.pair-register')"))
    def count(n):
        wait(lambda:js(f"document.querySelectorAll('.pair-choice').length==={n}"))
    page.click('[data-partner-index="1"]')
    js("document.querySelector('.pair-nodes').scrollIntoView({block:'center'})")
    page.screenshot("directory-nodes")
    page.click('.pair-node:nth-child(2) .pair-promote')
    assert js("document.querySelector('.pair-new-prefix').readOnly && document.querySelector('.pair-new-prefix').value==='North' && !document.querySelector('.pair-new-address').value")
    assert js("document.querySelector('.pair-register .solid-btn').disabled")
    set_value('.pair-new-suggestions','9.9.9.9:12000','change')
    assert js("document.querySelector('.pair-new-address').value==='9.9.9.9:12000'")
    page.screenshot("directory-enroll")
    finish()
    count(3)
    assert js("document.querySelector('.pair-choice[aria-pressed=true]').innerText.includes('未保存')")
    page.click('.pair-add')
    for text in ("127.0.0.1:12000","10.0.0.1:12000","9.9.9.9:12000","9.9.9.8:65536","9.9.9.8:12000/tcp"):
        set_value('.pair-new-address',text)
        assert js("document.querySelector('.pair-register .solid-btn').disabled")
    set_value('.pair-new-address',' 9.9.9.8：12000 / UDP ')
    set_value('.pair-new-label','手动登记')
    assert js("!document.querySelector('.pair-register .solid-btn').disabled")
    for width in [320,390,768,1280]:
        page.viewport(width,824)
        page.fits("directory dialog "+str(width))
        assert js("document.querySelector('.pair-register .panel-body').scrollWidth<=document.querySelector('.pair-register .panel-body').clientWidth+1")
        if width==390:page.screenshot("directory-mobile")
    page.viewport(1440,930)
    finish()
    count(4)
    page.click('.pair-remove')
    count(3)
    js("window.confirm=(text)=>{window.promptSeen=text;return false}")
    page.click('.pair-actions .solid-btn')
    assert js("window.promptSeen.includes('9.9.9.9:12000') && window.promptSeen.includes('North')")
    assert a.call(a.root,READ)["revision"]==start["revision"]
    js("window.confirm=()=>true")
    page.click('.pair-actions .solid-btn')
    wait(lambda:js("document.querySelector('.pair-actions .solid-btn').disabled && document.querySelector('.pair-message').textContent.includes('范围已保存')"))
    committed=a.call(a.root,READ)
    assert not committed['plan']['enabled'] and committed['registry'][2]['prefix']=='North'
    assert not committed['plan']['partners'][2]['enabled']
    page.click('.pair-remove')
    page.click('.pair-actions .solid-btn')
    wait(lambda:js("document.querySelector('.pair-message').textContent.includes('范围已保存')"))
    count(2)
    assert a.call(a.root,READ)['plan']==start['plan']
    assert js("pairProbe.activations===0")
    print("PASS browser owner promotion, address picker, duplicate and reserved IP checks, small screens, cancel, save and removal",flush=True)


def browser(a,page):
    js=page.js
    def login(name):
        js("document.getElementById('admin-username').value="+json.dumps(name)+
           ";document.getElementById('admin-password').value="+json.dumps(a.password)+
           ";document.getElementById('login').requestSubmit()")
        wait(lambda:js("!!document.querySelector('#operations [data-nav=partners]') && !document.getElementById('workspace').hidden"))
        if js("location.hash!=='#partners'"):
            page.click('#operations [data-nav=partners]')
        page.route('partners')
        wait(lambda:js("document.querySelectorAll('.pair-choice').length===2"))
    offline_nodes(page)
    page.viewport(1440,900)
    login('root')
    root_directory(a,page)
    page.click('#logout')
    wait(lambda:js("document.getElementById('workspace').hidden"))
    login('readers')
    assert js("document.querySelector('.pair-editor').disabled && !document.querySelector('.pair-actions')")
    assert js("""document.querySelector('.pair-network .pair-toggle input').disabled &&
        !document.querySelector('.pair-network button,.pair-ignore-entry,.pair-node button') &&
        document.querySelector('.pair-nodes').textContent.includes('去重待命')""")
    assert js("""!document.querySelector('.pair-scope button,.pair-scene') &&
        ['广场','舞台'].every(label=>document.querySelector('[data-scope=rooms]').textContent.includes(label))""")
    page.click('#logout')
    wait(lambda:js("document.getElementById('workspace').hidden"))
    login('editor')
    assert js("!document.querySelector('.pair-add,.pair-promote,.pair-remove')")
    assert js("document.querySelector('.pair-editor .panel-head input').disabled")
    assert js("!document.querySelector('.pair-summary input').checked")
    js("document.documentElement.dataset.palette='azure'")
    for width,height in [(1440,930),(1120,800),(940,800),(768,920),(390,844),(320,780)]:
        page.viewport(width,height)
        page.fits("partners "+str(width))
        if width in (1440,390):
            page.screenshot("partners-"+str(width))
    page.viewport(1366,960)
    js("document.documentElement.dataset.theme='dark'")
    page.click('[data-partner-index="1"]')
    js("document.querySelector('.pair-nodes').scrollIntoView({block:'center'})")
    page.screenshot('partners-dark')
    node_controls(page)
    report=a.call(a.root,READ)
    stage=stage_map(report)
    batch_controls(page,stage,report['max_pairs'])
    page.click('.pair-editor .panel-head input')
    page.click('.pair-summary input')
    js("window.confirm=(s)=>{window.confirmation=s;return false}")
    page.click('.pair-actions .solid-btn')
    assert js("""['192.0.2.3','文字','多服互通','不会自动连接','对端网络','忽略 2 个来源',
        '广场','舞台','1-3 ↔ 1-3（只发送）','世界频道','2-3 ↔ 6-7（只接收）']
        .every(s=>window.confirmation.includes(s)) && pairProbe.activations===0""")
    assert not a.call(a.root,READ)['plan']['enabled']
    page.click('.pair-summary input')
    page.click('.pair-actions .solid-btn')
    wait(lambda:js("document.querySelector('.pair-message').textContent.includes('范围已保存')"))
    conf=a.call(a.root,READ)
    assert not conf['plan']['enabled'] and conf['plan']['partners'][1]['enabled']
    assert conf['plan']['mesh'] and conf['plan']['ignored']==['South','North']
    assert all(st['state']=='off' and not st['nodes'] for st in conf['status'])
    assert conf['plan']['partners'][0]==report['plan']['partners'][0]
    saved=conf['plan']['partners'][1]
    assert room_rows(saved['rooms'])==[(PLAZA,1,1,'both'),(PLAZA,2,2,'both'),
        (stage,1,1,'send'),(stage,2,2,'send'),(stage,3,3,'send'),(stage,8,18,'send')]
    assert saved['channels']==[dict(local=n,peer=peer,dir='receive') for n,peer in [(1,4),(2,6),(3,7)]]
    page.click('.pair-limits summary')
    js("""const el=document.querySelector('.pair-limits input');el.value='650';
           el.dispatchEvent(new Event('input',{bubbles:true}))""")
    a.call(a.root,EDIT,dict(action='disconnect'))
    page.click('.wb-header button','刷新')
    wait(lambda:js("document.querySelector('.pair-actions .solid-btn').disabled && document.querySelector('.pair-message').textContent.includes('草稿')"))
    assert js("document.querySelector('.pair-limits input').value==='650' && pairProbe.activations===0")
    print('PASS Manager roles, mobile layout, offline nodes, ignore edits, stage, map and world batches, previews, cancel activation, draft conflict',flush=True)


def open_manager(stack,port,screenshots):
    origin=f'http://127.0.0.1:{port}/admin/'
    try:
        return stack.enter_context(edge_page(origin,screenshots))
    except WebSocketTimeoutException:
        # Retry only the initial renderer handshake. Keep the shared helper's fresh
        # profile, loopback-only debugging and blocked external name resolution.
        chrome=Path(os.environ['ProgramFiles'])/'Google/Chrome/Application/chrome.exe'
        if not chrome.is_file():
            raise
        print('Edge renderer did not respond, retrying with local headless Chrome',flush=True)
        def launch(command,**options):
            assert Path(command[0]).name.lower()=='msedge.exe'
            return Popen([chrome,*command[1:]],**options)
        with patch('rust_manager_mod_browser.subprocess.Popen',launch):
            return stack.enter_context(edge_page(origin,screenshots))


def main(args):
    with ExitStack() as stack:
        stack.enter_context(isolated_postgres(args.pg_bin))
        temp=Path(stack.enter_context(TemporaryDirectory(prefix='partners-ui-'))).resolve()
        path=temp/'routes.json'
        path.write_text(json.dumps(fixtures()),encoding='utf8')
        with patch.dict(os.environ,{'OFSF_PARTNER_ROUTES':str(path)}):
            directory_lifecycle(args)
            a=Realm(stack,args,temp/'realm',21500)
        permissions(a)
        if not args.api_only:
            browser(a,open_manager(stack,a.port,args.screenshots))


if __name__=='__main__':
    cli=ArgumentParser(description=__doc__)
    cli.add_argument('--binary',type=Path,default=ROOT/'target/debug/of-game-server.exe')
    cli.add_argument('--pg-bin',type=Path,default=ROOT/'.local/pg/bin')
    cli.add_argument('--resources',type=Path,default=ROOT.parent/'OF_SF/OverField-Server/resources')
    cli.add_argument('--screenshots',type=Path)
    cli.add_argument('--api-only',action='store_true')
    main(cli.parse_args())
