"""Narrow real grants in the disposable Rust/Edge manager test realm."""
import secrets


def verify_workflows(page, port, request, token, password, login):
    js, wait = page.js, page.wait
    tabs = "Array.from(document.querySelectorAll('#workbench [role=tab]'),b=>b.textContent)"
    name, secret = "campaign-desk", secrets.token_urlsafe(20)

    def identity(path, data):
        status, result = request(port, "POST", "/admin/v1/operators" + path, token, data)
        assert status == 200, (path, status, result)
        return result["result"]

    def switch(username, pwd, route):
        page.click("#logout")
        wait(lambda: js("document.getElementById('workspace').hidden"))
        login(username, pwd)
        wait(lambda: js(f"!!document.querySelector('[data-nav={route}]')"))
        page.click(f"#operations [data-nav={route}]")
        page.route(route)

    def choose(label):
        page.click("#workbench [role=tab]", label)

    worker = identity("", dict(username=name, password=secret, operations=[
        "mail.send", "codes.issue", "notice.publish"
    ]))
    switch(name, secret, "rewards")
    assert js(tabs) == ["投递游戏邮件", "兑换码管理"]
    assert not js("!!document.querySelector('.picker-grid') || document.getElementById('workbench').innerText.includes('按昵称')")
    js("""(() => {
        const scope=document.querySelector('[name=scope]');
        scope.value='account'; scope.dispatchEvent(new Event('change'));
        document.querySelector('#workbench [name=username]').value='draft-recipient';
    })()""")
    page.click("#workbench button", "清空重写")
    wait(lambda: js("document.querySelector('#workbench [name=username]')?.value===''"))
    assert js("document.querySelector('[name=scope]').value==='account' && document.querySelector('#workbench [name=username]').required")
    js("""(() => {
        const scope=document.querySelector('[name=scope]');
        scope.value='existing'; scope.dispatchEvent(new Event('change'));
        const item = document.querySelector('[aria-label="物品编号"]');
        item.value='101'; item.form.requestSubmit();
        const label=document.querySelector('[name=title]');
        label.value='独立授权邮件'; label.dispatchEvent(new Event('input'));
        document.querySelector('[name=body]').value='授权与重复投递检查';
        const amount=document.querySelector('[data-count="101"]');
        amount.value='0'; amount.dispatchEvent(new Event('input'));
        label.form.requestSubmit();
    })()""")
    assert js("!document.querySelector('[data-count=\"101\"]').validity.valid")
    js("""(() => {
        const amount=document.querySelector('[data-count="101"]');
        amount.value='3'; amount.dispatchEvent(new Event('input'));
        const form=document.querySelector('[name=title]').form;
        form.requestSubmit(); form.requestSubmit();
    })()""")
    wait(lambda: js("document.getElementById('workbench').innerText.includes('邮件已登记投递')"))
    choose("兑换码管理")
    wait(lambda: js("!!document.querySelector('[name=code]')"))
    assert not js("!!document.querySelector('[aria-label=\"筛选兑换码\"]')")
    # An issuer without withdrawal permission cannot change the status of a
    # published code. Check both projections and the actual dispatch guard.
    assert js("""(async () => {
        const endpoint='/admin/v1/operations/codes.issue';
        const schema=(await (await fetch('/admin/v1/schema')).json()).result.operations['codes.issue'].inputSchema;
        const api=(await (await fetch('/admin/v1/openapi.json')).json()).paths[endpoint];
        const spec=api.post.requestBody.content['application/json'].schema;
        if (![schema,spec].every(s=>s.properties.update_settings && !s.properties.enabled)) return false;
        const result=await fetch(endpoint,{method:'POST',headers:{'Content-Type':'application/json'},
          body:JSON.stringify({code:'LIMITED_DESK',update_settings:true,revision:'0'.repeat(64),quota:0,
            per_player_limit:1,expires_at:null,enabled:false})});
        return result.status===403 && (await result.json()).error.code==='forbidden';
    })()""")
    js("""(() => {
        const code=document.querySelector('[name=code]');
        code.value='DRAFT42'; code.dispatchEvent(new Event('input'));
        const item=document.querySelector('[aria-label="物品编号"]');
        item.value='102'; item.form.requestSubmit();
    })()""")
    choose("投递游戏邮件")
    wait(lambda: js("document.querySelector('[name=title]')?.value===''"))
    choose("兑换码管理")
    wait(lambda: js("document.querySelector('[name=code]')?.value==='DRAFT42' && !!document.querySelector('[data-count=\"102\"]')"))
    page.click("#operations [data-nav=notices]")
    page.route("notices")
    assert js("!!document.getElementById('field-title') && !document.getElementById('field-images')")
    assert js("""(async () => {
        const read = async path => (await fetch('/admin/v1/' + path)).json();
        const schema = (await read('schema')).result.operations['notice.publish'].inputSchema;
        const path = (await read('openapi.json')).paths['/admin/v1/operations/notice.publish'];
        const spec = path.post.requestBody.content['application/json'].schema;
        return [schema, spec].every(s => s.properties.images.maxItems === 0);
    })()""")
    page.click("#operations [data-nav=granted]")
    page.route("granted")
    js("""(() => {
        const choice=document.querySelector('[aria-label="选择管理操作"]');
        choice.value='notice.publish'; choice.dispatchEvent(new Event('change'));
    })()""")
    assert not js("!!document.querySelector('[name=images]')")

    page.click("#logout")
    wait(lambda: js("document.getElementById('workspace').hidden"))
    worker = identity("/permissions", dict(username=name, revision=worker["revision"], operations=[
        "mail.list", "codes.list", "reports.list", "photos.list"
    ]))
    login(name, secret)
    wait(lambda: js("!!document.querySelector('[data-nav=rewards]')"))
    page.click("#operations [data-nav=rewards]")
    page.route("rewards")
    assert js(tabs) == ["投递历史", "兑换码管理"]
    assert js("document.getElementById('workbench').innerText.split('独立授权邮件').length===2")
    assert not js("document.getElementById('workbench').innerText.includes('复用模板')")
    choose("兑换码管理")
    wait(lambda: js("!!document.querySelector('[aria-label=\"筛选兑换码\"]')"))
    assert not js("!!document.querySelector('[name=code], .picker-grid, #workbench .danger-btn')")
    page.click("#global-refresh")
    page.route("rewards")
    assert js("!!document.querySelector('[aria-label=\"筛选兑换码\"]')")
    page.click("#operations [data-nav=moderation]")
    page.route("moderation")
    assert js(tabs) == ["玩家举报工单", "公开照片墙巡检"]
    page.click("#workbench button", "全部工单")
    wait(lambda: js("document.getElementById('workbench').innerText.includes('全部工单')"))
    choose("公开照片墙巡检")
    wait(lambda: js("document.getElementById('workbench').innerText.includes('公开照片墙记录')"))
    assert not js("!!document.querySelector('#workbench .danger-btn')")
    switch("root", password, "overview")
    identity("/delete", dict(username=name, revision=worker["revision"]))
    print("PASS independently delegated mail, draft quantities, issue/list access, notice images and moderation")
