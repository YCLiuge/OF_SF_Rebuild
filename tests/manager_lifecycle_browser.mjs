// node tests/manager_lifecycle_browser.mjs with Playwright and Edge installed.
// Every request, including all assets, is fulfilled in memory or aborted.
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { readFile } from 'node:fs/promises';
import { extname, join } from 'node:path';
const { chromium } = createRequire(import.meta.url)('playwright');
const root = new URL('../crates/game-server/content/manager/', import.meta.url);
const registry = JSON.parse(await readFile(new URL('../manager-schemas.json',root)));
const origin = 'https://manager.invalid';
const browser = await chromium.launch({ headless:true, executablePath:process.env.MANAGER_BROWSER,
  channel:process.env.MANAGER_BROWSER ? undefined : 'msedge',
  args:['--disable-background-networking','--disable-component-update'] });
const faults = [];
const all = ['realm.start','realm.standby','realm.stop','realm.status','capacity.get','capacity.set','rules.get','rules.catalog'];
const phase = (p, name) => p.locator('#realm-control[data-phase="' + name + '"]').waitFor();
const card = (p, action) => p.locator('#realm-' + action);
const capture = async (p, name) => {
  assert(await p.evaluate(() => document.documentElement.scrollWidth <= innerWidth), name + ' overflow');
  if (process.env.MANAGER_CAPTURE_DIR) await p.screenshot({path:join(process.env.MANAGER_CAPTURE_DIR, name+'.png')});
};
async function fixture(lifecycle='running', names=all, auth=true, clock=false) {
  const p = await browser.newPage({viewport:{width:1320,height:820},serviceWorkers:'block'});
  p.setDefaultTimeout(7000);
  if (clock) await p.clock.install();
  p.on('pageerror', e => faults.push(String(e)));
  const rootUser = names === all;
  const t = { p, lifecycle, names, auth, writes:[], reads:[], sessions:0, schemas:0, manifests:0,
    cancel:false, conflicts:0, lost:0, offline:0, revision:1, prompts:[], deny:false };
  const who = () => ({username:'离线测试', role:rootUser?'root':'operator', lifecycle:t.lifecycle,
    operations:t.names,revision:t.revision});
  p.on('dialog', d => { t.prompts.push(d.message()); return t.cancel ? d.dismiss() : d.accept(); });
  await p.route('**/*', async route => {
    const req = route.request(), u = new URL(req.url()), path = u.pathname;
    const unexpected = () => { faults.push(req.method()+' '+u.origin+path); return route.abort(); };
    const ok = result => route.fulfill({json:{ok:true,result}});
    const err = (status,code) => route.fulfill({status,json:{ok:false,error:{code}}});
    if (u.origin !== origin || !path.startsWith('/admin/')) return unexpected();
    if (!path.startsWith('/admin/v1/')) {
      const file = path.slice(7) || 'index.html';
      const mime = { '.html':'text/html;charset=utf-8','.js':'text/javascript','.css':'text/css',
        '.svg':'image/svg+xml','.webp':'image/webp' }[extname(file)];
      if (!mime || !/^[\w.\/-]+$/.test(file) || file.includes('..')) return unexpected();
      return route.fulfill({body:await readFile(new URL(file, root)),contentType:mime});
    }
    if (path.endsWith('/auth/login') && req.method()==='POST') { t.auth = true; return ok(who()); }
    if (path.endsWith('/auth/session')) {
      t.sessions++;
      if (t.offline>0) { t.offline--; return route.abort('connectionreset'); }
    }
    if (!t.auth) return err(401,'unauthorized');
    if (path.endsWith('/auth/logout')) { t.auth = false; return ok({logged_out:true}); }
    if (path.endsWith('/auth/session')) return ok(who());
    if (path.endsWith('/schema')) {
      t.schemas++;
      return ok({ lifecycle:t.lifecycle, operations:Object.fromEntries(t.names.map(name => {
        const spec=registry[name];
        return [name,{...spec,readOnly:'read' in spec.handler}];
      })) });
    }
    if (path.endsWith('/workbenches')) {
      t.manifests++;
      return ok({version:1,workbenches:[{id:'granted',title:'管理操作目录',group:'管理'},
        ...(rootUser ? [{id:'settings',title:'区服参数与维护',group:'管理'},
          {id:'operators',title:'管理员权限',group:'管理'}] : [])]});
    }
    if (path.endsWith('/operators') && rootUser && req.method()==='GET') {
      return ok({accounts:[{username:'原授权',role:'operator',operations:['realm.stop'],revision:1}],
        can_create:true,grantable_operations:['realm.stop','realm.start','realm.standby']});
    }
    const op = path.split('/').at(-1);
    if (!t.names.includes(op) || op === 'realm.stop') return unexpected();
    if (req.method()==='POST') {
      const payload = req.postDataJSON();
      t.writes.push([op,payload]);
      if (JSON.stringify(payload)!=='{}' || !['realm.start','realm.standby'].includes(op)) return unexpected();
      if (t.deny) { t.names=[]; t.revision++; return err(403,'forbidden'); }
      if (t.conflicts>0) { t.conflicts--; return err(409,'state_busy'); }
      t.lifecycle = op==='realm.start'?'starting':'stopping';
      if (t.lost>0) { t.lost--; return route.abort('connectionreset'); }
      return ok({requested:true,lifecycle:t.lifecycle});
    }
    t.reads.push(op);
    if (t.lifecycle!=='running') return err(409,'realm_not_running');
    switch (op) {
      case 'realm.status': return ok({lifecycle:t.lifecycle});
      case 'capacity.get': return ok({limit:128,used:0});
      case 'rules.get': return ok({uid_start:1000001,public_min:1,public_max:10,world_min:1,world_max:10});
      case 'rules.catalog': return ok({templates:[]});
      default: return unexpected();
    }
  });
  await p.goto(origin+'/admin/#'+(rootUser?'settings':'granted'));
  return t;
}

