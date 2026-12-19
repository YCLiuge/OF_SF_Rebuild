// Synthetic, fully intercepted manager browser with no real service requests.
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { readFile } from 'node:fs/promises';
import { extname, join } from 'node:path';
const { chromium } = createRequire(import.meta.url)('playwright');
const root = new URL('../crates/game-server/content/manager/', import.meta.url);
const origin = 'http://127.0.0.1:12345';
const browser = await chromium.launch({ executablePath:process.env.MANAGER_BROWSER,
  channel:process.env.MANAGER_BROWSER ? undefined : 'msedge',
  headless:true, args:['--disable-background-networking'] });
const all = ['realm.online','accounts.find','accounts.list','accounts.detail','accounts.kick','maintenance.get','audit.list',
  'accounts.ban','accounts.mute','accounts.unban','accounts.unmute','accounts.mutes','accounts.bans',
  'incidents.list','incidents.review','safety.get','safety.set'];
const failures = [];
const registry = JSON.parse(await readFile(new URL('../manager-schemas.json', root)));
async function fixture(names = all, safety = null) {
  const page = await browser.newPage({ viewport:{ width:1370, height:865 }, serviceWorkers:'block' });
  page.setDefaultTimeout(12000);
  page.on('pageerror', error => { failures.push(error); console.error(error); });
  const player = { uid:12345, nickname:'林间小雨', username:'test-user', account_ref:'ref-synthetic',
    is_online:true, has_character:true, muted:false, banned:false };
  const now = Math.floor(Date.now()/1000);
  const records = ['chat_speed','movement','chat_repeat','actions','mod','requests'].map((category,i) => ({
    ...player, id:11-i, category, packet_id:1933+i, peak:14, window_ms:1000, occurrences:i+1,
    first_at:now-180, last_at:now-60*(i+1), kicked:i===1, state:'open', revision:77,
  }));
  const bans = [{ ...player, reason:'异常操作核查', actor:'测试值班员', created_at:now, expires_at:null, revision:20 }];
  const mutes = [{ ...bans[0], expires_at:now+86400, reason:'多次重复发言', revision:22 }];
  const writes = [], reads = [];
  const fixture = { page, writes, reads, records, conflict:false, outage:false, paged:false, dropped:0 };
  const schema = Object.fromEntries(names.map(name => [name, {
    readOnly:/\.(online|find|list|detail|mutes|bans|get)$/.test(name),
    inputSchema:registry[name]?.inputSchema || { properties:{ state:{type:'string'} } },
  }]));
  await page.route('**/*', async route => {
    const request = route.request(), url = new URL(request.url());
    if (url.origin !== origin) { failures.push(url.origin); return route.abort(); }
    const ok = result => route.fulfill({ json:{ ok:true, result } });
    const path = url.pathname;
    if (path === '/admin/v1/auth/session') return ok({ username:'测试管理员', role:'operator' });
    if (path === '/admin/v1/workbenches') return ok({version:1,workbenches:[
      {id:'duty',title:'在线值班',group:'值班'},
      ...(names.includes('accounts.list') ? [{id:'players',title:'玩家名录',group:'玩家'}] : []),
      {id:'granted',title:'管理操作目录',group:'权限'}]});
    if (path === '/admin/v1/schema') return ok({ operations:schema });
    if (!path.startsWith('/admin/v1/operations/')) {
      if (!path.startsWith('/admin/')) return route.abort();
      const file = path.slice(7) || 'index.html';
      const contentType = {'.js':'text/javascript', '.css':'text/css', '.html':'text/html; charset=utf-8',
        '.svg':'image/svg+xml','.webp':'image/webp'}[extname(file)];
      return route.fulfill({ body:await readFile(new URL(file, root)), contentType });
    }
    const op = path.split('/').at(-1);
    if (!names.includes(op)) { failures.push('unexpected operation ' + op); return route.abort(); }
    if (request.method() === 'POST') {
      const data = request.postDataJSON();
      writes.push({ op, data });
      if (fixture.conflict) return route.fulfill({ status:409, json:{ ok:false,error:{code:'revision_conflict'} } });
      if (op === 'safety.set') {
        safety.revision++;
        safety.chat = data.chat;
        for (const row of data.rules) Object.assign(safety.rules.find(r => r.category === row.category),row);
        return ok(safety);
      }
      if (op === 'incidents.review') Object.assign(records.find(r => r.id === data.id), data, { reviewer:'测试管理员', reviewed_at:now });
      if (op === 'accounts.unmute') mutes.length = 0;
      if (op === 'accounts.unban') bans.length = 0;
      if (op === 'accounts.mute') Object.assign(player, { muted:true, mute_revision:52 });
      if (op === 'accounts.ban') Object.assign(player, { banned:true, ban_revision:62 });
      return ok({ kicked:true, changed:true });
    }
    const q = Object.fromEntries(url.searchParams);
    reads.push({ op, q });
    switch (op) {
      case 'safety.get': return ok(safety);
      case 'realm.online': return ok({ players:[{ uid:player.uid, nickname:player.nickname, scene:9999, channel:3 }], total:1 });
      case 'accounts.list': case 'accounts.find': return ok({ accounts:[player], total:1 });
      case 'accounts.detail': return ok({ account:player });
      case 'accounts.bans': return ok({ bans, next_before:null });
      case 'accounts.mutes': return ok({ mutes:q.before ? [{...mutes[0],nickname:'翻页记录'}] : mutes,
        next_before:fixture.paged && !q.before ? 4321 : null });
      case 'incidents.list': {
        if (fixture.outage) return route.fulfill({ status:503, json:{ok:false,error:{code:'reader_failed'}} });
        const incidents = records.filter(r => q.state === 'all' || r.state === q.state);
        const start = fixture.paged && q.before ? 1 : 0;
        return ok({ incidents:incidents.slice(start,fixture.paged ? start+1 : Number(q.limit)),
          open_count:records.filter(r => r.state === 'open').length,
          next_before:fixture.paged && !q.before ? 921 : null, dropped:fixture.dropped });
      }
      default: failures.push('unexpected read ' + op); return route.abort();
    }
  });
  if (!safety) await page.clock.install();
  await page.goto(origin + '/admin/#duty');
  await page.waitForSelector('[data-workbench=duty][aria-busy=false]');
  return fixture;
}
const button = (parent, name) => parent.getByRole('button', { name, exact:true });
const tab = (page, name) => page.getByRole('tab', { name:new RegExp('^' + name) }).click();
async function fits(page, label) {
  const gaps = await page.evaluate(() => [document.documentElement, ...document.querySelectorAll('dialog[open],.duty-list,.duty-online,.safety-form,.safety-row')]
    .map(el => [el.className,el.scrollWidth - el.clientWidth]));
  assert(gaps.every(([,diff]) => diff < 2), label + ' overflow ' + JSON.stringify(gaps));
  if (process.env.OFSF_DUTY_CAPTURE) await page.screenshot({ path:join(process.env.OFSF_DUTY_CAPTURE,label+'.png') });
}
export { fixture, browser, failures, button, tab, fits };
