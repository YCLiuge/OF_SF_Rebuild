"""Drive the shipped operator workbenches in Edge against a disposable Rust/PostgreSQL realm."""
import argparse
from contextlib import ExitStack, closing
from http.client import HTTPConnection
import json
import os
from pathlib import Path
import secrets
from shutil import copyfile
import subprocess
import sys
from tempfile import TemporaryDirectory
from time import monotonic, sleep
from urllib.request import urlopen
from zipfile import ZipFile

import websocket
from rust_manager_layout import EdgePage
from rust_scene_federation import ROOT, database, native_process, test_ports


def wait(check, seconds=35):
    deadline = monotonic() + seconds
    while monotonic() < deadline:
        try:
            if result := check():
                return result
        except (FileNotFoundError, ConnectionRefusedError):
            pass
        sleep(.10)
    raise AssertionError("Browser step timed out: " + str(check.__code__.co_consts))


def request(port, method, path, token=None, data=None):
    headers = {"Content-Type": "application/json"}
    if token:
        headers["Authorization"] = "Bearer " + token
    with closing(HTTPConnection("127.0.0.1", port, timeout=55)) as conn:
        conn.request(method, path, json.dumps(data) if data is not None else None, headers)
        response = conn.getresponse()
        return response.status, json.loads(response.read())


def verify_app_lifecycle(js):
    from admin_console_browser_checks import _nav

    assert js("document.querySelector('script[type=module]').pathname || "
              "new URL(document.querySelector('script[type=module]').src).pathname") == "/admin/app/main.js"
    assert js("performance.getEntriesByType('resource').every(e=>!e.name.includes('/features/') && !e.name.endsWith('/gacha.js'))")
    js("""window.originalFetch = window.fetch;
        window.fetch = async (input, options) => {
          if (String(input).endsWith('/operations/gacha.catalog')) {
            window.slowReadSignal = options.signal;
            await new Promise(resolve => {window.releaseRead = resolve});
            if (options.signal.aborted) throw options.signal.reason;
          }
          return window.originalFetch(input, options);
        };""")
    _nav(js, wait, "gacha")
    wait(lambda: js("typeof window.releaseRead==='function'"))
    _nav(js, wait, "players")
    wait(lambda: js("window.slowReadSignal.aborted && document.querySelector('[data-workbench=players]')?.getAttribute('aria-busy')==='false'"))
    js("window.fetch=window.originalFetch; window.releaseRead()")
    assert js("document.querySelector('#workbench .wb-view')?.dataset.workbench") == "players"
    assert js("document.getElementById('dirty-banner').hidden && location.hash==='#players'")
    js("history.back()")
    wait(lambda: js("!!document.querySelector('.gacha-card') && location.hash==='#gacha'"))
    js("history.forward()")
    wait(lambda: js("!!document.querySelector('[aria-label=\"搜索玩家\"]') && location.hash==='#players'"))
    old_time = js("performance.timeOrigin")
    js("setTimeout(()=>location.reload(),0);true")
    wait(lambda: js("performance.timeOrigin") != old_time and js("!!document.querySelector('[aria-label=\"搜索玩家\"]')"))
    resources = js("performance.getEntriesByType('resource').map(e=>new URL(e.name).pathname)")
    assert "/admin/v1/auth/session" in resources and "/admin/v1/workbenches" in resources and "/admin/v1/schema" in resources
    print("PASS native manifest, lazy workbenches, cancel stale route reads, back/forward and restored bookmark")