async function roundTrip() {
  const t=await fixture(), p=t.p;
  const stop=p.locator('[data-standby]');
  await stop.waitFor();
  await p.locator('[data-nav=granted]').click();
  const select=p.getByLabel('选择管理操作');
  await select.waitFor();
  assert.equal(await select.locator('option[value="realm.stop"]').count(),0);
  await p.locator('#cmd-trigger').click();
  await p.locator('#cmd-input').fill('realm.stop');
  assert.equal(await p.locator('.cmd-option').count(),0);
  await p.keyboard.press('Escape');
  await p.locator('[data-nav=operators]').click();
  await p.locator('.operator-editor [data-permission="realm.stop"] input').waitFor({state:'attached'});
  assert.equal(await p.locator('.initial-grants [data-permission="realm.stop"]').count(),0);
  assert.equal(await p.locator('.initial-grants [data-permission="realm.start"]').count(),1);
  await p.locator('[data-nav=settings]').click();
  await stop.waitFor();
  t.cancel=true;
  await stop.click();
  assert.equal(t.writes.length,0);
  await p.locator('input[aria-label]').first().fill('5');
  await p.locator('#dirty-banner').waitFor();
  await stop.click();
  assert.match(t.prompts.at(-1),/未保存/);
  assert.equal(t.writes.length,0);
  t.cancel=false;
  await stop.click();
  await phase(p,'stopping');
  const previous=t.reads.length;
  assert(await card(p,'start').isHidden());
  assert(await p.locator('#workspace').isHidden());
  await p.keyboard.press('Control+k');
  assert(await p.locator('#cmd-modal').isHidden());
  t.lifecycle='standby';
  await card(p,'refresh').click();
  await phase(p,'standby');
  await capture(p,'standby');
  await p.reload();
  await phase(p,'standby');
  assert.equal(t.reads.length,previous);
  t.offline=1;
  await card(p,'start').evaluate(b => {b.click(); b.click();});
  await phase(p,'starting');
  await card(p,'message').waitFor();
  assert.match(await card(p,'message').textContent(),/重连/);
  assert.equal(t.reads.length,previous);
  t.lifecycle='running';
  await stop.waitFor();
  assert.equal(new URL(p.url()).hash,'#settings');
  assert.deepEqual(t.writes,[['realm.standby',{}],['realm.start',{}]]);
  assert.equal(t.manifests,2);
  await p.close();
  console.log('PASS root, dirty form, script exclusion, permissions, standby, reload, reconnect, restore');
}

