"""Offline Manager acceptance: temporary DB, test-only addresses, all switches closed."""
from argparse import ArgumentParser
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
from copy import deepcopy
import json
import os
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch

from rust_manager_sakura import Realm
from rust_manager_mod_browser import ROOT, isolated_postgres, edge_page, wait

VIEW, MANAGE = 'partners.view', 'partners.manage'
READ, EDIT = 'operations/' + VIEW, 'operations/' + MANAGE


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
    assert all(st['state']=='off' for st in data['status'])
    assert not data['plan']['enabled']
    for p in data['plan']['partners']:
        assert not p['enabled'] and p['nearby'] and p['presence'] and p['world']
        assert p['rooms']==p['channels']==[dict(local=1,peer=1,dir='both')]
    body=dict(action='save',revision=data['revision'],plan=data['plan'],confirm=False)
    for case,err in [('unapproved','partner_address'),('collision','partner_world'),
                     ('protocol','partner_protocol'),('over','partner_limits'),
                     ('confirm','partner_confirm'),('owner','partner_room')]:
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
        a.call(editor,EDIT,bad,400,err)
    assert a.call(editor,READ)['revision']==data['revision']
    # Never enable the master switch in this test.
    second=body['plan']['partners'][1]
    second.update(enabled=True,address=fixtures()[1]['addresses'][1])
    second['channels'][0].update(peer=4,dir='receive')
    with ThreadPoolExecutor(2) as pool:
        results=list(pool.map(lambda _:a.call(editor,EDIT,body,(200,409)),range(2)))
    assert results.count('partner_revision')==1,results
    updated=a.call(reader,READ)
    assert updated['plan']==body['plan'] and updated['revision']==data['revision']+1
    assert all(s['state']=='off' for s in updated['status'])
    stopped=a.call(editor,EDIT,dict(action='disconnect'))
    assert not any(p['enabled'] for p in stopped['plan']['partners'])
    assert not stopped['plan']['enabled']
    logs=a.query("SELECT detail FROM of_native_management_audit WHERE operation='partners.manage' ORDER BY seq")
    assert [json.loads(item)['action'] for item in logs]==['save','disconnect']
    assert '192.0.2.' not in str(logs)
    print('PASS scopes, owner delegation, foreign targets, concurrent edits, emergency cutoff and audit',flush=True)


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
    page.viewport(1440,900)
    login('readers')
    assert js("document.querySelector('.pair-editor').disabled && !document.querySelector('.pair-actions')")
    page.click('#logout')
    wait(lambda:js("document.getElementById('workspace').hidden"))
    login('editor')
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
    page.screenshot('partners-dark')
    page.click('.pair-scope button','＋ 添加线路')
    assert js("document.querySelectorAll('.pair-scope .pair-map input').length===6")
    page.click('.pair-editor .panel-head input')
    page.click('.pair-summary input')
    js("window.confirm=(s)=>{window.confirmation=s;return false}")
    page.click('.pair-actions .solid-btn')
    assert js("window.confirmation.includes('192.0.2.3') && window.confirmation.includes('文字')")
    assert not a.call(a.root,READ)['plan']['enabled']
    page.click('.pair-summary input')
    page.click('.pair-actions .solid-btn')
    wait(lambda:js("document.querySelector('.pair-message').textContent.includes('范围已保存')"))
    conf=a.call(a.root,READ)
    assert not conf['plan']['enabled'] and conf['plan']['partners'][1]['enabled']
    assert len(conf['plan']['partners'][1]['rooms'])==2
    page.click('.pair-limits summary')
    js("""const el=document.querySelector('.pair-limits input');el.value='650';
           el.dispatchEvent(new Event('input',{bubbles:true}))""")
    a.call(a.root,EDIT,dict(action='disconnect'))
    page.click('.wb-header button','刷新')
    wait(lambda:js("document.querySelector('.pair-actions .solid-btn').disabled && document.querySelector('.pair-message').textContent.includes('草稿')"))
    assert js("document.querySelector('.pair-limits input').value==='650'")
    print('PASS real Manager browser, two roles, mobile layout, cancel activation, draft conflict',flush=True)


def main(args):
    with ExitStack() as stack:
        stack.enter_context(isolated_postgres(args.pg_bin))
        temp=Path(stack.enter_context(TemporaryDirectory(prefix='partners-ui-'))).resolve()
        path=temp/'routes.json'
        path.write_text(json.dumps(fixtures()),encoding='utf8')
        with patch.dict(os.environ,{'OFSF_PARTNER_ROUTES':str(path)}):
            a=Realm(stack,args,temp/'realm',21500)
        permissions(a)
        if not args.api_only:
            page=stack.enter_context(edge_page(f'http://127.0.0.1:{a.port}/admin/',args.screenshots))
            browser(a,page)


if __name__=='__main__':
    cli=ArgumentParser(description=__doc__)
    cli.add_argument('--binary',type=Path,default=ROOT/'target/debug/of-game-server.exe')
    cli.add_argument('--pg-bin',type=Path,default=ROOT/'.local/pg/bin')
    cli.add_argument('--resources',type=Path,default=ROOT.parent/'OF_SF/OverField-Server/resources')
    cli.add_argument('--screenshots',type=Path)
    cli.add_argument('--api-only',action='store_true')
    main(cli.parse_args())
