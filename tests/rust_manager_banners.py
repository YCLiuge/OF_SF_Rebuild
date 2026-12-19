"""Verify game frames, permission boundaries and durability on an isolated native realm."""
from concurrent.futures import ThreadPoolExecutor
from time import monotonic, sleep, time
from uuid import uuid4


def verify_browser(js, wait, query):
    from admin_console_browser_checks import _change, _click_btn
    assert js("document.getElementById('publish-banners').hidden")
    assert js("!document.querySelector('#publish-banners form')")
    _click_btn(js, wait, '游戏横幅')
    field = 'input[placeholder="输入玩家在游戏内看到的横幅文字"]'
    wait(lambda: js("!!document.querySelector('input[type=datetime-local]')"))
    _change(js, field, '浏览器即时横幅')
    _click_btn(js, wait, '登录公告')
    assert js("document.getElementById('publish-banners').hidden")
    assert js("!document.getElementById('publish-notices').hidden")
    _click_btn(js, wait, '游戏横幅')
    assert js("document.querySelector('#publish-banners input').value==='浏览器即时横幅'")
    _click_btn(js, wait, '提交横幅')
    wait(lambda: query("SELECT state FROM of_native_banners WHERE message='浏览器即时横幅'") == ['sent'])
    _change(js, field, '浏览器定时横幅')
    js("var mode=document.querySelector('input[type=datetime-local]').closest('form').querySelector('select'); mode.value='later';mode.dispatchEvent(new Event('change'))")
    _change(js, 'input[type=datetime-local]', '2099-12-01T18:35')
    _click_btn(js, wait, '提交横幅')
    wait(lambda: js("Array.from(document.querySelectorAll('#workbench .world-row')).some(r=>r.textContent.includes('浏览器定时横幅'))"))
    assert query("SELECT scheduled_for::text FROM of_native_banners WHERE message='浏览器定时横幅'") == query("SELECT extract(epoch from '2099-12-01 18:35+08'::timestamptz)::bigint::text")
    js("Array.from(document.querySelectorAll('#workbench .world-row')).find(r=>r.textContent.includes('浏览器定时横幅')).querySelector('button').click()")
    wait(lambda: query("SELECT state FROM of_native_banners WHERE message='浏览器定时横幅'") == ['cancelled'])
    _click_btn(js, wait, '发送两分钟更新预告')
    wait(lambda: query('SELECT count(*) FROM of_native_update_warning') == ['1'])
    _click_btn(js, wait, '版本分发')
    assert js("!document.getElementById('publish-releases').hidden")
    _click_btn(js, wait, '登录公告')


def history(op, owner):
    status, data, _ = op('banner.list', token=owner)
    assert status == 200, data
    return data['result']['banners']


def await_state(op, owner, record, state):
    deadline = monotonic() + 10
    while monotonic() < deadline:
        result = next(row for row in history(op, owner) if row['id'] == record)
        if result['state'] == state:
            return result
        sleep(.08)
    raise AssertionError(f'Banner {record} did not reach {state}')


def take_banner(player):
    from test_game_realm import next_msg
    from local_game_service import MsgId, pb
    notice = next_msg(player.stream, MsgId.GmNotice, pb.GmNotice)
    assert notice.status == 1 and len(notice.notice) == 1
    return notice.notice[0]


def exercise(op, owner, worker, player):
    immediate = dict(operation_id=uuid4().hex, message='即时横幅')
    for name, body in [('banner.list', None), ('banner.publish', immediate), ('banner.cancel', {'id':'1'})]:
        assert op(name, body, cookie=worker)[0] == 403
    with ThreadPoolExecutor(max_workers=4) as clients:
        replies = list(clients.map(lambda _: op('banner.publish', immediate, token=owner), range(4)))
    assert all(status == 200 for status, _, _ in replies), replies
    ids = {data['result']['id'] for _, data, _ in replies}
    assert len(ids) == 1 and take_banner(player) == immediate['message']
    record = ids.pop()
    assert await_state(op, owner, record, 'sent')['recipients'] == 1
    assert op('banner.cancel', {'id':record}, token=owner)[0] == 409
    assert op('banner.publish', dict(immediate, message='changed'), token=owner)[0] == 409
    assert op('banner.publish', dict(operation_id=uuid4().hex, message='past', scheduled_for=1), token=owner)[0] == 400
    scheduled = dict(operation_id=uuid4().hex, message='定时横幅', scheduled_for=int(time()) + 3)
    cancelled = dict(scheduled, operation_id=uuid4().hex, message='撤销横幅', scheduled_for=int(time()) + 2)
    cancel_id = op('banner.publish', cancelled, token=owner)[1]['result']['id']
    for _ in range(2):
        assert op('banner.cancel', {'id':cancel_id}, token=owner)[1]['result']['state'] == 'cancelled'
    pending = op('banner.publish', scheduled, token=owner)[1]['result']
    assert pending['state'] == 'pending'
    assert take_banner(player) == scheduled['message'] and time() >= scheduled['scheduled_for']
    assert await_state(op, owner, pending['id'], 'sent')['rejected'] == 0
    assert op('banner.publish', scheduled, token=owner)[1]['result']['id'] == pending['id']
    page = op('banner.list?before=' + pending['id'] + '&limit=1',token=owner)[1]['result']
    assert page['has_more'] and page['banners'][0]['id'] == cancel_id


def verify_stop(op, owner, server, player):
    started = monotonic()
    assert op('realm.stop', {}, token=owner)[1]['result'] == {'requested':True}
    message = take_banner(player)
    assert '2 分钟' in message and '关闭' in message, message
    assert op('realm.stop', {}, token=owner)[1]['result'] == {'requested':True}
    assert op('realm.status', token=owner)[0] == 200
    assert server.wait(timeout=145) == 0 and monotonic() - started >= 119.5
