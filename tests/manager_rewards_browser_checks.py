"""Reward and inventory regressions for the isolated Rust/Edge workbench suite."""
import json
from pathlib import Path
from urllib.parse import urlencode
from uuid import uuid4


def verify_reward_workflows(js, until, get, post, query):
    from admin_console_browser_checks import _change, _click_btn, _nav

    post("mail.send", dict(request_id=str(uuid4()), scope="existing", title="Template round trip",
                           sender="browser", body="attachment regression", days=30,
                           rewards=[dict(item=101, quantity=7)]))
    _nav(js, until, "rewards")
    _click_btn(js, until, "投递历史")
    _click_btn(js, until, "复用模板")
    until(lambda: js("document.querySelector('[data-count=\"101\"]')?.value==='7'"))
    assert js("document.querySelector('[name=title]').value") == "Template round trip"
    _change(js, '[data-count="101"]', "13")
    _click_btn(js, until, "全物品图鉴")
    search = 'input[placeholder="输入物品中文名或数字模板 ID…"]'
    until(lambda: js("!!document.querySelector('#workbench table tbody tr button')"))
    # Delay a real lookup until a newer one has completed.
    js("""window.catalogFetch = window.fetch;
        window.fetch = async (url, options) => {
          const path = new URL(url, location.href);
          const response = await window.catalogFetch(url, options);
          if (path.pathname.endsWith('/rewards.catalog') && path.searchParams.get('query')==='101') {
            await new Promise(resolve => {window.releaseCatalog = resolve});
          }
          return response;
        };""")
    try:
        _change(js, search, "101")
        until(lambda: js("typeof window.releaseCatalog==='function'"))
        _change(js, search, "102")
        until(lambda: js("document.querySelector('#workbench tbody tr:first-child td')?.textContent==='#102'"))
        js("window.releaseCatalog(); new Promise(resolve=>setTimeout(resolve,60))")
        assert js("document.querySelector('#workbench tbody tr:first-child td').textContent") == "#102"
    finally:
        js("window.fetch=window.catalogFetch; window.releaseCatalog?.(); delete window.releaseCatalog")
    _change(js, search, "101")
    until(lambda: js("document.querySelector('#workbench tbody tr:first-child td')?.textContent==='#101'"))
    _click_btn(js, until, "+ 加入邮件")
    until(lambda: js("document.querySelector('[data-count=\"101\"]')?.value==='13'"))
    _change(js, '[name="title"]', "Draft restored")
    _click_btn(js, until, "立即投递邮件")
    until(lambda: js("document.querySelector('#workbench').textContent.includes('邮件已登记投递')"))
    saved = next(b for b in get("mail.list")["batches"] if b["title"] == "Draft restored")
    assert saved["rewards"] == [dict(item=101, quantity=13)]

    query("""INSERT INTO of_native_codes(code,kind,quota,rewards)
        SELECT 'PAGE_TEST_' || lpad(n::text,3,'0'),'redemption',0,'{"102":2}'
        FROM generate_series(1,91) n""")
    query("""INSERT INTO of_native_codes(code,kind,quota,rewards)
        VALUES ('PAGEXTESTX099','redemption',0,'{"102":3}')""")
    # Existing clients can still retrieve the complete list without pagination parameters.
    legacy = get("codes.list?include_names=true")
    assert len(legacy["codes"]) >= 92 and legacy["item_names"]["102"] and "has_more" not in legacy
    first = get("codes.list?limit=40&query=page_test_")
    second = get("codes.list?limit=40&query=page_test_&after=" + first["codes"][-1]["code"])
    last = get("codes.list?limit=40&query=page_test_&after=" + second["codes"][-1]["code"])
    assert [len(p["codes"]) for p in (first, second, last)] == [40, 40, 11]
    assert first["has_more"] and second["has_more"] and not last["has_more"]
    assert [r["code"] for p in (first, second, last) for r in p["codes"]] == [
        f"PAGE_TEST_{n:03}" for n in range(1, 92)]
    _click_btn(js, until, "兑换码管理")
    code_filter = 'input[aria-label="筛选兑换码"]'
    until(lambda: js("!!document.querySelector('[aria-label=\"筛选兑换码\"]')"))
    js("window.codeFilter=document.querySelector('[aria-label=\"筛选兑换码\"]');window.codeFilter.focus()")
    _change(js, code_filter, "page_test_")
    until(lambda: js("document.querySelector('#workbench tbody tr strong')?.textContent==='PAGE_TEST_001'"))
    assert js("document.querySelectorAll('#workbench tbody tr').length===40 && document.activeElement===window.codeFilter")
    _click_btn(js, until, "下一页", "#workbench .panel-foot")
    until(lambda: js("document.querySelector('#workbench tbody tr strong')?.textContent==='PAGE_TEST_041'"))
    _click_btn(js, until, "停用", "#workbench tbody tr:first-child")
    until(lambda: js("document.querySelector('#workbench tbody tr:first-child')?.textContent.includes('已停用')"))
    assert js("window.codeFilter.isConnected && window.codeFilter.value==='page_test_'")
    _click_btn(js, until, "上一页", "#workbench .panel-foot")
    until(lambda: js("document.querySelector('#workbench tbody tr strong')?.textContent==='PAGE_TEST_001'"))
    from manager_codes_browser_checks import verify_codes
    verify_codes(js, until, get, query)
    from manager_bulk_browser_checks import verify_bulk, verify_bulk_roundtrip
    verify_bulk(js, get)
    verify_bulk_roundtrip(js, until, get, query)

    inventory = js("""(async () => {
      const {createInventoryView} = await import('/admin/features/players/inventory.js');
      const mount = document.createElement('div');
      document.body.append(mount);
      try {
        const data = Array.from({length:10003}, (_,i) => ({
          item_id:i+1, instance_id:100000+i, name:'背包样本 '+(i+1), kind:'weapon', group:'测试', count:1,
        }));
        Object.assign(data.at(-1), {kind:'inscription', level:10, editable:false});
        createInventoryView()(mount, {account:{has_character:true}, bag_items:data,
          instance_items:data, instance_counts:{weapon:data.length}}, () => {}, () => {});
        const table = () => mount.querySelector('.inv-scroll');
        const counts = [table().querySelectorAll('tbody tr').length];
        const next = [...table().nextElementSibling.querySelectorAll('button')].find(b=>b.textContent==='下一页');
        next.click();
        const nextStack = table().querySelector('strong').textContent;
        const search = mount.querySelector('[aria-label="筛选背包物品"]');
        search.focus(); search.value='背包样本 10003'; search.dispatchEvent(new Event('input'));
        counts.push(table().querySelectorAll('tbody tr').length);
        const focusKept = document.activeElement===search && table().textContent.includes('#10003');
        const rune = table().textContent.includes('Lv.10') && !table().textContent.includes('独立外观');
        mount.querySelector('button[data-view=instances]').click();
        counts.push(table().querySelectorAll('tbody tr').length);
        const instance = mount.querySelector('[aria-label="筛选实例物品"]');
        instance.value='110002'; instance.dispatchEvent(new Event('input'));
        counts.push(table().querySelectorAll('tbody tr').length);
        return {counts,nextStack,focusKept,rune,instance:table().textContent.includes('实例 #110002')};
      } finally { mount.remove(); }
    })()""")
    assert inventory == dict(counts=[40, 1, 40, 1], nextStack="背包样本 41", focusKept=True, rune=True,
                             instance=True), inventory
    verify_catalog_search(get)
    print("PASS mail template/catalog round trip and delivery, out-of-order reward search, "
          "91-code literal search and cursor pages, 10,003 stacks and instances with bounded DOM")


