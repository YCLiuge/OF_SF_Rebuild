/** Run with node tests/manager_safety_browser.mjs. All controls use synthetic rules. */
import assert from 'node:assert/strict';
import { fixture, browser, failures, button, tab, fits } from './manager_duty_fixture.mjs';

const categories = ['actions','movement','requests','skills','fireworks','chat_speed','mod','login','logout','chat_repeat'];
const defaults = { nearby_ms:1000, world_ms:3000, private_ms:1000, repeat_max:2, repeat_seconds:90 };
function data() {
  return { revision:40, consecutive:3, chat:{ ...defaults,world_ms:1800 }, rules:categories.map((category,i) => ({
    category, window_ms:category === 'login' || ['logout','chat_repeat'].includes(category) ? 15000 : 1000,
    min_warn:5, min_kick:20, max:500, default_warn:10+i, default_kick:['logout','chat_repeat'].includes(category) ? 0 : 40+i,
    warn:i===0 ? 0 : 10+i, kick:i===0 || ['logout','chat_repeat'].includes(category) ? 0 : 40+i, can_kick:!['logout','chat_repeat'].includes(category),
  })) };
}

async function saveAndRestore() {
  const {page,writes,reads} = await fixture(undefined,data());
  await tab(page,'检测阈值');
  await page.getByText('版本 40').waitFor();
  assert.equal(await page.locator('.safety-row').count(),10);
  assert.equal(await page.locator('.safety-row').getByText('每 15 秒').count(),3);
  assert.equal(await page.getByLabel('登出处理方式').locator('[value=kick]').count(),0);
  assert.equal(await page.getByLabel('动作请求告警次数').isVisible(),false);
  await fits(page,'safety-desktop');
  await page.getByLabel('动作请求处理方式').selectOption('kick');
  await page.getByLabel('动作请求告警次数').fill('0');
  await button(page,'预览修改').click();
  assert(await page.getByLabel('动作请求告警次数').evaluate(e => e===document.activeElement));
  await page.getByLabel('动作请求告警次数').fill('30');
  await page.getByLabel('动作请求断线次数').fill('30');
  await page.getByText('断线次数要高于告警次数', { exact:false }).waitFor();
  await button(page,'保存更改').click();
  assert.equal(writes.length,0);
  await page.getByLabel('动作请求断线次数').fill('31');
  await page.getByLabel('移动请求处理方式').selectOption('warn');
  await page.getByLabel('烟花请求处理方式').selectOption('off');
  const chat = { nearby_ms:100,world_ms:60000,private_ms:200,repeat_max:10,repeat_seconds:5 };
  for (const [key,value] of Object.entries(chat)) {
    const field = page.locator('[name=' + key + ']');
    await field.fill('0');
    assert.equal(await field.getAttribute('aria-invalid'),'true');
    await field.fill(String(value));
    assert.equal(await field.getAttribute('aria-invalid'),'false');
  }
  await button(page,'保存更改').click();
  const box = page.locator('dialog[open]');
  await box.getByText('改为 停用检测').waitFor();
  assert.equal(writes.length,0);
  await fits(page,'safety-preview');
  await button(box,'继续编辑').click();
  await button(page,'预览修改').click();
  await button(box,'确认保存').click();
  await page.getByText('版本 41').waitFor();
  assert.equal(writes.length,1);
  const rules = data().rules.map(({category,warn,kick})=>({category,warn,kick}));
  Object.assign(rules[0],{warn:30,kick:31});
  rules[1].kick=0;
  rules[4].warn=rules[4].kick=0;
  assert.deepEqual(writes[0],{op:'safety.set',data:{revision:40,rules,chat}});
  assert((await page.locator('#dirty-banner').isHidden()));
  await button(page,'恢复推荐值').click();
  assert.equal(writes.length,1);
  await button(page,'预览修改').click();
  await button(box,'确认保存').click();
  await page.getByText('版本 42').waitFor();
  const recommended = data().rules.map(({category,default_warn:warn,default_kick:kick})=>({category,warn,kick}));
  assert.deepEqual(writes.at(-1).data,{revision:41,rules:recommended,chat:defaults});
  assert.equal(reads.filter(r=>r.op==='safety.get').length,1);
  await page.close();
}

async function permissionsAndConflict() {
  const only = await fixture(['safety.get'],data());
  assert.equal(await only.page.locator('.safety-form :enabled').count(),0);
  assert.equal(await button(only.page,'恢复推荐值').count(),0);
  await only.page.close();
  const write = await fixture(['safety.set','realm.online'],data());
  assert.equal(await write.page.getByRole('tab',{ name:'检测阈值' }).count(),0);
  await write.page.locator('[data-nav=granted]').click();
  await write.page.getByLabel('选择管理操作').selectOption('safety.set');
  assert.equal(await write.page.locator('.granted-operation button[type=submit]').count(),0);
  assert(!write.reads.some(r => r.op === 'safety.get'));
  await write.page.close();
  const state = data();
  const f = await fixture(['safety.get','safety.set','realm.online'],state);
  const {page} = f;
  await tab(page,'检测阈值');
  const field = page.getByLabel('重复消息上限');
  await field.fill('7');
  page.once('dialog',d => d.dismiss());
  await tab(page,'在线玩家');
  assert.equal(await field.inputValue(),'7');
  f.conflict=true;
  state.revision=43;
  state.chat.repeat_max=8;
  await button(page,'预览修改').click();
  await button(page,'确认保存').click();
  await page.getByText('其他管理员已更新配置',{exact:false}).waitFor();
  assert.equal(await field.inputValue(),'7');
  assert(await button(page,'预览修改').isDisabled());
  await button(page,'保存更改').click();
  assert.equal(f.writes.length,1);
  page.once('dialog',d => d.accept());
  await button(page,'重新读取').click();
  await page.getByText('版本 43').waitFor();
  assert.equal(await field.inputValue(),'8');
  await page.close();
}

async function responsive() {
  const { page } = await fixture(undefined,data());
  await tab(page,'检测阈值');
  await page.getByText('版本 40').waitFor();
  await page.locator('.duty-tabs .tag').waitFor();
  for (const width of [320,390,696,828,940,1099,1160,1280,1600]) {
    await page.setViewportSize({width,height:850});
    await fits(page,'safety-' + width);
  }
  await page.setViewportSize({width:390,height:844});
  await page.evaluate(() => { document.documentElement.dataset.theme='dark'; });
  await page.getByLabel('技能请求告警次数').scrollIntoViewIfNeeded();
  await fits(page,'safety-mobile-dark');
  await page.close();
}
try {
  for (const check of [saveAndRestore,permissionsAndConflict,responsive]) { await check(); console.log('PASS',check.name); }
  assert.deepEqual(failures,[]);
} finally { await browser.close(); }
