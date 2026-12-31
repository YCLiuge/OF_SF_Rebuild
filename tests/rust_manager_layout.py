"""Keyboard, viewport and pointer contracts for the shipped Edge manager UI."""
from base64 import b64decode
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from threading import Thread


class EdgePage:
    def __init__(self, command, js, wait, screenshots):
        self.command = command
        self.js = js
        self.wait = wait
        self.screenshots = screenshots

    def viewport(self, width, height):
        self.command("Emulation.setDeviceMetricsOverride", {
            "width": width, "height": height, "deviceScaleFactor": 1, "mobile": False})
        self.wait(lambda: self.js(f"innerWidth==={width} && innerHeight==={height}"))
        # Edge commits the viewport before dispatching matchMedia and layout events.
        self.js("new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(()=>resolve(true))))")

    def fits(self, label):
        dimensions = self.js("[document.documentElement.scrollWidth,document.documentElement.clientWidth]")
        assert dimensions[0] <= dimensions[1] + 1, (label, dimensions)

    def screenshot(self, label):
        if self.screenshots:
            self.screenshots.mkdir(parents=True, exist_ok=True)
            png = self.command("Page.captureScreenshot", {"format": "png", "captureBeyondViewport": False})
            (self.screenshots / (label + ".png")).write_bytes(b64decode(png["data"], validate=True))

    def key(self, key, code, vk, modifiers=0):
        fields = dict(key=key, code=code, windowsVirtualKeyCode=vk, modifiers=modifiers)
        for event in ("rawKeyDown", "keyUp"):
            self.command("Input.dispatchKeyEvent", dict(type=event, **fields))

    def click(self, selector, label=None):
        # Check the real hit target so a hidden menu or a control behind an overlay fails.
        point = self.js("""(([selector, label]) => {
          const item = Array.from(document.querySelectorAll(selector)).find(node =>
              label === null || node.textContent.trim() === label);
          if (!item) return null;
          item.scrollIntoView({block:'nearest',inline:'nearest',behavior:'instant'});
          const r = item.getBoundingClientRect(), x = r.left + r.width/2, y = r.top + r.height/2;
          return r.width && r.height && item.contains(document.elementFromPoint(x,y)) ? [x,y] : null;
        })(""" + json.dumps([selector, label]) + ")")
        assert point, f"Control is outside the viewport or covered: {selector} {label or ''}"
        for event in ("mousePressed", "mouseReleased"):
            self.command("Input.dispatchMouseEvent", dict(type=event, button="left", clickCount=1,
                                                        x=point[0], y=point[1]))

    def route(self, name):
        self.wait(lambda: self.js(f"location.hash==='#{name}' && "
            f"document.querySelector('[data-workbench={name}]')?.getAttribute('aria-busy')==='false'"))

    def login_layout(self):
        for width, height in ((390, 844), (1440, 900)):
            self.viewport(width, height)
            self.wait(lambda: self.js("document.getElementById('login')?.getBoundingClientRect().width>0"))
            self.wait(lambda: self.js("document.querySelector('.manager-cover img')?.naturalWidth>0"))
            self.js("document.querySelector('.manager-cover img').decode()")
            self.fits("login")
            assert self.js("""['#server-address','#admin-username','#admin-password','#login [type=submit]'].every(s=>{
                const box=document.querySelector(s).getBoundingClientRect();
                return box.width>0 && box.left>=0 && box.right<=innerWidth+1; })""")
            self.screenshot(f"login-{width}")

    def switch_realm(self, source, selector):
        requests = []
        class Destination(BaseHTTPRequestHandler):
            def do_GET(self):
                requests.append((self.command, self.path))
                self.send_response(200)
                self.send_header("Content-Type", "text/html; charset=utf-8")
                self.end_headers()
                self.wfile.write(b"<!doctype html><title>Temporary second realm</title>")

            def do_POST(self):
                requests.append((self.command, self.path))
                self.send_error(405)

            def log_message(self, *_):
                pass

        with ThreadingHTTPServer(("127.0.0.1", 0), Destination) as target:
            serving = Thread(target=target.serve_forever, daemon=True)
            serving.start()
            try:
                origin = f"http://127.0.0.1:{target.server_port}"
                for supplied in (False, True):
                    if supplied:
                        self.js("document.getElementById('admin-username').value='temporary-fixture';"
                                "document.getElementById('admin-password').value='temporary-fixture'")
                    self.js("document.getElementById('server-address').focus();document.getElementById('server-address').select()")
                    self.command("Input.insertText", {"text": origin})
                    if supplied:
                        self.key("Enter", "Enter", 13)
                    else:
                        self.click(selector)
                    self.wait(lambda: self.js("location.href") == origin + "/admin/")
                    self.command("Page.navigate", {"url": source})
                    self.wait(lambda: self.js("document.body?.dataset.ready==='1' && "
                        "document.getElementById('admin-password').value===''"))
            finally:
                target.shutdown()
                serving.join()
        assert requests.count(("GET", "/admin/")) == 2, requests
        assert all(m == "GET" and p in ("/admin/", "/favicon.ico") for m,p in requests), requests
        print("PASS switching to a second realm without credentials and with filled fields uses only GET /admin/")

    def granted_read(self):
        self.click(".granted-operation button[type=submit]")
        self.wait(lambda: self.js("""(() => {
            try { return JSON.parse(document.querySelector('.granted-operation pre').textContent).lifecycle==='running'; }
            catch { return false; }
        })()"""))

    def create_viewer(self, username, password, read_accounts):
        self.click("#operations [data-nav=operators]")
        self.route("operators")
        self.click(".operator-create summary")
        for selector, value in ((".operator-create input:not([type=password])", username),
                                (".operator-create input[type=password]", password)):
            self.click(selector)
            self.command("Input.insertText", {"text": value})
        self.click(".operator-create button[type=submit]")
        self.wait(lambda: self.js("document.querySelector('[aria-label=\"选择管理员\"]').value===" + json.dumps(username)))
        def account():
            return next(a for a in read_accounts() if a["username"] == username)
        assert account()["operations"] == []
        self.click(".operator-editor summary", "区服运行")
        checkbox = """document.querySelector('.operator-editor [data-permission="realm.telemetry"] input')"""
        self.click('.operator-editor [data-permission="realm.telemetry"]')
        assert self.js(f"({checkbox}).checked")
        self.click("#workbench button", "保存权限")
        self.wait(lambda: account()["operations"] == ["realm.telemetry"])
        print("PASS root creates a password-protected operator with no initial grants and grants one read via the UI")
        return account()

    def verify_shell(self, root_operations):
        js, wait = self.js, self.wait
        routes = js("Array.from(document.querySelectorAll('#operations [data-nav]'), b=>b.dataset.nav)")
        assert set(routes) == {"overview", "duty", "players", "moderation", "gacha", "events", "world",
                               "rewards", "notices", "operators", "settings", "granted", "sakura", "partners", "deck"}, routes
        for name in routes:
            self.click(f"#operations [data-nav={name}]")
            self.route(name)
            assert js("document.getElementById('workbench').innerText.trim().length>20"), name
            assert not js(r"/^\s*[\[{]/.test(document.getElementById('workbench').innerText)"), name
            self.fits(name)
            if name in ("overview", "players", "rewards"):
                self.screenshot(f"{name}-1440")
        self.click("#operations [data-nav=granted]")
        self.route("granted")
        select = "document.querySelector('[aria-label=\"选择管理操作\"]')"
        options = js(f"Array.from({select}.options,o=>o.value)")
        # Full process exit is a script operation. The console retains its own listener.
        online = {name for name, spec in root_operations.items()
                  if spec["availability"] != "stopped" and name != "realm.stop"}
        assert "realm.stop" not in options
        assert {"realm.standby", "realm.start"}.issubset(options)
        assert set(options) == online, set(options).symmetric_difference(online)
        for name in options:
            assert js(rf"""(() => {{const s={select}; s.value={json.dumps(name)};
                s.dispatchEvent(new Event('change'));
                return !!s.selectedOptions[0].parentElement.label &&
                    !/^[a-z_][a-z0-9_.-]*$/i.test(s.selectedOptions[0].textContent) &&
                    Array.from(document.querySelectorAll('.op-fields label > span:first-child'))
                    .every(n=>!/^\s*[a-z_][a-z0-9_.-]*\s*\*?\s*$/i.test(n.textContent));}})()"""), name
        js(f"{select}.value='accounts.ban';{select}.dispatchEvent(new Event('change'))")
        assert js("document.querySelector('[name=expires_at]').type==='datetime-local' && document.querySelector('.op-fields').innerText.includes('解封时间')")
        self.screenshot("ban-form-1440")
        for name in ("accounts.ban", "accounts.bans", "accounts.unban", "audit.list", "maintenance.get",
                     "maintenance.set", "realm.online", "update-warning"):
            assert name in options, (name, options)
        assert not {"state.backup", "state.restore", "rules.set"}.intersection(options), options
        js(f"{select}.value='realm.status';{select}.dispatchEvent(new Event('change'))")
        self.granted_read()

        js("document.getElementById('cmd-trigger').focus()")
        self.key("k", "KeyK", 75, modifiers=2)
        wait(lambda: js("document.activeElement.id==='cmd-input'"))
        selected = "document.querySelector('#cmd-list [aria-selected=true]').textContent"
        first = js(selected)
        self.key("ArrowDown", "ArrowDown", 40)
        assert js(selected) != first
        self.key("ArrowUp", "ArrowUp", 38)
        assert js(selected) == first
        focusables = """Array.from(document.querySelectorAll('#cmd-modal button,#cmd-modal input,[role=dialog] [tabindex]'))
                          .filter(n=>n.tabIndex>=0 && !n.disabled && n.getClientRects().length)"""
        for last, modifiers in ((True, 0), (False, 8)):
            js(f"({focusables}).at({-1 if last else 0}).focus()")
            self.key("Tab", "Tab", 9, modifiers)
            assert js(f"document.activeElement===({focusables}).at({0 if last else -1})"), "Modal focus escaped"
        self.key("Escape", "Escape", 27)
        assert js("document.getElementById('cmd-modal').hidden && document.activeElement.id==='cmd-trigger'")
        self.key("k", "KeyK", 75, modifiers=2)
        self.command("Input.insertText", {"text": "投递全服"})
        wait(lambda: js("document.querySelectorAll('#cmd-list [role=option]').length===1"))
        self.key("Enter", "Enter", 13)
        self.route("rewards")
        assert js("!!document.querySelector('#workbench [name=scope]') && document.getElementById('cmd-modal').hidden")
        self.key("k", "KeyK", 75, modifiers=2)
        self.command("Input.insertText", {"text": "accounts.bans"})
        wait(lambda: js("document.querySelectorAll('#cmd-list [role=option]').length===1"))
        self.key("Enter", "Enter", 13)
        self.route("granted")
        assert js(f"{select}.value") == "accounts.bans"
        js("document.getElementById('cmd-trigger').focus()")
        self.key("/", "Slash", 191)
        wait(lambda: js("document.activeElement.id==='filter'"))
        self.command("Input.insertText", {"text": "uid"})
        assert js("document.querySelector('#operations [data-nav]').dataset.nav==='players'")
        self.key("Enter", "Enter", 13)
        self.route("players")
        js("document.getElementById('filter').focus(); document.getElementById('filter').select()")
        self.key("Backspace", "Backspace", 8)
        wait(lambda: js("document.querySelector('#operations [data-nav=overview]')!==null"))

        self.viewport(390, 844)
        for name in ("overview", "overview", "players", "rewards", "settings"):
            wait(lambda: js("document.getElementById('nav-toggle').getAttribute('aria-expanded')==='false'"))
            self.click("#nav-toggle")
            wait(lambda: js("document.getElementById('nav-toggle').getAttribute('aria-expanded')==='true'"))
            self.click(f"#operations [data-nav={name}]")
            self.route(name)
            wait(lambda: js("document.getElementById('nav-toggle').getAttribute('aria-expanded')==='false'"))
            self.fits(name)
            self.screenshot(f"{name}-390")
        self.viewport(1440, 900)
        self.click("#display-settings summary")
        for theme in ("light", "dark"):
            if js("document.documentElement.dataset.theme") != theme:
                self.click("#theme-toggle")
            observed = []
            for palette in ["sakura","azure","nebula","mint","amber","slate"]:
                self.click(f"[data-swatch={palette}]")
                js("new Promise(done=>requestAnimationFrame(()=>requestAnimationFrame(done))).then(()=>Promise.all(document.body.getAnimations().map(a=>a.finished.catch(()=>{})))).then(()=>true)")
                observed.append(js("""['body','.rail','.topbar','.panel','.rail-item[aria-current=true]']
                    .map(s=>getComputedStyle(document.querySelector(s)).backgroundColor)"""))
                contrasts=js("""(() => {
                  const brush=document.createElement('canvas').getContext('2d',{willReadFrequently:true});
                  function light(value){
                    brush.fillStyle=value; brush.fillRect(0,0,1,1);
                    return Array.from(brush.getImageData(0,0,1,1).data).slice(0,3).reduce((sum,n,i)=>{
                      const c=n/255;
                      return sum+[.2126,.7152,.0722][i]*(c<=.04045 ? c/12.92 : ((c+.055)/1.055)**2.4);
                    },0);
                  }
                  function ratio(text,back){
                    const a=light(getComputedStyle(document.querySelector(text)).color);
                    const b=light(getComputedStyle(document.querySelector(back)).backgroundColor);
                    return (Math.max(a,b)+.05)/(Math.min(a,b)+.05);
                  }
                  return [ratio('.rail-group-label','.rail'),ratio('.rail-item[aria-current=true]','.rail-item[aria-current=true]'),
                    ratio('.wb-title','body'),ratio('.wb-actions .solid-btn','.wb-actions .solid-btn')];
                })()""")
                assert min(contrasts)>=4.5, (theme,palette,contrasts)
            assert all(len(set(layer))==6 for layer in zip(*observed)), (theme,observed)
        self.click("[data-swatch=mint]")
        if js("document.documentElement.dataset.theme") != "light":
            self.click("#theme-toggle")
        old_theme = js("document.documentElement.dataset.theme")
        self.click("#theme-toggle")
        assert js("document.documentElement.dataset.theme") != old_theme
        self.click("#theme-toggle")
        assert js("document.documentElement.dataset.theme") == old_theme
        self.click("#display-settings summary")
        print(f"PASS {len(routes)} root workbenches, root command permissions, keyboard focus/shortcuts and responsive navigation")
