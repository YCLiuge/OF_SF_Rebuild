"""Render current and unavailable telemetry through the shipped operator workbench."""
def install_sample():
    return """window.managerFixtureFailure=false;
        window.managerFixtureFetch=window.fetch; window.managerFixturePending=3; window.managerFixtureReads=0;
        window.fetch=async (...args)=>{
          if (!String(args[0]).endsWith('/operations/realm.telemetry')) return window.managerFixtureFetch(...args);
          window.managerFixtureReads++;
          if (window.managerFixtureHold) await new Promise(resolve=>window.managerFixtureRelease=resolve);
          if (window.managerFixtureFailure) return new Response(JSON.stringify({ok:false,error:{message:'Test sample unavailable'}}),
            {status:503,headers:{'Content-Type':'application/json'}});
          const response=await window.managerFixtureFetch(...args);
          if (!response.ok) return response;
          const body=await response.json(); body.result.counts.pending_reports=window.managerFixturePending;
          return new Response(JSON.stringify(body),{status:200,headers:{'Content-Type':'application/json'}});
        }"""


def verify_sample(page, *, moderator):
    js, wait = page.js, page.wait
    js(install_sample())
    section = "document.querySelector('.overview-attention')"
    sample = "document.querySelector('.overview-sample')"
    try:
        page.click("#operations [data-nav=overview]")
        page.route("overview")
        wait(lambda: js(f"{sample}?.dataset.state==='current'"))
        if not moderator:
            assert not js("!!document.querySelector('[data-nav=moderation]') || "
                "Array.from(document.querySelectorAll('.overview-attention button,.overview-attention a'))"
                ".some(b=>b.textContent.includes('处理举报'))")
            return
        wait(lambda: js(f"{section}?.innerText.includes('3') && {section}.innerText.includes('待审核举报')"))
        assert js(f"Boolean(document.querySelector('.wb-title').compareDocumentPosition({section}) & Node.DOCUMENT_POSITION_FOLLOWING)")
        has_action = js(f"Array.from({section}.querySelectorAll('button,a')).some(b=>b.textContent.includes('处理举报'))")
        assert has_action
        page.click(".wb-actions button", "自动刷新：关")
        js(f"window.managerFocusedReview={section}.querySelector('button');"
           "window.managerFocusedReview.focus();window.managerFixturePending=4")
        wait(lambda: js(f"{section}.innerText.includes('待审核举报 4 条')"))
        assert js("window.managerFocusedReview===document.activeElement")
        page.click(".wb-actions button", "调整连接上限")
        field = "document.querySelector('.cap-editor input[type=number]')"
        js(f"window.managerEditedCap={field};window.managerEditedCap.focus();window.managerEditedCap.select()")
        page.command("Input.insertText", {"text": "1234"})
        page.key("ArrowLeft", "ArrowLeft", 37)
        js("window.managerFixturePending=5")
        wait(lambda: js(f"{section}.innerText.includes('待审核举报 5 条')"))
        assert js("document.activeElement===window.managerEditedCap && window.managerEditedCap.value==='1234'")
        page.command("Input.insertText", {"text": "5"})
        assert js("window.managerEditedCap.value==='12354'"), "Polling moved the numeric edit caret"
        page.click(".cap-editor button", "收起")
        # Headless Edge stays foreground. Deliver a controlled visibility change and let a real poll interval expire.
        before = js("""Object.defineProperty(document,'hidden',{configurable:true,value:true});
            document.dispatchEvent(new Event('visibilitychange'));window.managerHiddenSince=performance.now();
            window.managerFixtureReads""")
        try:
            wait(lambda: js("performance.now()-window.managerHiddenSince>=16000"), seconds=25)
            assert js("window.managerFixtureReads") == before, "Hidden tab issued a telemetry request"
        finally:
            js("window.managerFixturePending=6;delete document.hidden;document.dispatchEvent(new Event('visibilitychange'))")
        wait(lambda: js("window.managerFixtureReads") > before)
        wait(lambda: js(f"{sample}.dataset.state==='current' && {section}.innerText.includes('待审核举报 6 条')"))
        js("window.managerFixtureHold=true;window.managerFixturePending=0")
        page.click(".wb-actions button", "立即刷新")
        wait(lambda: js("typeof window.managerFixtureRelease==='function'"))
        wait(lambda: js(f"{sample}.dataset.state==='stale' && {sample}.innerText.includes('过期')"), seconds=45)
        js("window.managerFixtureHold=false;window.managerFixtureRelease()")
        wait(lambda: js(f"{sample}.dataset.state==='current' && {section}.hidden"))
        js("window.managerFixturePending=3")
        page.click(".wb-actions button", "立即刷新")
        wait(lambda: js(f"!{section}.hidden && {section}.innerText.includes('待审核举报 3 条')"))
        page.click(".wb-actions button", "自动刷新 15s")
        page.click(".wb-actions button", "自动刷新 30s")
        page.click(".overview-attention button", "处理举报")
        page.route("moderation")
        page.click("#operations [data-nav=overview]")
        page.route("overview")
        wait(lambda: js(f"{sample}?.dataset.state==='current'"))
        js("window.managerFixtureFailure=true")
        page.click(".wb-actions button", "立即刷新")
        wait(lambda: js(f"{sample}?.dataset.state==='stale'"))
        assert js(f"{sample}.innerText.includes('更新失败') && {sample}.innerText.includes('上次成功采样')")
        assert js("document.getElementById('live-pill').dataset.state!=='ok' && "
                  "!document.getElementById('live-pill-text').textContent.includes('运行中')")
        # A fresh document with no prior successful sample must not present the cached totals as live.
        started = js("performance.timeOrigin")
        page.command("Page.enable", {})
        page.command("Network.enable", {})
        page.command("Network.setBlockedURLs", {"urls": ["*/admin/v1/operations/realm.telemetry"]})
        try:
            page.command("Page.reload", {"ignoreCache": True})
            wait(lambda: js("performance.timeOrigin") != started)
            wait(lambda: js(f"{sample}?.dataset.state==='error'"))
            assert js(f"{sample}.innerText.includes('读取失败')")
        finally:
            page.command("Network.setBlockedURLs", {"urls":[]})
            page.command("Network.disable", {})
    finally:
        js("delete document.hidden")
        js("if (window.managerFixtureFetch) window.fetch=window.managerFixtureFetch")
    print("PASS a pending report has a permission-gated action; stale and first-read outage states are distinct")