def verify_moderation(js, get, post, query):
    from admin_console_browser_checks import _nav, _change, _click_btn

    def contains(value):
        return js("document.querySelector('#workbench').textContent.includes(" + json.dumps(value) + ")")

    post("notice.publish", {"title": "browser-notice", "body": "draft"})
    query("""INSERT INTO of_native_notices(title,content,published)
        SELECT 'follow-up-' || n,'content',1700000000000 FROM generate_series(1,35) n""")
    _nav(js, wait, "notices")
    wait(lambda: contains("follow-up-35"))
    from rust_manager_banners import verify_browser
    verify_browser(js, wait, query)
    _click_btn(js, wait, "加载更早公告")
    wait(lambda: contains("browser-notice"))
    row = "Array.from(document.querySelectorAll('#workbench .world-row')).find(r=>r.textContent.includes('browser-notice'))"
    js(row + ".querySelector('button').click()")
    wait(lambda: js("document.getElementById('field-body')?.value==='draft'"))
    _change(js, "#field-body", "edited")
    _click_btn(js, wait, "保存公告修改")
    wait(lambda: js("!document.getElementById('field-body')"))
    js(row + ".querySelectorAll('button')[1].click()")
    wait(lambda: not contains("browser-notice"))
    assert query("SELECT content FROM of_native_notices WHERE title='browser-notice' AND NOT active") == ["edited"]

    low = 2**53 + 101
    query("""INSERT INTO of_native_players(uid,slot,username,name,name_key,salt,verifier)
        VALUES (600000001,'r1','r1','Reporter','reporter','',''),(600000002,'r2','r2','Target','target','','')""")
    query(f"""INSERT INTO of_native_photos(code,owner,activity,posted,name,title,tag1,tag2,tag3,snapshot,fingerprint)
        SELECT {low}+i,600000002,1,1700000000000,'Target','photo-'||i,'','','','',convert_to(i::text,'UTF8')
        FROM generate_series(0,44) i""")
    query(f"""INSERT INTO of_native_reports(reporter,target,category,channel,content,reason,photo)
        VALUES (600000001,600000002,8,0,'','photo report',{low})""")
    _nav(js, wait, "moderation")
    wait(lambda: contains("600000001"))
    assert all(contains(label) for label in ("Reporter", "Target", str(low)))
    _click_btn(js, wait, "下架照片并结单")
    wait(lambda: contains("没有待处理的玩家举报"))
    assert get("reports.list?resolved=true")["reports"][0]["photo_text"] == str(low)
    assert [r["code"] for r in get(f"photos.list?before={low+2}&limit=2")["photos"]] == [low + 1]
    _click_btn(js, wait, "公开照片墙巡检")
    wait(lambda: contains("photo-44"))
    _click_btn(js, wait, "查看更早照片")
    wait(lambda: contains("photo-1"))
    _click_btn(js, wait, "返回最新")
    wait(lambda: contains("photo-44"))