async function delegated() {
  const t=await fixture('standby',['realm.start'],false), p=t.p;
  await p.locator('#admin-username').fill('离线测试');
  await p.locator('#admin-password').fill('synthetic-only');
  await p.locator('#login [type=submit]').click();
  await phase(p,'standby');
  assert.equal(t.manifests,0);
  t.conflicts=1;
  await card(p,'start').click();
  await phase(p,'standby');
  assert.match(await p.locator('#status').textContent(),/另一项操作/);
  await card(p,'start').click();
  await phase(p,'starting');
  t.lifecycle='start_failed';
  await card(p,'refresh').click();
  await phase(p,'start_failed');
  await p.setViewportSize({width:360,height:705});
  await p.locator('#display-settings summary').click();
  await p.locator('#theme-toggle').click();
  await p.locator('#display-settings summary').click();
  await capture(p,'start-failed-mobile');
  assert.equal(await card(p,'start').textContent(),'重试开服');
  t.lost=1;
  await card(p,'start').click();
  await phase(p,'starting');
  t.lifecycle='running';
  await card(p,'refresh').click();
  await p.locator('[data-workbench=granted]').waitFor();
  assert.equal(t.reads.length,0);
  assert.deepEqual(t.writes,[['realm.start',{}],['realm.start',{}],['realm.start',{}]]);
  assert.equal(await p.locator('[data-standby]').count(),0);
  await p.locator('#logout').click();
  await p.locator('#connect').waitFor();
  assert.equal(await p.locator('#admin-password').inputValue(),'');
  await p.close();
  console.log('PASS delegated start only, login, conflict, retry, lost POST, no replay, mobile, logout');
}

async function denied() {
  const t=await fixture('running',['realm.standby','realm.stop']), p=t.p;
  await p.locator('[data-standby]').click();
  await phase(p,'stopping');
  assert.match(t.prompts[0],/没有开服权限/);
  t.lifecycle='standby';
  await card(p,'refresh').click();
  await phase(p,'standby');
  assert(await card(p,'start').isDisabled());
  assert.match(await card(p,'info').textContent(),/没有开服权限/);
  t.auth=false;
  await card(p,'refresh').click();
  await p.locator('#connect').waitFor();
  assert.match(await p.locator('#login-status').textContent(),/登录已过期/);
  assert.deepEqual(t.writes,[['realm.standby',{}]]);
  await p.close();
  const r=await fixture('standby',['realm.start']);
  await phase(r.p,'standby');
  r.deny=true;
  await card(r.p,'start').click();
  await r.p.getByText(/当前账号没有开服权限/).waitFor();
  assert(await card(r.p,'start').isDisabled());
  await r.p.close();
  console.log('PASS standby-only, expired session, start grant revoked during action');
}

async function otherAdmin() {
  const t=await fixture(), p=t.p;
  await p.locator('[data-standby]').waitFor();
  t.lifecycle='standby';
  await p.locator('#global-refresh').click();
  await phase(p,'standby');
  const n=t.sessions,reads=t.reads.length;
  await p.evaluate(() => {
    for (let i=0;i<15;i++) document.dispatchEvent(new Event('manager-check-lifecycle'));
  });
  await p.waitForTimeout(650);
  assert.equal(t.sessions-n,1);
  assert.equal(t.reads.length,reads);
  t.lifecycle='running';
  await card(p,'refresh').click();
  await p.locator('[data-standby]').waitFor();
  assert.equal(t.writes.length,0);
  await p.close();
  console.log('PASS another administrator transitions, stale page, coalesced polling');
}

async function backgroundAndReconnect() {
  const t=await fixture('standby',['realm.start'],true,true), p=t.p;
  await phase(p,'standby');
  const before=t.sessions;
  await p.evaluate(() => {
    Object.defineProperty(document,'hidden',{configurable:true,value:true});
    document.dispatchEvent(new Event('visibilitychange'));
  });
  await p.clock.fastForward(90000);
  assert.equal(t.sessions,before);
  await p.evaluate(() => {
    delete document.hidden;
    document.dispatchEvent(new Event('visibilitychange'));
  });
  await p.clock.fastForward(150);
  await p.waitForTimeout(150);
  assert.equal(t.sessions,before+1);
  t.offline=1;
  await p.reload();
  await p.getByText(/管理连接暂时中断/).waitFor();
  await p.clock.fastForward(2100);
  await phase(p,'standby');
  assert.equal(t.schemas,2);
  assert.equal(t.manifests,0);
  assert.equal(t.writes.length,0);
  assert.equal(t.reads.length,0);
  await p.close();
  console.log('PASS background tab suspension, foreground check, retry initial GET only');
}

try {
  await roundTrip();
  await delegated();
  await denied();
  await otherAdmin();
  await backgroundAndReconnect();
  assert.deepEqual(faults,[]);
} finally {
  if (faults.length) console.error(faults);
  await browser.close();
}
