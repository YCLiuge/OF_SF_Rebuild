"""Measure the painted Edge workbenches at 390 CSS pixels using a synthetic alert."""
import json


def measure(page, output):
    js, command = page.js, page.command
    page.viewport(390, 844)
    command("DOM.enable", {})
    command("CSS.enable", {})
    report = {}
    js("""window.realManagerFetch=window.fetch;
        window.fetch=async (...args)=>{
          const response=await window.realManagerFetch(...args);
          if (!String(args[0]).endsWith('/operations/realm.telemetry') || !response.ok) return response;
          const body=await response.json(); body.result.counts.pending_reports=12345;
          return new Response(JSON.stringify(body),{status:200,headers:response.headers});
        };
        document.getElementById('global-refresh').click()""")
    page.wait(lambda: js("document.querySelector('[data-nav=moderation] .warn')?.textContent==='12345' "
                         "&& !!document.querySelector('.tone-rose .tag.warn')"))

    def text_colors(selector):
        params = json.dumps(selector)
        js(f"document.querySelector({params}).scrollIntoView({{block:'center',behavior:'instant'}})")
        doc = command("DOM.getDocument", {})["root"]["nodeId"]
        node = command("DOM.querySelector", dict(nodeId=doc, selector=selector))["nodeId"]
        backgrounds = command("CSS.getBackgroundColors", dict(nodeId=node)).get("backgroundColors", [])
        assert backgrounds, ("Could not resolve painted background", selector)
        return js("""(([selector,backgrounds])=>{
            const s=getComputedStyle(document.querySelector(selector));
            const c=document.createElement('canvas').getContext('2d',{willReadFrequently:true});
            function rgba(color) { c.clearRect(0,0,1,1); c.fillStyle=color; c.fillRect(0,0,1,1);
              return Array.from(c.getImageData(0,0,1,1).data); }
            function luminance(rgb) { return rgb.slice(0,3).reduce((n,v,i)=>{
              v/=255; return n+[.2126,.7152,.0722][i]*(v<=.04045?v/12.92:((v+.055)/1.055)**2.4); },0); }
            const fg=rgba(s.color);
            const ratios=backgrounds.map(bg=>{const b=rgba(bg);
              const composited=fg.map((v,i)=>v*fg[3]/255+b[i]*(1-fg[3]/255));
              const a=luminance(composited),z=luminance(b);
              return (Math.max(a,z)+.05)/(Math.min(a,z)+.05); });
            return { foreground:s.color,backgrounds,font:s.fontSize,contrast:Math.min(...ratios) };
        })(""" + json.dumps([selector, backgrounds]) + ")")

    def hitboxes(selector):
        return js("""(s=>Array.from(document.querySelectorAll(s)).filter(n=>n.getClientRects().length
            && (!n.closest('details:not([open])') || n.matches('details>summary')))
          .map(n=>{n.scrollIntoView({block:'center',inline:'nearest',behavior:'instant'});const b=n.getBoundingClientRect();
            return {name:n.id||n.getAttribute('aria-label')||n.textContent.trim(),width:Math.round(b.width*10)/10,
              height:Math.round(b.height*10)/10,centerHit:n.contains(document.elementFromPoint(b.x+b.width/2,b.y+b.height/2))};}))("""
                  + json.dumps(selector) + ")")

    for theme in ("light", "dark"):
        if theme == "dark":
            page.click("#display-settings summary")
            page.click("#theme-toggle")
            page.click("#display-settings summary")
        assert js("document.documentElement.dataset.theme") == theme
        js("""Promise.all(document.getAnimations().filter(a=>Number.isFinite(a.effect?.getTiming().iterations))
                 .map(a=>a.finished.catch(()=>{})))""")
        colors = {}
        for label, selector in {"heading":".wb-title","body":".kpi-label","secondary":".kpi-sub",
            "pageSub":".wb-sub","alertLabel":".tone-rose .tag.warn","alertCount":".tone-rose .kpi-val",
            "primaryButton":".wb-actions .solid-btn","quietButton":".wb-actions .ghost-btn"}.items():
            colors[label] = text_colors(selector)
        js("window.scrollTo(0,0)")
        page.screenshot(f"alert-{theme}-390")
        controls = hitboxes(".topbar button, .topbar summary, .wb-actions button, .quick-chip")
        page.click("#display-settings summary")
        page.fits("open appearance menu")
        appearance = hitboxes(".display-panel button")
        page.click("#display-settings summary")
        page.click("#nav-toggle")
        for label, selector in {"rail":".rail-item[data-nav=world] .rail-item-main span",
            "railGroup":".rail-group-label","railActive":".rail-item[aria-current=true] .rail-item-main span",
            "railAlert":".rail-item[data-nav=moderation] .rail-badge.warn"}.items():
            colors[label] = text_colors(selector)
        page.screenshot(f"alert-menu-{theme}-390")
        controls += hitboxes("#operations [data-nav=moderation]")
        report[theme] = dict(controls=controls, appearance=appearance, colors=colors,
            high_alert=js("""({overview:document.querySelector('.tone-rose .kpi-val').textContent,
                label:document.querySelector('.tone-rose .tag.warn').textContent,
                nav:document.querySelector('[data-nav=moderation] .warn').textContent})"""))
        page.click("#nav-toggle")
    page.click("#nav-toggle")
    page.click("#operations [data-nav=players]")
    page.route("players")
    report["player_filters"] = hitboxes("#workbench button[data-qf],#workbench button[type=submit]")
    js("window.fetch=window.realManagerFetch")
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf8")
    for theme in ("light", "dark"):
        for label, item in report[theme]["colors"].items():
            minimum = 3 if label in ("heading", "alertCount") else 4.5
            assert item["contrast"] >= minimum, (theme, label, item)
        for target in report[theme]["controls"] + report[theme]["appearance"]:
            assert target["centerHit"] and min(target["width"], target["height"]) >= 44, (theme, target)
    assert all(t["centerHit"] and min(t["width"], t["height"]) >= 24 for t in report["player_filters"])
    print("PASS measured real mobile target sizes, painted light/dark contrast and synthetic high-alert state")
