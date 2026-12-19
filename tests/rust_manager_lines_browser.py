"""Run the embedded lines workbench against a real, temporary Manager and synthetic line data."""
from argparse import ArgumentParser
from contextlib import ExitStack
from pathlib import Path
from tempfile import TemporaryDirectory
import json
import time

from rust_manager_mod_browser import ROOT, isolated_postgres, wait, edge_page
from rust_manager_sakura import Realm, line, receipt


def test(args):
    with ExitStack() as stack:
        stack.enter_context(isolated_postgres(args.pg_bin))
        temp=Path(stack.enter_context(TemporaryDirectory(prefix="of-lines-ui-"))).resolve()
        realm=Realm(stack,args,temp/"realm",21500)
        view=["sakura.lines"]
        realm.create(realm.root,"reader",view)
        realm.create(realm.root,"editor",view+["sakura.manage"])
        now=int(time.time())
        routes=[]
        for i,label in enumerate(["江苏镇江","浙江宁波","湖北","山东枣庄","镇江 · 备用","枣庄 · 备用"]):
            item=line(42+i,25000+i)
            item.update(name="Route"+str(i+1),label=label,online=i!=3,maintenance=i==5,
                        note=["优先推荐","东部线路","测试入口","","备用线路","例行维护"][i],
                        traffic=[[now-j*3600,(j*j*50324434+12941)%(2147483648//(i+1))]
                                 for j in range(168) if j%11!=6])
            routes.append(item)
        account=dict(sampled_at=now,used_today=12242334232,remaining=841271329821,history_at=now,
                     daily=[["12-"+str(11+i),n*1024**3] for i,n in enumerate([7,16,13,21,8,17,12])])
        def report(**overrides):
            realm.publish(**dict(dict(lines=routes,excluded=0,account=account),**overrides))
        report()
        page=stack.enter_context(edge_page(f"http://127.0.0.1:{realm.port}/admin/",args.screenshots))
        js=page.js
        page.viewport(1440,900)
        def login(name):
            js("document.getElementById('admin-username').value="+json.dumps(name)+
                ";document.getElementById('admin-password').value="+json.dumps(realm.password)+
                ";document.getElementById('login').requestSubmit()")
            wait(lambda:js("!!document.querySelector('#operations [data-nav=sakura]') && !document.getElementById('workspace').hidden"))
            if js("location.hash!=='#sakura'"): page.click("#operations [data-nav=sakura]")
            page.route('sakura')
            wait(lambda: js("document.querySelectorAll('.line-row').length===6"))
        def logout():
            page.click('#logout')
            wait(lambda:js("document.getElementById('workspace').hidden"))
        def refresh():
            page.click('.line-head-actions button')
            wait(lambda:js("!document.querySelector('.line-head-actions button').disabled"))
        login("reader")
        assert not js("!!document.querySelector('.line-edit')")
        assert js("document.querySelector('.line-summary').textContent.includes('5 / 6')")
        assert js("document.querySelector('.line-row[aria-pressed=true]').textContent.includes('山东枣庄')")
        page.click('.line-row[data-route-id="42"]')
        page.click('.line-period button','7 天')
        assert js("document.querySelectorAll('.line-graph .line-column').length===7")
        page.screenshot("line-reader")
        logout()
        login("editor")
        page.click('.line-row[data-route-id="42"]')
        js("document.documentElement.dataset.palette='azure'")
        for width,height in [(1440,900),(1120,800),(980,768),(768,1024),(390,844),(320,780)]:
            page.viewport(width,height)
            page.fits("lines "+str(width))
            if width in (1440,390):
                page.screenshot("lines-"+str(width))
        page.viewport(1280,850)
        js("document.documentElement.dataset.theme='dark'")
        page.screenshot("lines-dark")
        js("""const input=document.querySelector('#line-note'); input.value='晚间线路';
            input.dispatchEvent(new Event('input',{bubbles:true}));""")
        assert not js("document.querySelector('.line-edit [type=submit]').disabled")
        refresh()
        assert js("document.getElementById('line-note').value==='晚间线路'")
        page.click('.line-edit [type=submit]')
        wait(realm.command.exists)
        cmd=json.loads(realm.command.read_bytes())
        assert cmd["change"]["edit"]==dict(action="note",note="晚间线路")
        routes[0].update(revision="e"*64,note="晚间线路")
        report(receipt=receipt(cmd["request"],"stored"))
        wait(lambda:js("document.querySelector('.line-feedback').textContent.includes('更新已确认')"))
        page.click('.line-controls .line-pair button','标记维护')
        wait(lambda:json.loads(realm.command.read_bytes())["request"]!=cmd["request"])
        cmd=json.loads(realm.command.read_bytes())
        assert cmd["change"]["edit"]==dict(action="maintenance",maintenance=True)
        routes[0].update(revision="c"*64,maintenance=True)
        report(receipt=receipt(cmd["request"],"stored"))
        wait(lambda:js("document.querySelector('.line-controls .line-pair button').textContent==='结束维护标记'"))
        assert js("document.querySelector('.line-row[aria-pressed=true] .good').textContent==='在线'")
        report(provider_error=True,excluded=1,sampled_at=now-500,receipt=receipt(cmd["request"],"stored"))
        refresh()
        assert js("document.querySelector('.line-controls .line-pair button').disabled")
        assert js("document.querySelector('.alert-banner:not([hidden])').textContent.includes('暂时只读')")
        print("PASS embedded Manager reader/editor, six widths, draft, receipts, marker, stale status")


if __name__=="__main__":
    cli=ArgumentParser(description=__doc__)
    cli.add_argument("--binary",type=Path,default=ROOT/"target/debug/of-game-server.exe")
    cli.add_argument("--pg-bin",type=Path,default=ROOT/".local/pg/bin")
    cli.add_argument("--resources",type=Path,default=ROOT.parent/"OverField-Server/resources")
    cli.add_argument("--screenshots",type=Path)
    test(cli.parse_args())
