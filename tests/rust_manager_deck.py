"""PC arena Manager acceptance on loopback, using disposable PostgreSQL and synthetic accounts."""
from argparse import ArgumentParser
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
import json
import os
from pathlib import Path
import secrets
from unittest.mock import patch

from rust_manager_mod_browser import ROOT, isolated_postgres, wait
from rust_manager_partners import open_manager
from rust_manager_sakura import Realm
from rust_scene_federation import database, native_process, test_ports

VIEW, MANAGE = "deck.view", "deck.manage"
READ, EDIT = "operations/" + VIEW, "operations/" + MANAGE
DEFAULT = dict(mode=1, limit=12, area=1)


class ArenaRealm(Realm):
    """Reuse the synthetic operator fixture's HTTP client across a real game restart."""
    def __init__(self, stack, args):
        self.http, self.game, self.port = test_ports(3)
        realm, self.query = stack.enter_context(database())
        operators, _ = stack.enter_context(database())
        self.password = secrets.token_urlsafe(24)
        self.env = dict(os.environ, OFSF_DATABASE_URL=realm, OFSF_OPERATOR_DATABASE_URL=operators,
                        OF_ADMIN_PORT=str(self.port), OF_ADMIN_TOKEN=secrets.token_urlsafe(32),
                        OFSF_ADMIN_INITIAL_PASSWORD=self.password)
        self.args = args

    def start(self):
        return native_process(self.args.binary, self.args.resources, self.env, self.http, self.game)


def change(snapshot, mode, area=1, limit=12):
    return dict(instance=snapshot["instance"], revision=snapshot["revision"],
                options=dict(mode=mode, area=area, limit=limit), confirm=["close", "open", "drain"][mode])


def exercise(a):
    root = a.login("root")
    a.create(root, "missing", [MANAGE], 400, "deck_view_required")
    a.create(root, "watcher", [VIEW])
    a.create(root, "editor", [VIEW, MANAGE, "operators.create"])
    a.create(root, "ordinary", ["realm.status"])
    reader, editor, other = [a.login(name) for name in ("watcher", "editor", "ordinary")]
    a.create(editor, "indirect", [VIEW], 403)
    a.call(other, READ, expect=403)
    a.call(reader, EDIT, {}, 403)
    a.call(other, EDIT, {}, 403)
    a.call(reader, READ + "?uid=1", expect=400)
    assert set(a.call(reader, "schema")["operations"]) == {VIEW}
    for session, visible in [(other, False), (reader, True), (editor, True)]:
        views = {item["id"] for item in a.call(session, "workbenches")["workbenches"]}
        assert ("deck" in views) == visible
    initial = a.call(reader, READ)
    assert initial["revision"] == 1 and initial["options"] == DEFAULT
    assert initial["rooms"] == [] and not any(initial[k] for k in ("members", "waiting", "completed"))
    print("PASS isolated grants, read-only workbench, defaults and manifest", flush=True)
    body = change(initial, 0)
    for key, value in [("mode", 3), ("area", 0), ("area", 3), ("limit", 0), ("limit", 33), ("uid", 2)]:
        a.call(editor, EDIT, dict(body, options={**body["options"], key: value}), 400)
    a.call(editor, EDIT, dict(body, confirm="drain"), 400, "deck_confirm")
    a.call(editor, EDIT, dict(body, instance="0"*32), 409, "deck_changed")
    a.call(editor, EDIT, dict(body, extra=True), 400)
    # Force only this temporary database to reject the audit write.
    a.query("ALTER TABLE of_native_management_audit ADD CONSTRAINT test_arena CHECK(operation <> 'deck.manage')")
    a.call(editor, EDIT, body, 503, "storage_error")
    a.query("ALTER TABLE of_native_management_audit DROP CONSTRAINT test_arena")
    assert a.call(reader, READ)["options"] == DEFAULT
    with ThreadPoolExecutor(max_workers=2) as workers:
        results = list(workers.map(lambda n: a.call(editor, EDIT, change(initial, 1, 2, n), (200,409)), [1,32]))
    assert results.count("deck_changed") == 1
    winner, = [r for r in results if isinstance(r, dict)]
    assert winner["revision"] == 2 and winner["options"]["area"] == 2
    drained = a.call(editor, EDIT, change(winner, 2))
    assert drained["options"]["mode"] == 2
    closed = a.call(editor, EDIT, change(drained, 0))
    assert closed["options"]["mode"] == 0
    audit = [r for r in a.call(root, "operations/audit.list")["records"] if r["command"] == MANAGE]
    assert all(r["source"] == "editor" and r["outcome"] == "changed" for r in audit)
    details = [json.loads(r["detail"]) for r in audit]
    assert [d["action"] for d in details] == ["close", "drain", "open"]
    assert details[0]["before"] == drained["options"] and details[0]["after"] == closed["options"]
    print("PASS strict input, confirmations, audit failure, concurrent edits, drain and close", flush=True)
    return body


