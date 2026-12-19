"""Exercise the publication workbench through real Edge, HTTP and isolated PostgreSQL."""
import argparse
from contextlib import ExitStack, closing, contextmanager, suppress
from hashlib import sha256
import json
import os
from pathlib import Path
import secrets
import shutil
import subprocess
from tempfile import TemporaryDirectory
from time import sleep, time
from unittest.mock import patch
from urllib.request import ProxyHandler, build_opener
from uuid import uuid4

import websocket
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec, utils
from rust_manager_browser import request, wait
from rust_manager_layout import EdgePage
from rust_mod_publish import fetch, serving
from rust_scene_federation import ROOT, database, native_process, test_ports


@contextmanager
def isolated_postgres(pg_bin):
    # Inherit the build folder's ACL for the Windows initdb restricted child.
    parent = (ROOT / "target/tmp").resolve()
    if not parent.is_relative_to(ROOT):
        raise ValueError("Use a project-local temporary build directory")
    parent.mkdir(parents=True, exist_ok=True)
    stage = parent / ("manager-mod-pg-" + uuid4().hex)
    stage.mkdir()
    data = stage / "db"
    env = {key: value for key, value in os.environ.items()
           if not key.upper().startswith(("OF_", "OFSF_", "PG"))}
    env.update(NO_PROXY="localhost,127.0.0.1", OFSF_TEST_LIBPQ=str(pg_bin / "libpq.dll"))

    def pg(command, *args):
        subprocess.run([pg_bin / (command + ".exe"), "-D", data, *args], check=True, timeout=60,
                       stdout=subprocess.DEVNULL, env=env, creationflags=subprocess.CREATE_NO_WINDOW)

    try:
        port, = test_ports(1)
        password = secrets.token_hex(24)
        bootstrap = stage / "bootstrap"
        bootstrap.write_text(password + "\n", encoding="ascii")
        pg("initdb", "-U", "manager_test", "--encoding=UTF8", "--locale=C", "--auth=scram-sha-256",
           "--pwfile", bootstrap, "--no-sync")
        bootstrap.unlink()
        pg("pg_ctl", "-l", stage / "postgres.log", "-w", "-t", "30", "-o", f"-h 127.0.0.1 -p {port} -F", "start")
        env["OFSF_DATABASE_URL"] = f"postgresql://manager_test:{password}@127.0.0.1:{port}/postgres"
        with patch.dict(os.environ, env, clear=True):
            yield
    finally:
        if (data / "postmaster.pid").exists():
            pg("pg_ctl", "-m", "fast", "-w", "stop")
        if stage.resolve() == stage and stage.parent == parent and stage.name.startswith("manager-mod-pg-"):
            shutil.rmtree(stage)


