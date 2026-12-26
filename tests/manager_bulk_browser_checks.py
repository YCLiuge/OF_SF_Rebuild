"""Browser tests for large reward drafts and an isolated realm's real write path."""
from urllib.parse import urlencode


def verify_bulk(js, get):
    """Test edge cases with captured writes and the realm's live, read-only catalogue."""
    result = js(r"""(async () => {
      const {state} = await import('/admin/api.js');
      const {render:compose} = await import('/admin/features/rewards/compose.js');
      const {render:history} = await import('/admin/features/rewards/history.js');
      const {render:codes} = await import('/admin/features/rewards/codes.js');
      const {rewardPicker} = await import('/admin/reward_picker.js');
      const original = {fetch:window.fetch, confirm:window.confirm, operations:state.operations};
      const body = document.createElement('div');
      const check = (ok, label) => { if (!ok) throw Error(label); };
      const sleep = ms => new Promise(resolve=>setTimeout(resolve, ms));
      async function wait(test, label) {
        for (let n=0; n<400; n++) { if (test()) return; await sleep(15); }
        throw Error('timeout: ' + label + ' ' + body.innerText.slice(0,450));
      }
      const one = (selector, parent=body) => parent.querySelector(selector);
      const buttons = (parent, label) => Array.from(parent.querySelectorAll('button')).find(b=>b.textContent===label);
      function click(parent, label) {
        const button = buttons(parent, label);
        check(button && !button.disabled, label+' unavailable'); button.click();
      }
      function set(el, value, event='input') {
        el.value = value;
        el.dispatchEvent(new Event(event, {bubbles:true}));
      }
      const writes = [], bulkReads = [], prompts = [];
      const success = result => Response.json({ok:true, result});
      let pause, release, fail, conflict, batch, record, controller;
      const reset = () => {
        controller?.abort();
        body.replaceChildren();
        controller = new AbortController();
        return controller.signal;
      };
      const review = () => document.querySelector('dialog.reward-review[open]');
      const ready = () => !!one('.picker-grid:not([aria-busy]) input[data-item]');
      const inBounds = el => el.scrollWidth<=el.clientWidth+1;
      window.confirm = text => {prompts.push(text); return true;};
      window.fetch = async (input, init) => {
        const url = new URL(input, location.href);
        const op = url.pathname.split('/').at(-1);
        if (init?.method==='POST') {
          const data=JSON.parse(init.body);
          writes.push({op,data});
          if (conflict) return Response.json({ok:false,error:{code:'code_settings_changed'}},{status:409});
          return success({id:5, code:data.code, recipients_at_issue:10});
        }
        if (op==='mail.list') return url.searchParams.get('before')==='5' ?
          success({batches:[{...batch,id:4,title:'older',rewards:[],reward_count:0,mail_count:1}],next:null}) :
          success({batches:[batch],next:5});
        if (op==='codes.list') return success({codes:[record], total:1, enabled:1, item_names:{101:'金币'}});
        if (op==='rewards.catalog' && url.searchParams.get('bulk')==='true') {
          bulkReads.push(url.searchParams);
          if (pause) {
            pause=false;
            await new Promise(resolve=>{release=resolve});
            return success({total:1,items:[{id:102,maximum:1,name:'应被丢弃'}]});
          }
          if (fail) { fail=false; return success({total:2,items:[{id:102,maximum:1,name:'残缺'}]}); }
        }
        return original.fetch.call(window,input,init);
      };
      document.body.append(body);
      try {
        const draft = {mail:{scope:'existing', title:'批量测试', sender:'测试', body:'预览', days:30, rewards:[]},
          codes:{code:'', kind:'redemption', quota:'0', perPlayer:'1', expiry:'', rewards:[], query:'', status:'', expanded:false}};
        compose({body, draft, signal:reset()});
        await wait(() => one('[data-item="101"]'), 'mail picker');
        one('[data-item="101"]').click();
        set(one('[data-count="101"]'),'13');
        const group = one('[aria-label="奖励分类"]'), search = one('[aria-label="搜索物品名称或编号"]');
        set(group,'武器','change');
        await wait(ready,'weapons');
        click(body,'全选当前分类');
        await wait(()=>draft.mail.rewards.length>25,'all pages in category');
        const category = draft.mail.rewards.length-1;
        check(category>24 && draft.mail.rewards.slice(1).every(r=>r.group==='武器'),'weapon set');
        check(draft.mail.rewards[0].quantity===13 && body.querySelectorAll('.basket-item').length===8,'preserve & bound');
        const weapon=draft.mail.rewards.at(-1);
        set(search,'#'+weapon.id);
        await wait(()=>one('[data-item="'+weapon.id+'"]')?.checked,'search membership');
        click(body,'取消搜索结果');
        await wait(()=>draft.mail.rewards.length===category,'remove one match');
        click(body,'全选搜索结果');
        await wait(()=>draft.mail.rewards.length===category+1,'restore match');
        check(bulkReads.at(-1).get('query')===String(weapon.id) && bulkReads.at(-1).get('group')==='武器','filter scope');
        set(search,'');
        await wait(ready,'restore group');
        click(body,'取消当前分类');
        await wait(()=>draft.mail.rewards.length===1,'remove group');
        check(draft.mail.rewards[0].quantity===13,'keep outside quantity');

        pause=true;
        click(body,'全选所有物品');
        await wait(()=>release,'paused');
        click(body,'立即投递邮件');
        check(!writes.length && !review(),'no submit while pending');
        set(group,'','change');
        release();
        await wait(ready,'superseded request');
        check(draft.mail.rewards.length===1,'discard stale bulk');
        pause=true; release=null;
        click(body,'全选所有物品');
        await wait(()=>release,'paused manual');
        click(body,'取消操作'); release();
        fail=true;
        click(body,'全选所有物品');
        await wait(()=>one('.picker-bulk').innerText.includes('失败'),'reject truncated response');
        check(draft.mail.rewards.length===1,'no partial draft');
        set(group,'武器','change');
        await wait(ready,'restore weapons');
        const before=bulkReads.length;
        click(body,'全选所有物品');
        await wait(()=>draft.mail.rewards.length>10000,'full catalogue');
        check(bulkReads.length===before+1 && !bulkReads.at(-1).has('group') && !bulkReads.at(-1).has('query'),'all ignores filters');
        const count=draft.mail.rewards.length;
        check(draft.mail.rewards[0].quantity===13 && new Set(draft.mail.rewards.map(r=>r.id)).size===count,'bulk deduplicated');
        check(one('.mail-preview').textContent.length<350 && !one('.picker-grid input:not(:checked)'),'compact preview');
        const searchSelected=one('[aria-label="搜索已选物品"]');
        set(searchSelected,'#'+weapon.id);
        const weaponQty=one('[data-count="'+weapon.id+'"]');
        set(weaponQty,'0');
        set(searchSelected,'');
        check(!one('[data-count="'+weapon.id+'"]'),'quantity initially off page');
        click(body,'立即投递邮件');
        check(!writes.length && !review() && one('[data-count="'+weapon.id+'"]')?.value==='0','reveal invalid quantity');
        set(one('[data-count="'+weapon.id+'"]'),'1');
        click(body,'立即投递邮件');
        const popup=review();
        check(popup && popup.textContent.includes('当前已注册全体玩家') && popup.textContent.includes(count.toLocaleString('zh-CN')),'recipient and count');
        check(inBounds(popup) && inBounds(one('.panel-body',popup)) && inBounds(one('.reward-picker')),'fit bulk view');
        check(popup.querySelectorAll('.reward-line').length===12 && one('.solid-btn',popup).disabled,'guarded paged review');
        set(one('[aria-label="搜索明细"]',popup),'#'+weapon.id);
        check(one('.reward-lines',popup).textContent.includes('#'+weapon.id),'locate selected item in review');
        click(popup,'返回修改');
        await wait(()=>!draft.busy,'cancelled');
        check(!writes.length && draft.mail.rewards.length===count,'cancel preserves draft');
        click(body,'立即投递邮件');
        one('.reward-ack input',review()).click();
        click(review(),'确认投递');
        await wait(()=>!draft.busy,'mail accepted');
        check(writes.length===1 && writes[0].data.rewards.length===count &&
          writes[0].data.rewards.find(r=>r.item===101).quantity===13,'exact write once');
        batch={...writes[0].data,id:5,issued:10,expires:2592010,recipients_at_issue:10,mail_count:100,reward_count:count};
        let nav;
        await history({body, draft, signal:reset(), navigate:tab=>{nav=tab}});
        check(!one('.reward-line') && body.innerText.length<450 && body.innerText.includes('100 封'),'history collapsed');
        click(body,'加载更早批次');
        await wait(()=>body.innerText.includes('older'),'short history page');
        check(!buttons(body,'加载更早批次'),'stop at final page');
        click(body,'返回最新');
        await wait(()=>one('.reward-details summary'),'back to newest');
        one('.reward-details summary').click();
        await wait(()=>one('.reward-line'),'history details');
        check(body.querySelectorAll('.reward-line').length===12,'bounded history');
        click(body,'复用模板');
        check(nav==='mail' && draft.mail.rewards.length===count,'history keeps all');
        compose({body, draft, signal:reset()});
        check(body.querySelectorAll('.basket-item').length===8 && draft.mail.rewards.length===count,'restore huge template');
        click(body,'清空已选');
        check(!draft.mail.rewards.length,'clear all');
        record={code:'SAMPLE',kind:'redemption',source:'issued',enabled:false,quota:0,used:4,
          per_player_limit:1,status:'disabled',expires_at:null,revision:'a',rewards:{101:2},reward_count:1};
        await codes({body,draft,signal:reset()});
        click(body,'签发新兑换码');
        set(one('[name=code]'),'BIG_CODE');
        await wait(ready,'code picker');
        click(one('#codes-issuer'),'全选所有物品');
        await wait(()=>draft.codes.rewards.length>10000,'code all');
        const codeCount=draft.codes.rewards.length;
        check(one('.codes-form').innerText.length<650,'bounded issue summary');
        click(body,'签发兑换码');
        check(review() && one('.solid-btn',review()).disabled,'issue gated');
        one('.reward-ack input',review()).click();
        click(review(),'确认签发');
        await wait(()=>!draft.busy,'issue accepted');
        check(writes.length===2 && writes[1].data.rewards.length===codeCount && !writes[1].data.update_settings,'issue all');
        record.rewards=Object.fromEntries(writes[1].data.rewards.map(r=>[r.item,r.quantity]));
        record.reward_count=codeCount;
        await codes({body,draft,signal:reset()});
        check(!one('.reward-line') && one('.codes-contents').innerText.length<100,'large code summary');
        const list=one('.codes-list');
        list.style.inlineSize='min(306px,100%)';
        one('.reward-details summary').click();
        await wait(()=>one('.reward-line'),'issued reward details');
        check(inBounds(one('.table-wrap')) && inBounds(one('.reward-page',list)) && inBounds(one('.codes-actions')),'narrow code details');
        list.style.removeProperty('inline-size');
        click(body,'编辑设置');
        const dialog=one('.codes-settings');
        check(inBounds(dialog) && inBounds(one('.grid-mail',dialog)), 'editor fits');
        check(dialog.querySelectorAll('.basket-item').length===8 && one('[type=submit]',dialog).disabled,'bounded editor');
        set(one('[name=new_quota]',dialog),'2');
        check(one('[type=submit]',dialog).disabled,'quota below used');
        set(one('[name=new_quota]',dialog),'25');
        set(one('[name=new_per_player_limit]',dialog),'5');
        set(one('[name=new_enabled]',dialog),'true','change');
        set(one('[name=new_expires_at]',dialog),'2035-01-18T08:15');
        set(one('[aria-label="搜索已选物品"]',dialog),'#101');
        set(one('[data-count="101"]',dialog),'12');
        click(dialog,'保存设置');
        check(review() && review().innerText.includes('已领记录保留'),'changes reviewed');
        one('.reward-ack input',review()).click();
        click(review(),'确认修改');
        await wait(()=>!draft.busy,'edit accepted');
        const edit=writes.at(-1).data;
        check(writes.length===3 && edit.code==='SAMPLE' && edit.revision==='a' && edit.update_settings===true &&
          edit.quota===25 && edit.per_player_limit===5 && edit.expires_at==='2035-01-18 08:15:00' &&
          edit.enabled===true && edit.rewards.length===codeCount && edit.rewards.find(r=>r.item===101).quantity===12 &&
          !('kind' in edit) && !('used' in edit),'guarded full update');

        state.operations={...original.operations};
        delete state.operations['codes.withdraw'];
        delete state.operations['rewards.catalog'];
        record.rewards={101:1};record.reward_count=1;
        await codes({body,draft,signal:reset()});
        click(body,'编辑设置');
        const limited=one('.codes-settings');
        check(!one('[name=new_enabled]',limited) && !one('.picker-bulk',limited),'insufficient grants');
        set(one('[name=new_per_player_limit]',limited),'3');
        conflict=true;
        click(limited,'保存设置');
        await wait(()=>!draft.busy,'conflict');
        const change=writes.at(-1).data;
        check(!('enabled' in change) && !('rewards' in change) && writes.length===4,'omit unchanged or unauthorized fields');
        check(one('[form=code-settings]',limited).disabled && one('[role=alert]',limited).innerText.includes('变更'),'stale edit blocked');
        click(limited,'关闭');
        await wait(()=>!one('.codes-settings'),'dispose editor');
        const manual=rewardPicker('codes',()=>{},{signal:reset()});
        body.append(manual.host);
        for(let id=1;id<=21;id++){
          set(one('[aria-label="物品编号"]'), String(id));
          click(body,'添加物品');
        }
        check(manual.values().length===21 && body.querySelectorAll('.basket-item').length<=8,'manual IDs beyond old cap');
        set(one('[aria-label="物品编号"]'), '3');
        click(body,'添加物品');
        check(manual.values().length===21 && document.activeElement.dataset.count==='3','deduplicate and locate known ID');
        manual.setItems([{id:101,maximum:0,quantity:1}]);
        check(!manual.reportValidity() && !one('.qty-presets') && one('.basket-item').innerText.includes('已不可发'),
          'historical template with a blocked item cannot be resent');
        delete state.operations['codes.issue'];
        await codes({body,draft,signal:reset()});
        check(!one('.codes-edit') && !one('#codes-issuer'),'read-only permissions');
        state.operations=original.operations;
        const inv=rewardPicker('inventory',()=>{},{signal:reset()});
        body.append(inv.host);
        inv.setItems(batch.rewards.slice(0,20).map(r=>({id:r.item,quantity:1})));
        check(inv.values().length===16 && !one('.picker-bulk'),'inventory cap retained');
        return {count,codeCount,category};
      } finally {
        controller?.abort();
        body.remove();
        state.operations=original.operations;
        window.fetch=original.fetch;
        window.confirm=original.confirm;
      }
    })()""")
    def total(**params):
        return get("rewards.catalog?" + urlencode(params))["total"]
    assert result == dict(count=total(channel="mail"), codeCount=total(channel="codes"),
                          category=total(channel="mail", group="武器")), result
    print("PASS bulk mail/code previews, filtered and cancelled picks, bounded history, permissions and revisions", result)