def browser(a, page):
    js = page.js

    def login(name):
        js("document.getElementById('admin-username').value=" + json.dumps(name) +
           ";document.getElementById('admin-password').value=" + json.dumps(a.password) +
           ";document.getElementById('login').requestSubmit()")
        page.route("deck")
        wait(lambda: js("!document.querySelector('.deck-summary').hidden"))

    def edit(name, value):
        js(f"""(el=>{{el.value={value};el.dispatchEvent(new Event('input',{{bubbles:true}}))}})
            (document.querySelector('[data-workbench=deck] [name={name}]'))""")

    page.viewport(1440, 920)
    login("watcher")
    assert js("!document.querySelector('[data-workbench=deck] form :is(input,select,button)')")
    assert js("document.querySelector('#workbench').innerText.includes('只读')")
    page.click("#logout")
    wait(lambda: js("document.getElementById('workspace').hidden"))
    login("editor")
    # Exercise live room rendering with synthetic rows, preserving the actual
    # authorization, revision, options and every write from the Rust endpoint.
    js("""(() => {
      const real = window.fetch;
      window.samples = 0;
      window.fetch = async (path,init) => {
        const response = await real(path,init);
        if (path !== '/admin/v1/operations/deck.view' || !response.ok) return response;
        const payload = await response.json();
        window.samples++;
        if (payload.result.options.mode === 1) {
          Object.assign(payload.result, { clients:7, members:5, waiting:1, completed:123, rooms:[
            {id:1083741032,channel:17,phase:'playing',seats:4,size:4,round:3,left:68,scores:[9,4]},
            {id:1083741033,channel:18,phase:'lobby',seats:1,size:2,ready:1,round:1,left:20,scores:null}
          ]});
        }
        return Response.json(payload);
      };
    })()""")
    page.click(".wb-header button", "刷新状态")
    wait(lambda: js("document.querySelectorAll('.deck-rooms tbody tr').length === 2"))
    assert js("""['9 ∶ 4','1 人就绪','123 局','1分 8秒','2v2','1v1'].every(text =>
                document.querySelector('#workbench').innerText.includes(text))""")
    for width in (1440, 1120, 940, 768, 390, 320):
        page.viewport(width, 920)
        page.fits("deck-" + str(width))
        assert js("Array.from(document.querySelectorAll('.deck-rooms,.table-wrap,.deck-options,.deck-summary')).every(el=>el.scrollWidth<=el.clientWidth+1)")
        if width in (1440, 390):
            page.screenshot("deck-" + str(width))
    page.viewport(1366, 920)
    js("document.documentElement.dataset.theme='dark'")
    edit("limit", 7)
    edit("area", 2)
    samples = js("window.samples")
    wait(lambda: js("window.samples") > samples, 12)
    assert js("document.querySelector('[name=limit]').value==='7'")
    edit("mode", 0)
    page.click("#workbench form button", "核对并应用")
    assert js("document.querySelector('dialog[open]').innerText.includes('2 间，涉及 5 人')")
    page.screenshot("deck-close")
    page.click("dialog[open] button", "取消")
    edit("mode", 1)
    page.click("#workbench form button", "应用设置")
    wait(lambda: js("document.getElementById('dirty-banner').hidden"))
    assert a.call(a.root, READ)["options"] == dict(mode=1, area=2, limit=7)
    edit("mode", 2)
    page.click("#workbench form button", "核对并应用")
    page.click("dialog[open] button", "取消")
    assert a.call(a.root, READ)["options"]["mode"] == 1
    page.click("#dirty-save")
    # The previous (closed) dialog can remain in the DOM until the next frame.
    page.click("dialog[open] button", "确认取消招募")
    wait(lambda: js("document.getElementById('dirty-banner').hidden"))
    assert a.call(a.root, READ)["options"]["mode"] == 2
    edit("mode", 0)
    page.click("#workbench form button", "核对并应用")
    assert js("document.querySelector('dialog[open] .danger-btn').disabled")
    page.click("dialog[open] input[type=checkbox]")
    page.click("dialog[open] button", "立即结束全部对局")
    wait(lambda: js("document.getElementById('dirty-banner').hidden"))
    closed = a.call(a.root, READ)
    assert closed["options"]["mode"] == 0
    edit("limit", 9)
    a.call(a.root, EDIT, change(closed, 1, 1, 3))
    page.click(".wb-header button", "刷新状态")
    wait(lambda: js("document.querySelector('#workbench').innerText.includes('草稿已保留')"))
    assert js("document.querySelector('[name=limit]').value==='9' && document.querySelector('#workbench form [type=submit]').disabled")
    page.click("#dirty-save")
    assert not js("!!document.querySelector('dialog[open]')")
    page.click("#dirty-discard")
    assert js("document.querySelector('[name=limit]').value==='3'")
    page.click("#operations [data-nav=granted]")
    page.route("granted")
    js("""(s => {s.value='deck.manage';s.dispatchEvent(new Event('change'))})
       (document.querySelector('[aria-label="选择管理操作"]'))""")
    page.click(".granted-operation button", "打开训练甲板")
    page.route("deck")
    print("PASS read-only controls, 320–1440px, live draft, drain, close, stale edit and command shortcut")


def main(args):
    with ExitStack() as stack:
        stack.enter_context(patch("rust_manager_mod_browser.ROOT", args.scratch.resolve()))
        stack.enter_context(isolated_postgres(args.pg_bin.resolve(strict=True)))
        a = ArenaRealm(stack, args)
        with a.start():
            stale = exercise(a)
        with a.start():
            a.root = a.login("root")
            current = a.call(a.root, READ)
            assert current["revision"] == stale["revision"] and current["instance"] != stale["instance"]
            assert current["options"] == DEFAULT
            a.call(a.root, EDIT, stale, 409, "deck_changed")
            print("PASS same-database restart, no persistent override, old process rejected", flush=True)
            if not args.api_only:
                with ExitStack() as gui:
                    browser(a, open_manager(gui, a.port, args.screenshots))


if __name__ == "__main__":
    cli = ArgumentParser(description=__doc__)
    cli.add_argument("--binary", type=Path, default=ROOT / "target/debug/of-game-server.exe")
    cli.add_argument("--resources", type=Path, default=ROOT.parent / "OF_SF/OverField-Server/resources")
    cli.add_argument("--pg-bin", type=Path, default=ROOT / ".local/pg/bin")
    cli.add_argument("--scratch", type=Path, default=ROOT)
    cli.add_argument("--screenshots", type=Path)
    cli.add_argument("--api-only", action="store_true")
    main(cli.parse_args())