def verify_catalog_search(get):
    catalog_path = Path(__file__).resolve().parents[1] / "crates/game-server/content/manager-rewards.json"
    catalog = json.loads(catalog_path.read_text(encoding="utf-8"))
    def expected(row, channel):
        # Only mail promotes the bulk tier to the full unsigned stack size.
        limits = dict(mail=4294967295 if row[3] == 1_000_000 else row[3], inventory=row[3], codes=row[4])
        item = dict(id=row[0], name=row[1], group=row[2], maximum=limits.get(channel, 0))
        if channel == "all":
            item["limits"] = limits
        return item

    for channel, maximum in (("mail", 3), ("inventory", 3), ("codes", 4), ("all", None)):
        eligible = [row for row in catalog if maximum is None or row[maximum]]
        groups = sorted({row[2] for row in eligible})
        if channel in ("mail", "codes"):
            full = get("rewards.catalog?" + urlencode(dict(channel=channel, bulk="true")))
            assert full["total"] == len(eligible) == len(full["items"]), channel
            assert [item["id"] for item in full["items"]] == [row[0] for row in eligible], channel
        for search, group, offset in (("", "", 24), ("", groups[1], 24), ("101", "", 0),
                                      ("101", "", 1), ("00101", "", 0), ("礼包", "", 10),
                                      ("101", "nonexistent category", 0), ("\u3000101\u00a0", "", 0),
                                      ("\x1c101\x1f", "", 0), ("１０１", "", 0), ("ſ", "", 0),
                                      ("", " " + groups[1], 0), ("11150", "", 0), ("1201100", "", 0)):
            term = search.strip().casefold()
            matches = [r for r in eligible if (not group or group == r[2]) and
                       (str(r[0]) == term if term.isascii() and term.isdecimal() else term in r[1].casefold())]
            params = dict(channel=channel, offset=offset)
            if search:
                params["query"] = search
            if group:
                params["group"] = group
            result = get("rewards.catalog?" + urlencode(params))
            assert result["groups"] == groups and result["total"] == len(matches), (
                channel, repr(search), repr(group), offset, result["total"], len(matches))
            assert result["items"] == [expected(r, channel) for r in matches[offset:offset + 24]], (
                channel, repr(search), repr(group), offset)
