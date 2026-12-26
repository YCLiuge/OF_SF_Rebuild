"""Issued-code and built-in-code checks for the disposable manager browser suite."""


def verify_codes(js, until, get, query):
    from admin_console_browser_checks import _change, _click_btn

    search = 'input[aria-label="筛选兑换码"]'
    status = 'select[aria-label="筛选兑换码状态"]'
    rows = "Array.from(document.querySelectorAll('.codes-table tr[data-code]'), r=>r.dataset.code)"

    def expect(*codes):
        until(lambda: js(rows) == list(codes))

    def adjust(code, previous, target):
        field = '.codes-limit-dialog [name="new_per_player_limit"]'
        source = get("codes.list?limit=1&query=" + code)["codes"][0]
        _click_btn(js, until, "调整", ".codes-table tr[data-code=" + code + "]")
        until(lambda: js("!!document.querySelector('.codes-limit-dialog[open]')"))
        assert js("document.querySelector('.codes-limit-dialog input').valueAsNumber") == previous
        assert js("document.querySelector('.codes-limit-dialog').textContent.includes('已领取次数继续计入')")
        for invalid in (str(previous), "0", "2.5", "10000001"):
            _change(js, field, invalid)
            assert js("document.querySelector('.codes-limit-dialog [type=submit]').disabled")
        _change(js, field, str(target))
        _click_btn(js, until, "保存上限", ".codes-limit-dialog")
        until(lambda: js("!document.querySelector('.codes-limit-dialog') && "
                         "document.querySelector('.codes-list').getAttribute('aria-busy')==='false'"))
        updated = get("codes.list?limit=1&query=" + code)["codes"][0]
        assert updated == dict(source, per_player_limit=target), (source, updated)
        assert js("document.querySelector('.codes-allowance span').textContent") == f"{target} 次"

    # This fixture also covers historic codes imported without a per-character override.
    query("""INSERT INTO of_native_codes(code,kind,quota,rewards,enabled,used,expires_at) VALUES
        ('DESK_ACTIVE','inherit',100,'{"102":1}',true,19,NULL),
        ('DESK_DISABLED','redemption',0,'{"102":1}',false,0,NULL),
        ('DESK_EXHAUSTED','redemption',5,'{"102":1}',true,5,NULL),
        ('DESK_EXPIRED','inherit',12,'{"102":1}',true,3,'2001-01-01 00:00:00')""")
    historical = get("codes.list?query=desk_&limit=40")
    assert historical["total"] == 4 and historical["enabled"] == 1
    assert all(row["source"] == "issued" and row["per_player_limit"] == 1 for row in historical["codes"])
    assert {item["code"] for item in historical["builtin_codes"]} >= {
        "OFWEAPONS", "OFPASS", "OFGEMS", "OFMONTH", "OFSALE"
    }
    _change(js, search, "desk_")
    expect("DESK_ACTIVE", "DESK_DISABLED", "DESK_EXHAUSTED", "DESK_EXPIRED")
    assert js("document.querySelector('.codes-caption').innerText.includes('可领取 1 个')")
    for key, label, usage in (("active", "可领取", "19 / 100"), ("exhausted", "已领完", "5 / 5"),
                              ("expired", "已过期", "3 / 12"), ("disabled", "已停用", "0 / 不限")):
        _change(js, status, key, "change")
        expect("DESK_" + key.upper())
        assert js("document.querySelector('.codes-state .tag').textContent") == label
        assert js("document.querySelector('.codes-limit').textContent") == usage
        assert js("document.querySelector('.codes-allowance span').textContent") == "1 次"
        assert js("!!document.querySelector('.codes-table .danger-btn')") == (key == "active")
        if key == "active":
            adjust("DESK_ACTIVE", 1, 4)
        elif key == "disabled":
            assert not js("!!document.querySelector('.codes-edit')")
    _change(js, status, "", "change")
    expect("DESK_ACTIVE", "DESK_DISABLED", "DESK_EXHAUSTED", "DESK_EXPIRED")

    # A late search response must not replace the newer, built-in-only match.
    js("""window.realCodeFetch=window.fetch;
        window.fetch=async (url, options)=>{
          const response=await window.realCodeFetch(url, options);
          const path=new URL(url, location.href);
          if(path.pathname.endsWith('/codes.list') && path.searchParams.get('query')==='desk_expired')
            await new Promise(resolve=>{window.releaseCodeSearch=resolve});
          return response;
        };""")
    try:
        _change(js, search, "desk_expired")
        until(lambda: js("typeof window.releaseCodeSearch==='function'"))
        _change(js, search, "ofweapons")
        until(lambda: js("document.querySelector('.codes-reference[open] [data-builtin=OFWEAPONS]')?.offsetHeight>0"))
        js("window.releaseCodeSearch();new Promise(resolve=>setTimeout(resolve,60))")
        expect()
        assert js("document.querySelectorAll('[data-builtin]').length===1 && "
                  "document.querySelector('.codes-reference').innerText.includes('整套武器') && "
                  "!document.querySelector('.codes-reference .danger-btn')")
    finally:
        js("window.fetch=window.realCodeFetch;window.releaseCodeSearch?.();"
           "delete window.realCodeFetch;delete window.releaseCodeSearch")

    _click_btn(js, until, "签发新兑换码", ".codes-heading")
    assert js("document.querySelector('[name=per_player_limit]').value==='1'")
    for invalid in ("0", "-1", "1.5", "10000001", ""):
        _change(js, "[name=per_player_limit]", invalid)
        assert js("!document.querySelector('[name=per_player_limit]').checkValidity()"), invalid
    _change(js, "[name=per_player_limit]", "3")
    _change(js, "[name=quota]", "7")
    _change(js, "[name=code]", "desk_repeat")
    _change(js, '[aria-label="搜索物品名称或编号"]', "102")
    until(lambda: js("!!document.querySelector('#codes-issuer [data-item=\"102\"]')"))
    js("""document.querySelector('#codes-issuer [data-item="102"]').click();
          window.oldConfirm=window.confirm;window.codePrompts=[];
          window.confirm=message=>{window.codePrompts.push(message);return true};
          const codeForm=document.querySelector('.codes-form');codeForm.requestSubmit();codeForm.requestSubmit();""")
    try:
        expect("DESK_REPEAT")
        prompts = js("window.codePrompts")
        assert len(prompts) == 1 and "全服共 7 次" in prompts[0] and "每角色限领 3 次" in prompts[0]
        issued = get("codes.list?query=DESK_REPEAT&limit=1")["codes"][0]
        assert (issued["per_player_limit"], issued["quota"], issued["used"]) == (3, 7, 0)
        assert js("document.querySelector('.codes-limit').textContent==='0 / 7' && "
                  "document.querySelector('.codes-allowance span').textContent==='3 次'")
        assert js("document.querySelector('[name=per_player_limit]').value==='1'")
    finally:
        js("window.confirm=window.oldConfirm;delete window.oldConfirm;delete window.codePrompts")
    adjust("DESK_REPEAT", 3, 1)

    # A narrow container is also used by the desktop manager when the sidebar is open.
    assert js("""(()=>{
      const list=document.querySelector('.codes-list');
      list.style.inlineSize='306px';
      try {
        return list.clientWidth<=306 && [...list.querySelectorAll('.codes-filters,.table-wrap,tr[data-code],.row-actions')]
          .every(el=>el.scrollWidth<=el.clientWidth+1);
      } finally {list.style.removeProperty('inline-size')}
    })()""")
    print("PASS historical and special codes, limit edits with usage retained, stale search, single issuance and narrow layout")