def verify_duty_and_delegation(page, manager, token, password, login):
    js=page.js
    def request_op(method,path,body=None):
        code,response=request(manager,method,path,token,body)
        assert code==200,(path,code,response)
        return response["result"]
    page.click("#operations [data-nav=settings]")
    page.route("settings")
    home_limit = """document.querySelector('[aria-label="私人家园基础承载力（点）"]')"""
    wait(lambda: js(f"{home_limit}?.value==='0'"))
    js("""(()=>{
      const home=document.querySelector('[aria-label="私人家园基础承载力（点）"]');
      home.value='1000000';home.dispatchEvent(new Event('input'));
      const limit=document.querySelector('[aria-label="公共频道默认家具承载力（点）"]');
      limit.value='8000';limit.dispatchEvent(new Event('input'));
      const channel=document.querySelector('[aria-label="频道编号"]');
      channel.closest('details').open=true;
      channel.value='1';
      document.querySelector('[aria-label="公共地图"]').value='1000';
      document.querySelector('[aria-label="覆盖承载力"]').value='9000';
      channel.form.requestSubmit();
    })()""")
    wait(lambda: js("document.querySelector('[aria-label=\"移除地图 1000 频道 1 的覆盖\"]') !== null"))
    page.click("#workbench button","保存下次启动参数 (3 项变更)")
    wait(lambda: request_op("GET","/admin/v1/operations/rules.get")["public_furniture_point_overrides"].get("1000",{}).get("1")==9000)
    wait(lambda: js("document.querySelector('[aria-label=\"公共频道默认家具承载力（点）\"]')?.value==='8000'"))
    wait(lambda: js(f"{home_limit}?.value==='1000000'"))
    saved = request_op("GET","/admin/v1/operations/rules.get")
    assert saved["public_furniture_point_limit"] == 8000
    assert saved["home_furniture_point_limit"] == 1_000_000 and saved["home_furniture_limit"] == 0
    assets=request_op("GET","/admin/v1/operations/resources.catalog")["feature_assets"]
    assert assets["available"] and assets["file_count"]>=8
    assert js("document.querySelectorAll('.feature-assets .asset-pack ul').length")==len(assets["packs"])
    js("window.confirm=()=>true")
    page.click(".feature-assets button","从服务器目录发布")
    wait(lambda: js("document.querySelector('.feature-assets [role=status]')?.textContent.includes('最新清单')"))
    page.click("#operations [data-nav=duty]")
    page.route("duty")
    for tab in ("封禁管理","操作审计","维护开关"):
        page.click("#workbench [role=tab]",tab)
        wait(lambda: js("document.querySelector('#workbench section')?.getAttribute('aria-busy')==='false'"))
    page.click("#workbench button","开启维护")
    page.route("granted")
    assert js("document.querySelector('[name=enabled]').value==='true' && !!document.querySelector('[name=revision]').value")
    delegated_password=secrets.token_urlsafe(20)
    child_password=secrets.token_urlsafe(20)
    request_op("POST","/admin/v1/operators",{"username":"dispatch-lead","password":delegated_password,
                                              "operations":["operators.create","operators.delete","realm.status"]})
    page.click("#logout")
    wait(lambda: js("document.getElementById('workspace').hidden"))
    login("dispatch-lead",delegated_password)
    wait(lambda: js("!!document.querySelector('[data-nav=operators]')"))
    page.click("#operations [data-nav=operators]")
    page.route("operators")
    assert js("document.querySelector('.operator-create').open && document.querySelector('.operator-choice').hidden")
    page.click(".initial-grants summary")
    page.click('.initial-grants [data-permission="realm.status"]')
    assert js("document.querySelectorAll('.initial-grants [data-permission]').length===3")
    assert js("document.querySelector('.initial-grants [data-permission=\"operators.delete\"]').innerText.includes('删除自己创建')")
    for sel,value in (("username","dispatch-child"),("password",child_password)):
        page.click(f".operator-create [name={sel}]")
        page.command("Input.insertText",{"text":value})
    page.click(".operator-create [type=submit]")
    wait(lambda: js("document.querySelector('.operator-choice select')?.value==='dispatch-child'"))
    assert js("document.querySelectorAll('.operator-choice option').length===1 && !document.querySelector('.operator-editor .solid-btn')")
    accounts=request_op("GET","/admin/v1/operators")["accounts"]
    assert next(a for a in accounts if a["username"]=="dispatch-child")["operations"]==["realm.status"]
    page.click(".operator-editor button","删除管理员")
    wait(lambda: js("document.querySelector('.operator-choice').hidden"))
    assert all(a["username"]!="dispatch-child" for a in request_op("GET","/admin/v1/operators")["accounts"])
    page.click("#logout")
    wait(lambda: js("document.getElementById('workspace').hidden"))
    login("root",password)
    wait(lambda: js("document.querySelector('[data-nav=overview]') !== null"))
    page.click("#operations [data-nav=operators]")
    page.route("operators")
    js("(()=>{const choice=document.querySelector('.operator-choice select');choice.value='root';choice.dispatchEvent(new Event('change'));})()")
    assert js("!document.querySelector('.operator-editor button')")
    page.click("#operations [data-nav=overview]")
    page.route("overview")
    print("PASS workbench action context, delegated creation and deletion, and root protection in Edge")