def verify_bulk_roundtrip(js, until, get, query):
    """Run only in rust_manager_browser's throwaway local realm with a synthetic recipient."""
    from admin_console_browser_checks import _change, _click_btn

    assert js("['127.0.0.1','localhost','[::1]'].includes(location.hostname)")
    query("""INSERT INTO of_native_players(uid,slot,username,name,name_key,salt,verifier)
        VALUES (600000013,'bulk-ui','bulk-ui','BulkUI','bulkui','','')""")

    def select_and_review(channel, action):
        choice = get("rewards.catalog?channel=" + channel + "&bulk=true")
        ids = {row["id"] for row in choice["items"]}
        assert len(ids) == choice["total"] > 10000
        until(lambda: js("!!document.querySelector('#workbench .picker-grid:not([aria-busy]) [data-item]')"))
        _click_btn(js, until, "全选所有物品", "#workbench .picker-bulk")
        until(lambda: js("document.querySelector('#workbench .picker-bulk [role=status]')?.textContent.includes('已新增')"))
        assert js("document.querySelectorAll('#workbench .basket-item').length===8")
        _click_btn(js, until, action, "#workbench")
        until(lambda: js("!!document.querySelector('.reward-review[open]')"))
        assert js("document.querySelector('.reward-review .solid-btn').disabled")
        assert js("document.querySelectorAll('.reward-review .reward-line').length===12")
        if channel == "mail":
            assert js("document.querySelector('.reward-review').textContent.includes('账号「bulk-ui」')")
        js("document.querySelector('.reward-review input[type=checkbox]').click();"
           "document.querySelector('.reward-review .solid-btn').click()")
        return ids

    _click_btn(js, until, "投递游戏邮件")
    until(lambda: js("!!document.querySelector('#workbench [name=scope]')"))
    _change(js, '#workbench [name="scope"]', "account", "change")
    _change(js, '#workbench [name="username"]', "bulk-ui")
    _change(js, '#workbench [name="title"]', "Bulk desktop test")
    _change(js, '#workbench [name="body"]', "Disposable recipient only")
    mail_ids = select_and_review("mail", "立即投递邮件")
    until(lambda: js("document.querySelector('#workbench').textContent.includes('邮件已登记投递')"))
    sent = get("mail.list?limit=1")["batches"][0]
    assert sent["scope"] == "account" and sent["username"] == "bulk-ui" and sent["recipients_at_issue"] == 1
    assert sent["mail_count"] > 1 and sent["reward_count"] == len(sent["rewards"]) == len(mail_ids)
    assert {r["item"]: r["quantity"] for r in sent["rewards"]} == dict.fromkeys(mail_ids, 1)

    _click_btn(js, until, "兑换码管理")
    _click_btn(js, until, "签发新兑换码", ".codes-heading")
    _change(js, '#codes-issuer [name="code"]', "BULK_DESKTOP")
    code_ids = select_and_review("codes", "签发兑换码")
    until(lambda: js("!!document.querySelector('.codes-table tr[data-code=BULK_DESKTOP]')"))
    record = get("codes.list?query=BULK_DESKTOP&limit=1")["codes"][0]
    assert record["used"] == 0 and record["reward_count"] == len(code_ids)
    assert record["rewards"] == dict.fromkeys(map(str, code_ids), 1)
    print("PASS native mail and code writes for all eligible IDs", len(mail_ids), len(code_ids))