@contextmanager
def edge_page(origin, screenshots):
    browser = Path(os.environ["ProgramFiles(x86)"]) / "Microsoft/Edge/Application/msedge.exe"
    with ExitStack() as stack:
        profile = Path(stack.enter_context(TemporaryDirectory(prefix="manager-mod-edge-", ignore_cleanup_errors=True)))
        env = {k: v for k, v in os.environ.items() if not k.startswith(("OF_", "OFSF_"))}
        edge = subprocess.Popen([browser, "--headless=new", "--disable-gpu", "--no-first-run",
            "--no-default-browser-check", "--disable-background-networking", "--disable-sync", "--no-proxy-server",
            "--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1", "--remote-debugging-port=0",
            "--remote-debugging-address=127.0.0.1", "--user-data-dir=" + str(profile),
            "--window-size=1440,920", origin], env=env, creationflags=subprocess.CREATE_NO_WINDOW,
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        stack.callback(lambda: edge.poll() is None and (edge.terminate(), edge.wait(10)))

        def target():
            try:
                port = (profile / "DevToolsActivePort").read_text(encoding="ascii").splitlines()[0]
            except (PermissionError, IndexError):
                return None
            with build_opener(ProxyHandler({})).open(f"http://127.0.0.1:{int(port)}/json/list", timeout=3) as response:
                return next((p["webSocketDebuggerUrl"] for p in json.load(response) if p["url"] == origin), None)

        ws = stack.enter_context(closing(websocket.create_connection(wait(target), suppress_origin=True, timeout=12)))
        serial = 0

        def command(method, params):
            nonlocal serial
            serial += 1
            ws.send(json.dumps(dict(id=serial, method=method, params=params)))
            while True:
                reply = json.loads(ws.recv())
                if reply.get("id") == serial:
                    assert "error" not in reply, method
                    return reply["result"]

        def js(expression):
            result = command("Runtime.evaluate", dict(expression=expression, returnByValue=True, awaitPromise=True))
            assert "exceptionDetails" not in result, result.get("exceptionDetails", {}).get("text")
            return result["result"].get("value")

        try:
            wait(lambda: js("document.body?.dataset.ready==='1'"))
            yield EdgePage(command, js, wait, screenshots)
        finally:
            # Edge may relaunch itself, leaving Popen attached to its bootstrapper.
            with suppress(websocket.WebSocketException, OSError):
                command("Browser.close", {})
            sleep(.6)  # Let the relaunched browser release the profile's SQLite handles.


TABS = {"notices": "登录公告", "banners": "游戏横幅", "releases": "版本分发", "delivery": "下载限速", "mods": "受管 Mod"}


def check_tabs(page, allowed):
    actual = page.js("""Array.from(document.querySelectorAll('.notice-tabs [role=tab]'),
        b=>[b.getAttribute('aria-controls'),b.textContent.trim()])""")
    assert actual == [["publish-" + name, TABS[name]] for name in allowed], actual


def visible(page, name):
    return page.js("""(id=>{
        const tabs=Array.from(document.querySelectorAll('.notice-tabs [role=tab]'));
        return tabs.length>0 && tabs.every(tab=>{
            const panel=document.getElementById(tab.getAttribute('aria-controls'));
            const active=panel?.id===id;
            return panel?.getAttribute('aria-labelledby')===tab.id &&
                tab.getAttribute('aria-selected')===String(active) && tab.tabIndex===(active?0:-1) &&
                panel.hidden!==active && (panel.getClientRects().length>0)===active;
        }) && document.getElementById(id)?.hidden===false;
    })(""" + json.dumps("publish-" + name) + ")")


def tab(page, name):
    page.click("#publish-" + name + "-tab")
    wait(lambda: visible(page, name))


def unconfigured(page, count):
    wait(lambda: page.js("document.querySelector('#publish-mods')?.innerText.includes('尚未启用受管 Mod 发布')") and
         page.js("probe.mods.length") == count)
    assert page.js("probe.mods") == [["status", 200, False]] * count
    assert page.js("!document.querySelector('#publish-mods input[type=file], #publish-mods .solid-btn')")


def form(page, panel, values=None):
    selector = "#publish-" + panel + " form"
    wait(lambda: page.js(f"!!document.querySelector('{selector}')"))
    return page.js("""(([selector,values])=>{
        const fields=Array.from(document.querySelector(selector).querySelectorAll('input,textarea,select'));
        if(values) values.forEach((value,i)=>{
            fields[i].value=value;
            fields[i].dispatchEvent(new Event('input',{bubbles:true}));
            fields[i].dispatchEvent(new Event('change',{bubbles:true}));
        });
        return fields.map(f=>f.value);
    })(""" + json.dumps([selector, values]) + ")")


def verify_editor(page, query):
    js = page.js
    check_tabs(page, TABS)
    assert visible(page, "notices")
    assert js("!document.querySelector('#publish-banners form') && !probe.banner && !probe.mods.length")
    notice = ["本机公告草稿", "第一段\n第二段"]
    banner = ["本机横幅草稿", "later", "2099-12-10T20:05"]
    release = ["8.9.10", "unsubmitted-fixture.zip", "a" * 64, "本机版本草稿"]
    page.click("#workbench .wb-actions button", "+ 发布新公告")
    assert form(page, "notices", notice)[:2] == notice
    tab(page, "banners")
    assert form(page, "banners", banner) == banner
    wait(lambda: js("document.querySelector('#publish-banners').innerText.includes('刷新记录')"))
    # Hold a real list read until the tab closes. The original fetch still
    # receives the workbench's AbortSignal and subsequent reads use the server.
    js("probe.hold=true")
    page.click("#publish-banners button", "刷新记录")
    wait(lambda: js("!!probe.release"))
    tab(page, "releases")
    assert js("probe.signal.aborted")
    reads = js("probe.banner")
    js("probe.release(); document.dispatchEvent(new Event('visibilitychange'))")
    page.click("#publish-releases button", "发布新包")
    assert form(page, "releases", release) == release
    assert not js("probe.mods.length")
    tab(page, "mods")
    unconfigured(page, 1)
    assert js("probe.banner") == reads
    page.fits("publication tabs")
    page.screenshot("managed-mod")
    page.key("Home", "Home", 36)
    wait(lambda: visible(page, "notices"))
    assert js("document.activeElement.id==='publish-notices-tab'")
    assert form(page, "notices")[:2] == notice
    page.click("#publish-notices [type=submit]", "立即发布公告")
    wait(lambda: js("document.querySelector('#publish-notices .world-row strong')?.innerText==='本机公告草稿'"))
    page.click("#publish-notices .world-row button", "编辑")
    assert form(page, "notices")[:2] == notice
    edited = ["修改后的公告", "保存的正文"]
    form(page, "notices", edited)
    tab(page, "banners")
    wait(lambda: js("probe.banner") > reads)
    assert form(page, "banners") == banner
    assert js("!document.querySelector('#publish-banners .alert-banner')")
    tab(page, "releases")
    assert form(page, "releases") == release
    tab(page, "mods")
    page.click("#publish-mods button", "重新读取")
    unconfigured(page, 2)
    tab(page, "notices")
    assert form(page, "notices")[:2] == edited
    page.click("#publish-notices [type=submit]", "保存公告修改")
    wait(lambda: js("!document.getElementById('field-body')"))
    assert query("SELECT content FROM of_native_notices WHERE active AND title='修改后的公告'") == ["保存的正文"]
    assert query("SELECT count(*) FROM of_native_banners") == ["0"]
    assert js("probe.mods.every(m=>m[0]==='status') && !probe.writes")
    page.viewport(390, 844)
    page.fits("mobile notice editor")
    tab(page, "mods")
    page.fits("mobile managed Mod")
    page.screenshot("managed-mod-mobile")
    page.viewport(1440, 920)
    print("PASS publication tabs, lazy Mod status, preserved drafts, banner pause/abort/resume and saved notice edit")


def create_fixture(root):
    # No real package, signing material, service configuration or game DLLs.
    key = ec.generate_private_key(ec.SECP256R1())
    public = key.public_key().public_bytes(serialization.Encoding.X962,
                                          serialization.PublicFormat.UncompressedPoint).hex()
    config = dict(realm="fixture", channel="stable", public_key=public, store=str(root / "store"))
    discovery = root / "discovery.json"
    discovery.write_text(json.dumps(dict(realm="fixture", channel="stable", origin="https://localhost",
                                         publicKey=public)), encoding="utf-8")
    (root / "test.der").write_bytes(key.private_bytes(serialization.Encoding.DER, serialization.PrivateFormat.PKCS8,
                                                     serialization.NoEncryption()))
    service = root / "service"
    service.mkdir()
    (service / "managed-live.json").write_text(json.dumps(config), encoding="utf-8")
    generation = root / "store/generations/4"
    directory = generation / "manifests/fixture/stable"
    directory.mkdir(parents=True)
    (generation / "objects").mkdir()
    files = []
    for kind, path in (("host", "Mods/mod.dll"), ("module", "ManagedModules/Logic.dll"),
                       ("data", "UserLibs/Chat.Client.dll"), ("media", "Resources/emoji/face.png")):
        data = ("synthetic-" + path).encode()
        digest = sha256(data).hexdigest()
        (generation / "objects" / digest).write_bytes(data)
        item = dict(type=kind, path=path, sha256=digest, size=len(data))
        if kind == "module":
            item.update(module_id="logic_main", priority=10)
        files.append(item)
    raw = json.dumps(dict(schema=1, realm="fixture", channel="stable", sequence=4, release_id="fixture-4",
                          host_abi="overfield-melon-net6-1ff9d52-ofsf-v1", issued_at=int(time()),
                          expires_at=int(time()) + 3600, objects=files)).encode()
    r, s = utils.decode_dss_signature(key.sign(raw, ec.ECDSA(hashes.SHA256())))
    (directory / "current.json").write_bytes(raw)
    (directory / "current.sig").write_text(f"{r:064x}{s:064x}", encoding="ascii")
    (root / "store/active.json").write_text(json.dumps(dict(sequence=4, digest=sha256(raw).hexdigest())))
    return key.public_key(), dict(config, private_key=str(root / "test.der"))


def verify_signed(http, public, expected, sequence, packs=None):
    path = "/mod/v1/realms/fixture/channels/stable/current"

    def active():
        code, headers, raw = fetch(http, path)
        assert code == 200
        if json.loads(raw)["sequence"] == sequence:
            return headers, raw

    headers, raw = wait(active, 10)
    fixed = bytes.fromhex(headers["X-OF-Signature"])
    assert len(fixed) == 64 and headers["ETag"] == '"' + sha256(raw).hexdigest() + '"'
    der = utils.encode_dss_signature(int.from_bytes(fixed[:32], "big"), int.from_bytes(fixed[32:], "big"))
    public.verify(der, raw, ec.ECDSA(hashes.SHA256()))
    doc = json.loads(raw)
    assert doc["schema"] == 1
    modules = [obj for obj in doc["objects"] if obj["type"] == "module"]
    packs = packs or {}
    assert len(modules) == 1 + len(packs)
    item, = [obj for obj in modules if obj["module_id"] == "logic_main"]
    assert item["module_id"] == "logic_main" and item["priority"] == 10
    assert item["sha256"] == sha256(expected).hexdigest() and item["size"] == len(expected)
    assert fetch(http, "/mod/v1/objects/" + item["sha256"])[2] == expected
    for name, data in packs.items():
        addon, = [obj for obj in modules if obj["module_id"] == "ofsdk_" + name]
        digest = sha256(data).hexdigest()
        assert addon == dict(module_id="ofsdk_" + name, type="module", priority=210,
                             path=f"ManagedModules/OfSdk_{name}.dll", size=len(data), sha256=digest)
        assert fetch(http, "/mod/v1/objects/" + digest)[2] == data
    return sha256(raw).hexdigest()


def check_modules(page, query, root, http, public, original):
    """Two independent authors, one update and a selective stop/restore across reload."""
    js = page.js
    send = "#publish-mods .solid-btn"
    alpha = "#publish-mods [data-module=ofsdk_alpha]"
    beta = "#publish-mods [data-module=ofsdk_beta]"
    packs = {"alpha": b"alpha sample, no executable", "beta": b"beta sample, no executable"}

    def choose(selector, paths):
        doc = page.command("DOM.getDocument", {})["root"]["nodeId"]
        picker = page.command("DOM.querySelector", {"nodeId": doc, "selector": selector})["nodeId"]
        page.command("DOM.setFileInputFiles", {"nodeId": picker, "files": [str(p) for p in paths]})

    def click(selector, text=None):
        js("document.querySelector(" + json.dumps(selector) + ").scrollIntoView({block:'center'})")
        page.click(selector, text)

    def shows(selector, text):
        return js("document.querySelector(" + json.dumps(selector) +
                  ")?.innerText.includes(" + json.dumps(text) + ")")

    def publish(sequence, expected, chunks):
        click(send)
        wait(lambda: shows("#publish-mods [role=status]", f"已签发第 {sequence} 版"))
        assert js("probe.chunks.length") == chunks
        verify_signed(http, public, original, sequence, expected)

    files = []
    for name, data in packs.items():
        path = root / f"OfSdk_{name}.dll"
        path.write_bytes(data)
        files.append(path)
    generic = "#publish-mods .mod-actions input[type=file]:not([webkitdirectory])"
    choose(generic, files)
    wait(lambda: shows(alpha, "待新增") and shows(beta, "待新增"))
    assert js("probe.chunks.length") == 3
    assert js("!document.querySelector('#publish-mods [data-module=logic_main]')")
    publish(7, packs, 5)
    assert shows(alpha, "已启用") and shows(beta, "已启用")

    # Reject duplicate author IDs without changing either the draft or the store.
    other = root / "other" / files[0].name
    other.parent.mkdir()
    other.write_bytes(b"different build")
    choose(generic, [files[0], other])
    wait(lambda: shows("#publish-mods [role=status]", "重复"))
    assert js("document.querySelector('#publish-mods .solid-btn').disabled && probe.chunks.length===5")

    click(alpha + " .mod-toggle", "停用")
    assert shows(alpha, "待停用")
    assert js("document.activeElement.matches('#publish-mods [data-module=ofsdk_alpha] .mod-toggle')")
    click(alpha + " .mod-toggle", "撤销停用")
    assert js("document.querySelector('#publish-mods .solid-btn').disabled")
    click(alpha + " .mod-toggle", "停用")
    packs["beta"] = b"beta sample revision two"
    files[1].write_bytes(packs["beta"])
    choose(beta + " input[type=file]", [files[1]])
    wait(lambda: shows(beta, "待更新"))
    assert shows(alpha, "待停用")
    page.fits("two managed authors")
    page.screenshot("managed-mod-authors")
    page.viewport(390, 844)
    page.fits("two managed authors mobile")
    page.viewport(1440, 920)
    click(alpha + " .mod-review", "核对变更")
    assert js("document.querySelector('#publish-mods select').value === 'changed'")
    assert js("document.querySelectorAll('#publish-mods [data-module]:not([hidden])').length === 2")
    publish(8, {"beta": packs["beta"]}, 6)

    # A fresh status response must be sufficient to restore just alpha.
    count = js("probe.mods.length")
    click("#publish-mods .panel-head button", "重新读取")
    wait(lambda: js("probe.mods.length") > count and shows(alpha, "已停用"))
    js("""(()=>{const q=document.querySelector('#publish-mods input[type=search]');
        q.value='ALPHA';q.dispatchEvent(new Event('input'))})()""")
    assert js("document.querySelector('#publish-mods [data-module=ofsdk_beta]').hidden")
    click(alpha + " .mod-toggle", "启用")
    assert shows(alpha, "待启用")
    publish(9, packs, 6)
    assert js("probe.mods.at(-1)") == ["set_modules", 200, True]
    assert shows(alpha, "已启用") and shows(beta, "已启用")
    assert js("document.querySelector('#publish-mods .mod-signer').textContent.includes('公钥 SHA-256')")
    for intent in ([], [{"module_id":"logic_main","enabled":False,"sha256":"0"*64}],
                   [{"module_id":"ofsdk_alpha","enabled":False,"sha256":"0"*64}]):
        body = json.dumps(dict(action="set_modules",base_sequence=9,modules=intent))
        assert js("fetch('/admin/v1/operations/mod.publish',{method:'POST',headers:{'Content-Type':'application/json'},body:"
                  + json.dumps(body) + "}).then(r=>r.status)") in (400,409)
    verify_signed(http, public, original, 9, packs)
    rows = query("""SELECT detail FROM of_native_management_audit WHERE actor='publisher'
                    AND operation='mod.publish' AND outcome='published' ORDER BY seq DESC LIMIT 2""")
    changes = [json.loads(x)["modules"] for x in rows]
    assert changes == [dict(enabled=["ofsdk_alpha"],disabled=[],updated=[]),
                       dict(enabled=[],disabled=["ofsdk_alpha"],updated=["ofsdk_beta"])]
    assert query("""SELECT count(*) FROM of_native_management_audit WHERE actor='publisher'
                    AND operation='mod.publish' AND outcome='published'""") == ["5"]
    print("PASS multiple authors, conflict checks, disable, independent update and selective re-enable")
    return packs


def publish_fixture(page, query, root, http, public, config):
    js = page.js
    original = b"synthetic-ManagedModules/Logic.dll"
    candidate = bytes(range(256)) * 256 + b"non-executable fragment"
    verify_signed(http, public, original, 4)
    (root / "mod-publishing.json").write_text(json.dumps(config), encoding="utf-8")
    page.click("#publish-mods button", "重新读取")
    send = "#publish-mods .solid-btn"
    wait(lambda: js("document.querySelector('#publish-mods .solid-btn')?.disabled"))
    assert js("probe.mods.at(-1)") == ["status", 200, True]
    assert js("document.querySelectorAll('#publish-mods .mod-stack .world-row').length") == 4
    replacement = root / "Logic.dll"
    replacement.write_bytes(candidate)
    document = page.command("DOM.getDocument", {})["root"]["nodeId"]
    picker = page.command("DOM.querySelector", {
        "nodeId": document, "selector": "#publish-mods input[type=file]:not([webkitdirectory])"})["nodeId"]
    page.command("DOM.setFileInputFiles", {"nodeId": picker, "files": [str(replacement)]})
    wait(lambda: js("document.querySelector('#publish-mods .solid-btn')?.disabled===false"))
    assert js("document.getElementById('publish-mods').innerText.includes('替换')")
    assert js("!probe.chunks.length")
    page.fits("enabled Mod")
    page.screenshot("managed-mod-enabled")
    page.viewport(390, 844)
    page.fits("enabled Mod mobile")
    page.screenshot("managed-mod-enabled-mobile")
    page.viewport(1440, 920)
    js("window.confirm=()=>false")
    page.click(send)
    assert not js("probe.chunks.length")
    js("window.confirm=()=>true")
    page.click(send)
    wait(lambda: js("document.querySelector('#publish-mods [role=status]')?.innerText.includes('已签发第 5 版')"))
    assert js("probe.chunks") == [[0, 32768, False], [32768, 65536, False], [65536, len(candidate), True]]
    assert js("document.querySelector('#publish-mods .solid-btn').disabled")
    digest5 = verify_signed(http, public, candidate, 5)
    assert fetch(http, "/mod/v1/objects/" + sha256(original).hexdigest())[2] == original
    page.screenshot("managed-mod-published")
    page.click("#publish-mods button", "载入此版")
    wait(lambda: js("document.querySelector('#publish-mods .solid-btn')?.disabled===false"))
    page.click(send)
    wait(lambda: js("document.querySelector('#publish-mods [role=status]')?.innerText.includes('已签发第 6 版')"))
    assert js("probe.chunks.length") == 3  # Reused old objects without uploading them again.
    digest6 = verify_signed(http, public, original, 6)
    previous = "/mod/v1/objects/" + sha256(candidate).hexdigest()
    assert fetch(http, previous, headers={"Range": "bytes=4-9"})[2] == candidate[4:10]
    audit = query("""SELECT detail FROM of_native_management_audit
        WHERE actor='publisher' AND operation='mod.publish' AND outcome='published' ORDER BY seq""")
    assert [json.loads(row) for row in audit] == [
        dict(base_sequence=4, sequence=5, digest=digest5, files=4),
        dict(base_sequence=5, sequence=6, digest=digest6, files=4)]
    assert query("SELECT count(*) FROM of_native_management_audit WHERE operation='mod.publish' AND outcome='prepared'") == ["0"]
    print("PASS Edge enable, file selection, cancel, three verified chunks, signed 4 to 5 to 6, history reuse, audit and live downloads")
    return check_modules(page, query, root, http, public, original)


def verify_permissions(page, passwords, query, fixture):
    js = page.js
    # Observe requests without recording credentials, cookies or upload bytes.
    js("""window.confirm=()=>true;
        window.probe={banner:0,mods:[],writes:0,chunks:[]};
        const realFetch=window.fetch.bind(window);
        window.fetch=async(input,init)=>{
            const path=new URL(input,location.href).pathname;
            if(path.endsWith('/banner.list')){
                probe.banner++;
                if(probe.hold){
                    probe.hold=false;
                    probe.signal=init.signal;
                    await new Promise(resolve=>probe.release=resolve);
                }
            }
            if(path.endsWith('/release.publish') || path.endsWith('/banner.publish')) probe.writes++;
            const response=await realFetch(input,init);
            if(path.endsWith('/mod.publish')){
                const {action,offset}=JSON.parse(init.body);
                const result=await response.clone().json();
                probe.mods.push([action,response.status,result.result?.enabled]);
                if(action==='chunk' && response.ok) probe.chunks.push([offset,result.result?.offset,result.result?.complete]);
            }
            return response;
        };true""")
    # Re-enter as reader and root after enabling the store. Neither the
    # publisher's panel nor its grants may leak across browser login sessions.
    for index, account in enumerate(("root", "reader", "publisher", "reader", "root")):
        password = passwords[account]
        js("probe.mods=[];document.getElementById('admin-username').value=" + json.dumps(account) +
           ";document.getElementById('admin-password').value=" + json.dumps(password) +
           ";document.getElementById('login').requestSubmit()")
        wait(lambda: js("!!document.querySelector('#operations [data-nav=notices]') && !document.getElementById('workspace').hidden"))
        if js("location.hash!=='#notices'"):
            page.click("#operations [data-nav=notices]")
        page.route("notices")
        if index == 0:
            verify_editor(page, query)
        elif account == "root":
            check_tabs(page, TABS)
            tab(page, "mods")
            wait(lambda: js("document.querySelector('#publish-mods h2')?.innerText.includes('第 9 版')"))
            assert js("probe.mods") == [["status", 200, True]]
            assert js("document.querySelectorAll('#publish-mods section:last-child .world-row').length") == 6
            page.fits("publication tabs with history")
            page.screenshot("managed-mod-history")
            page.viewport(390, 844)
            page.fits("mobile publication tabs with history")
            page.screenshot("managed-mod-history-mobile")
            page.viewport(1440, 920)
            # Turning off publication must leave the already signed feed available.
            root, http, public, _ = fixture
            (root / "mod-publishing.json").rename(root / "fixture-disabled.json")
            js("probe.mods=[]")
            page.click("#publish-mods button", "重新读取")
            unconfigured(page, 1)
            verify_signed(http, public, b"synthetic-ManagedModules/Logic.dll", 9, packs)
        elif account == "reader":
            check_tabs(page, ["notices", "banners", "releases"])
            assert js("!document.getElementById('publish-mods') && !probe.mods.length")
            assert js("""Promise.all(['status','chunk','publish','set_modules'].map(action=>
                fetch('/admin/v1/operations/mod.publish',{method:'POST',
                    headers:{'Content-Type':'application/json'},body:JSON.stringify({action})}).then(r=>r.status)))""") == [403] * 4
        else:
            check_tabs(page, ["mods"])
            wait(lambda: visible(page, "mods"))
            unconfigured(page, 1)
            assert js("document.querySelector('.notice-tabs').hidden && !document.getElementById('publish-notices')")
            packs = publish_fixture(page, query, *fixture)
        page.click("#logout")
        wait(lambda: js("document.getElementById('workspace').hidden"))
    print("PASS root and Mod-only entry, reader HTTP 403 before/after enable, disabled publication keeps the signed feed")


def run(args):
    http, game, manager = test_ports(3)
    token = secrets.token_urlsafe(32)
    passwords = {name: secrets.token_urlsafe(24) for name in ("root", "reader", "publisher")}
    with ExitStack() as stack:
        stack.enter_context(isolated_postgres(args.pg_bin.resolve(strict=True)))
        realm, query = stack.enter_context(database())
        operators, _ = stack.enter_context(database())
        root = Path(stack.enter_context(TemporaryDirectory(prefix="manager-mod-signed-"))).resolve()
        public, config = create_fixture(root)
        content = stack.enter_context(serving(args.mod_binary.resolve(strict=True), root / "service"))
        env = dict(os.environ, OFSF_DATABASE_URL=realm, OFSF_OPERATOR_DATABASE_URL=operators,
                   OF_ADMIN_TOKEN=token, OF_ADMIN_PORT=str(manager), OFSF_ADMIN_INITIAL_PASSWORD=passwords["root"],
                   OFSF_MOD_CONTENT_CONFIG=str(root / "discovery.json"))
        stack.enter_context(native_process(args.binary.resolve(strict=True), args.resources.resolve(strict=True), env, http, game))
        for user, grants in (("reader", ["maintenance.list", "banner.list"]), ("publisher", ["mod.publish"])):
            status, result = request(manager, "POST", "/admin/v1/operators", token,
                                     dict(username=user, password=passwords[user], operations=grants))
            assert status == 200 and set(result["result"]["operations"]) == set(grants), (user, status)
        page = stack.enter_context(edge_page(f"http://127.0.0.1:{manager}/admin/", args.screenshots))
        verify_permissions(page, passwords, query, (root, content, public, config))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=ROOT / "target/release/of-game-server.exe")
    parser.add_argument("--mod-binary", type=Path, default=ROOT / "target/release/of-mod-service.exe")
    parser.add_argument("--pg-bin", type=Path, default=ROOT / ".local/pg/bin")
    parser.add_argument("--resources", type=Path, default=ROOT.parent / "OverField-Server/resources")
    parser.add_argument("--screenshots", type=Path)
    run(parser.parse_args())