def verify_subpages(js, get, page):
    from admin_console_browser_checks import _nav, _change, _click_btn

    _nav(js, wait, "world")
    _click_btn(js, wait, "广场布景")
    toggle = '#workbench [role=switch][aria-label="万圣节布景"]'
    wait(lambda: js(f"document.querySelector('{toggle}')?.getAttribute('aria-checked')==='false'"))
    page.fits("plaza scenery")
    page.screenshot("plaza-scenery")
    original = get("plaza.get")
    for state in (True, False):
        wait(lambda: js(f"document.querySelector('{toggle}')?.disabled===false"))
        js(f"document.querySelector('{toggle}').click()")
        _click_btn(js, wait, "保存布景")
        wait(lambda: get("scenery.get")["halloween"] is state)
        wait(lambda: js(f"document.querySelector('{toggle}')?.getAttribute('aria-checked')==='{str(state).lower()}'"))
        assert get("plaza.get") == original
    print("PASS plaza decoration off/on/off without stage changes")
    _click_btn(js, wait, "广场烟花")
    wait(lambda: js("!!document.querySelector('#workbench input[type=time]')"))
    _change(js, "#workbench .field-grid select", "daily", "change")
    _change(js, "#workbench input[type=time]", "21:17")
    _change(js, "#workbench input[type=number]", "7")
    js("window.confirm=()=>false;document.querySelector('[data-nav=rewards]').click()")
    assert js("location.hash==='#world' && !document.getElementById('dirty-banner').hidden")
    js("window.confirm=()=>true")
    _click_btn(js, wait, "保存烟花设置")
    wait(lambda: get("fireworks.get").get("start") == "21:17")
    assert get("fireworks.get")["minutes"] == 7
    wait(lambda: js("!!document.querySelector('.show-slot')"))
    _click_btn(js,wait,"添加时段")
    _change(js,".show-slot:nth-child(2) input[type=time]","23:57")
    _change(js,".show-slot:nth-child(2) input[type=number]","8")
    assert js("document.querySelector('.show-slot:nth-child(2) output').textContent")=="次日 00:05"
    _click_btn(js,wait,"保存烟花设置")
    wait(lambda: len(get("fireworks.get").get("windows",[]))==2)
    wait(lambda: js("document.querySelectorAll('.show-slot').length===2 && document.querySelector('.show-slot:nth-child(2) input').value==='23:57'"))
    _nav(js, wait, "rewards")
    _click_btn(js, wait, "全物品图鉴")
    wait(lambda: js("!!document.querySelector('#workbench tbody tr') && !!document.querySelector('[aria-label=\"物品分类\"]')"))
    js("document.querySelector('#workbench tbody tr button').click()")
    wait(lambda: js("document.querySelector('#workbench [aria-selected=true]').textContent==='投递游戏邮件'"))


def verify_exact_gm(js, post, query):
    from admin_console_browser_checks import _nav, _change, _click_btn

    query("""INSERT INTO of_native_players(uid,slot,username,name,name_key,salt,verifier,level,world_selected,last_join)
        VALUES (600000003,'r3','browser-gm','BrowserGM','browsergm','','',37,4,1700000000)""")
    query("INSERT INTO of_native_homes(uid,likes) VALUES (600000003,812)")
    post("gm.grant", {"username": "browser-gm"})
    js("""window.directoryFetch = window.fetch;
        window.fetch = async (input, options) => {
          const response = await window.directoryFetch(input, options);
          if (!String(input).includes('/operations/accounts.list')) return response;
          const body = await response.text();
          await new Promise(resolve=>window.releaseDirectoryList=resolve);
          if (options.signal?.aborted) throw options.signal.reason;
          return new Response(body,{status:response.status,headers:response.headers});
        }""")
    _nav(js, wait, "players")
    wait(lambda: js("typeof window.releaseDirectoryList==='function'"))
    _change(js, 'select[aria-label="精确查找方式"]', "uid", "change")
    _change(js, 'input[aria-label="搜索玩家"]', "600000003")
    _click_btn(js, wait, "查询")
    rows = "document.querySelectorAll('#workbench .data-table tbody tr')"
    wait(lambda: js(f"{rows}.length===1 && {rows}[0].textContent.includes('browser-gm')"))
    js("window.fetch=window.directoryFetch;window.releaseDirectoryList();"
       "new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve)))")
    assert js(f"{rows}.length===1 && {rows}[0].textContent.includes('browser-gm')")
    cells = js(f"Array.from({rows}[0].cells,c=>c.innerText)")
    assert cells[2] == "Lv.37 · W4" and cells[3] == "812" and "撤 GM" in cells[-1], cells
    _click_btn(js, wait, "管理账号")
    _click_btn(js, wait, "一键满生活等级")
    wait(lambda: query("SELECT count(*) FROM of_native_life_base WHERE uid=600000003 AND level=10") == ["5"])


def verify_filtered_paging(js, query):
    from admin_console_browser_checks import _nav, _change, _click_btn

    query("""INSERT INTO of_native_players(slot,username,name,name_key,salt,verifier,last_join)
        SELECT n,n,n,n,'','',CASE WHEN i=32 THEN 0 ELSE 1700000000 END
        FROM generate_series(1,32) i, LATERAL (SELECT 'test-page-'||lpad(i::text,2,'0') n) names""")
    _nav(js, wait, "players")
    wait(lambda: js("!!document.querySelector('input[aria-label=\"搜索玩家\"]')"))
    _change(js, 'select[aria-label="精确查找方式"]', "auto", "change")
    _change(js, 'input[aria-label="搜索玩家"]', "test-page-")
    _click_btn(js, wait, "查询")
    wait(lambda: js("document.querySelectorAll('#workbench tbody tr').length===30"))
    _click_btn(js, wait, "未建角")
    wait(lambda: js("document.querySelector('#workbench').textContent.includes('本页没有符合筛选条件的账号')"))
    _click_btn(js, wait, "下一页")
    wait(lambda: js("document.querySelectorAll('#workbench tbody tr').length===1 && "
                    "document.querySelector('#workbench tbody').textContent.includes('test-page-32')"))


def legacy_locations():
    return (ROOT.parent / "OverField-Server", ROOT.parent / "OF_SF" / "OverField-Server")


def exercise(args):
    locations = legacy_locations()
    legacy = args.legacy or next((path for path in locations if (path / "resources").is_dir()), locations[0])
    legacy = legacy.resolve()
    sources = next((path for path in (*locations, legacy)
                    if (path / "tests/admin_console_browser_checks.py").is_file()), None)
    if sources is None:
        raise SystemExit("Missing the original browser contract tests. Keep the sibling OverField-Server source checkout.")
    if not (legacy / "resources").is_dir() or (not args.accounts_only and
            not (legacy / "resources/operator/gacha-cards.zip").is_file()):
        raise SystemExit(f"Missing original game resources under {legacy}. Pass --legacy PATH to a complete original server directory.")
    sys.path.insert(0, str(sources / "tests"))
    from admin_console_browser_checks import verify, verify_password_reset, _nav, _change, _click_btn
    http, game, manager = test_ports(3)
    origin = f"http://127.0.0.1:{manager}/admin/"
    token, password = secrets.token_urlsafe(32), secrets.token_urlsafe(24)
    browser = args.browser or Path(os.environ["ProgramFiles(x86)"]) / "Microsoft/Edge/Application/msedge.exe"
    with ExitStack() as stack:
        realm, query = stack.enter_context(database())
        operators, _ = stack.enter_context(database())
        env = dict(os.environ, OFSF_DATABASE_URL=realm, OFSF_OPERATOR_DATABASE_URL=operators,
                   OF_ADMIN_TOKEN=token, OF_ADMIN_PORT=str(manager), OFSF_ADMIN_INITIAL_PASSWORD=password,
                   OF_ACCOUNT_REGISTRATION="open", OFSF_REQUIRE_ACCOUNT_CHALLENGE="0")
        stack.enter_context(native_process(args.binary.resolve(), legacy / "resources", env, http, game))
        if args.desktop:
            standalone_dir = Path(stack.enter_context(TemporaryDirectory(prefix="standalone-manager-")))
            desktop = standalone_dir / "OF_SF_Manager.exe"
            copyfile(args.desktop.resolve(), desktop)
            probe = subprocess.run([desktop, "--probe", origin], cwd=standalone_dir, capture_output=True, timeout=15)
            assert probe.returncode == 0, probe.stderr.decode("utf8", "replace")
            if args.desktop_window:
                from windows_manager_client import native_dialogs
                native_dialogs(desktop, origin)
        profile = Path(stack.enter_context(TemporaryDirectory(prefix="rust-manager-edge-", ignore_cleanup_errors=True)))
        edge = subprocess.Popen([browser, "--headless=new", "--disable-gpu", "--no-first-run",
            "--no-default-browser-check", "--disable-background-networking", "--remote-debugging-port=0",
            "--remote-debugging-address=127.0.0.1", "--user-data-dir=" + str(profile),
            "--window-size=1360,900", "about:blank"], creationflags=subprocess.CREATE_NO_WINDOW,
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        stack.callback(lambda: edge.poll() is None and (edge.terminate(), edge.wait(10)))
        def debugging_port():
            try:
                lines = (profile / "DevToolsActivePort").read_text(encoding="ascii").splitlines()
            except PermissionError:
                # On Windows Edge can briefly hold the file exclusively while publishing its port.
                return None
            return lines[0] if lines and lines[0].isdecimal() else None
        port = wait(debugging_port)
        def target():
            with urlopen(f"http://127.0.0.1:{port}/json/list", timeout=2) as response:
                return next((p["webSocketDebuggerUrl"] for p in json.load(response) if p["url"] == "about:blank"), None)
        ws = stack.enter_context(closing(websocket.create_connection(wait(target), suppress_origin=True, timeout=35)))
        seq = 0
        def command(method, params):
            nonlocal seq
            seq += 1
            ws.send(json.dumps(dict(id=seq, method=method, params=params)))
            while True:
                data = json.loads(ws.recv())
                if data.get("id") == seq:
                    assert "error" not in data, data.get("error")
                    return data["result"]
        def js(expr):
            out = command("Runtime.evaluate", dict(expression=expr, returnByValue=True, awaitPromise=True))
            assert "exceptionDetails" not in out, out.get("exceptionDetails", {}).get("exception", {}).get("description")
            return out["result"].get("value")
        command("Page.enable", {})
        command("Page.navigate", {"url": origin})
        page = EdgePage(command, js, wait, args.screenshots)
        def op(method, name, data=None):
            status, reply = request(manager, method, "/admin/v1/operations/" + name, token, data)
            assert status == 200, (name, reply)
            return reply["result"]
        def get(name):
            return op("GET", name)
        def post(name, data):
            return op("POST", name, data)
        def player(name, data):
            return request(http, "POST", "/local/v1/accounts/" + name, data=data)
        def login(username, secret):
            js("document.getElementById('admin-username').value=" + json.dumps(username)
               + ";document.getElementById('admin-password').value=" + json.dumps(secret)
               + ";document.getElementById('login').requestSubmit()")
        wait(lambda: js("document.body?.dataset.ready==='1'"))
        page.login_layout()
        page.switch_realm(origin, "#open-server")
        login("root", password)
        wait(lambda: js("document.getElementById('live-pill-text').textContent.includes('运行中')"))
        if args.banners_only:
            from rust_manager_banners import verify_browser
            from admin_console_browser_checks import _nav
            js('window.confirm=()=>true')
            _nav(js,wait,'notices')
            page.route('notices')
            verify_browser(js, wait, query)
            print('PASS Edge game banner immediate, Beijing scheduled, cancellation and update warning')
            return
        page.route("overview")
        try:
            if args.visual_metrics:
                from manager_visual_metrics import measure
                measure(page, args.visual_metrics)
                return
            if args.accounts_only:
                js("window.confirm=()=>true")
                verify_password_reset(js, wait, player)
                verify_exact_gm(js, post, query)
                print("PASS browser account reset, GM grant, profile update, deletion, targeted profession levels and exact player lookup")
                return
            verify_app_lifecycle(js)
            code, response = request(manager, "GET", "/admin/v1/schema", token)
            assert code == 200
            page.verify_shell(response["result"]["operations"])
            verify_duty_and_delegation(page,manager,token,password,login)
            from manager_workflows_browser import verify_workflows
            verify_workflows(page, manager, request, token, password, login)
            from manager_telemetry_browser import verify_sample
            verify_sample(page, moderator=True)
            verify(js, wait, get, post)
            from manager_rewards_browser_checks import verify_reward_workflows
            verify_reward_workflows(js, wait, get, post, query)
            verify_subpages(js, get, page)
            referenced = {b["image"] for b in get("gacha.catalog")["banners"] if b["image"]}
            with ZipFile(legacy / "resources/operator/gacha-cards.zip") as gallery:
                for image in referenced:
                    with urlopen(f"http://127.0.0.1:{manager}{image}", timeout=3) as response:
                        assert response.getheader("Content-Type") == "image/webp"
                        assert response.read() == gallery.read(image.rsplit("/", 1)[1])
            verify_password_reset(js, wait, player)
            verify_moderation(js, get, post, query)
            verify_exact_gm(js, post, query)
            verify_filtered_paging(js, query)
            _nav(js, wait, "overview")
            wait(lambda: js("document.querySelector('.runtime-strip')?.textContent.includes('PostgreSQL')"))
            for view, selector, button in (("overview", 'input[aria-label="最大同时连接数"]', "应用上限"),
                                           ("settings", "#field-limit", "更新连接上限")):
                _nav(js, wait, view)
                if view == "overview":
                    _click_btn(js, wait, "调整连接上限")
                wait(lambda: js(f"!!document.querySelector({json.dumps(selector)})"))
                _change(js, selector, "16384")
                _click_btn(js, wait, button)
                wait(lambda: get("capacity.get")["limit"] == 16384)
                post("capacity.set", {"limit": 4096})
            viewer_password = secrets.token_urlsafe(24)
            def operator_accounts():
                code, result = request(manager, "GET", "/admin/v1/operators", token)
                assert code == 200
                return result["result"]["accounts"]
            created = page.create_viewer("observatory", viewer_password, operator_accounts)
            js("document.getElementById('logout').click()")
            wait(lambda: js("document.getElementById('workspace').hidden"))
            login("observatory", viewer_password)
            wait(lambda: js("!!document.querySelector('[data-nav=overview]')"))
            _nav(js, wait, "overview")
            wait(lambda: js("!!document.querySelector('.runtime-strip')"))
            assert js("!document.querySelector('.cap-editor,.quick-chip,.kpi-cell.interactive') && "
                      "!document.querySelector('#workbench').textContent.includes('近期活跃角色')")
            verify_sample(page, moderator=False)
            js("document.getElementById('cmd-trigger').click()")
            assert js("!document.getElementById('cmd-modal').hidden && !document.getElementById('cmd-list').textContent.includes('投递全服')")
            js("document.getElementById('cmd-close').click()")
            code, changed = request(manager, "POST", "/admin/v1/operators/permissions", token, {
                "username": "observatory", "operations": ["realm.status"], "revision": created["revision"]})
            assert code == 200
            js("document.getElementById('global-refresh').click()")
            wait(lambda: js("document.getElementById('workspace').hidden"))
            login("observatory", viewer_password)
            wait(lambda: js("document.querySelector('[data-workbench=granted]')?.getAttribute('aria-busy')==='false'"))
            assert js("Array.from(document.querySelectorAll('[data-nav]'),n=>n.dataset.nav)") == ["granted"]
            assert js("Array.from(document.querySelector('[aria-label=\"选择管理操作\"]').options,n=>n.value)") == ["realm.status"]
            page.granted_read()
            code, _ = request(manager, "POST", "/admin/v1/operators/permissions", token, {
                "username": "observatory", "operations": ["accounts.find"], "revision": changed["result"]["revision"]})
            assert code == 200
            js("document.getElementById('logout').click()")
            wait(lambda: js("document.getElementById('workspace').hidden"))
            login("observatory", viewer_password)
            wait(lambda: js("!!document.querySelector('[data-nav=players]')"))
            _nav(js, wait, "players")
            wait(lambda: js("!!document.querySelector('input[aria-label=\"搜索玩家\"]')"))
            _change(js, 'select[aria-label="精确查找方式"]', "uid", "change")
            _change(js, 'input[aria-label="搜索玩家"]', "600000003")
            _click_btn(js, wait, "查询")
            wait(lambda: js("document.querySelector('#workbench tbody')?.textContent.includes('browser-gm')"))
            buttons = js("Array.from(document.querySelectorAll('#workbench tbody button'),b=>b.textContent)")
            assert all(label not in buttons for label in ("授 GM", "撤 GM", "重置密码", "管理账号", "发邮件", "一键满生活等级")), buttons
            print("PASS Rust console browser login, events, plaza, blessings, recruitment artwork and settings, mail, codes, account management, notice edit/withdraw, moderation with 64-bit photo IDs, two 16,384-capacity editors and read-only overview permissions")
        except BaseException:
            print("Browser state:", js("({view:document.querySelector('[aria-current=true]')?.dataset.nav,"
                  "status:document.getElementById('status')?.innerText,body:document.querySelector('#workbench')?.innerText?.slice(-400)})"), file=sys.stderr)
            raise


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--browser", type=Path, help="Headless Chromium browser (defaults to Edge)")
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--legacy", type=Path, help="Complete original server directory containing resources/ (auto-detects sibling source or OverField-Server)")
    parser.add_argument("--desktop", type=Path, help="Also probe the real Rust manager with the Windows EXE")
    parser.add_argument("--desktop-window", action="store_true", help="Click the desktop Connect button and verify the real Edge login form")
    parser.add_argument("--accounts-only", action="store_true")
    parser.add_argument("--banners-only", action="store_true", help="Verify the immediate, scheduled and update-warning workbench controls")
    parser.add_argument("--visual-metrics", type=Path, help="Measure mobile light/dark computed contrast and target sizes into a JSON report")
    parser.add_argument("--screenshots", type=Path, help="Save desktop and mobile Edge viewport PNGs from the disposable test realm")
    exercise(parser.parse_args())
