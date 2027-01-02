// Standalone browser fixture. Run node tests/manager_overview.mjs with Playwright installed.
// Optional MANAGER_BROWSER selects a browser executable. All HTTP responses are served in memory.
import assert from 'node:assert/strict';
import {createRequire} from 'node:module';
import {readFile, mkdir} from 'node:fs/promises';
import {join} from 'node:path';

const {chromium} = createRequire(import.meta.url)('playwright');
const admin = new URL('../crates/game-server/content/manager/', import.meta.url);
const css = ['console.css','gacha.css','forms.css','manager.css','overview.css'];
const allowed = new Set([...css,'overview.js','overview-panels.js','api.js','app/routes.js','app/plugins.js']);
const index = '<!doctype html><html lang="zh-CN" data-perf="lite" data-palette="mint" data-theme="light">' +
  '<meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">' +
  css.map(file=>'<link rel="stylesheet" href="/admin/'+file+'">').join('') +
  '<style>@media(min-width:1151px){body{margin-left:220px}}</style>' +
  '<main class="workbench" id="workbench"><div class="wb-view" data-workbench="overview"></div></main></html>';
const browser = await chromium.launch({headless:true, executablePath:process.env.MANAGER_BROWSER});
const shots = process.env.MANAGER_OVERVIEW_SHOTS;
const errors = [];
const page = await browser.newPage({viewport:{width:1440,height:900},serviceWorkers:'block'});
page.setDefaultTimeout(6000);
page.on('pageerror',err=>errors.push(err.message));
await page.route('**/*',async route=>{
  const url = new URL(route.request().url());
  if (url.origin !== 'https://overview.invalid') return route.abort();
  if (url.pathname === '/') return route.fulfill({contentType:'text/html',body:index});
  const name = url.pathname.slice(7);
  if (!allowed.has(name)) return route.abort();
  const body = await readFile(new URL(name,admin));
  await route.fulfill({contentType:name.endsWith('.css')?'text/css':'application/javascript',body});
});
async function shot(name) {
  if (!shots) return;
  await mkdir(shots,{recursive:true});
  await page.screenshot({path:join(shots,name+'.png'),fullPage:true});
}
async function fits(width,theme) {
  await page.setViewportSize({width,height:900});
  await page.evaluate(theme=>{document.documentElement.dataset.theme=theme;window.scrollTo(0,0);},theme);
  const report = await page.evaluate(()=>{
    const list = Array.from(document.querySelectorAll('.wb-actions button,.quick-chip,.load-switch button,.diagnostic-details summary,.perf-tools select'))
      .filter(b=>b.getClientRects().length);
    const small = list.filter(b=>Math.min(b.getBoundingClientRect().height,b.getBoundingClientRect().width)<43.9)
      .map(b=>b.textContent);
    const overflow = Array.from(document.querySelectorAll('.kpi-cell,.panel,.load-row,.trend-view,.runtime-strip,.diagnostic-perf,.diagnostic-perf table'))
      .filter(n=>n.clientWidth && n.scrollWidth>n.clientWidth+1).map(n=>n.className);
    return {overflow,small,scroll:document.documentElement.scrollWidth - innerWidth};
  });
  assert.ok(report.scroll<=1,JSON.stringify({width,...report}));
  assert.deepEqual(report.overflow,[],String(width));
  if (width<=820) assert.deepEqual(report.small,[],String(width));
}
try {
  await page.goto('https://overview.invalid/');
  await page.evaluate(async ()=>{
    const {renderOverview} = await import('/admin/overview.js');
    const {state} = await import('/admin/api.js');
    const host = document.querySelector('.wb-view');
    const player = {username:'fixture',nickname:'测试角色',uid:12345,is_online:true,level:12,world_level:4};
    // Advance a deterministic interval for each reading. The timeline does not
    // assume a fixed polling rate and two test clicks can occur in the same ms.
    let sampledAt = Date.UTC(2026,11,16,0,0,0);
    Date.now = ()=>sampledAt;
    const timing = (samples,p95_le_us,p99_le_us,one_in=1)=>({samples,p95_le_us,p99_le_us,one_in});
    window.telemetry = {
      status:{lifecycle:'running',accounts:13087,characters:6290},
      capacity:{used:182,limit:200},
      counts:{online:165,pending_reports:3,resolved_reports:305,photos:812,mail_batches:19,active_codes:23,active_notices:4,gm_grants:5,gacha_draws:21920},
      network:{admission_rejections:7,tls_admission_rejections:2,tls_connections:124,shared_queued_output_bytes:4096,
        performance:{timings:{
          dispatch:timing(99,512,4096,64), pong_queue:timing(0,null,null), socket_write:timing(120,8192,null,64),
          movement_read_wait:timing(100,8,16,64), movement_read_held:timing(125,32,64,64),
          snapshot_encode:timing(150,128,1024), deck_active_late:timing(140,256,2048),
          checkpoint_sql:timing(100,1024,8192), layout_prepare:timing(5,128,512),
        },delivery:{movement_probe:{enabled:true,ready_publications:12,overlapping_publications:7,candidate_frames:48,adjacent_frames:19},
          frames:{movement_1206:{attempted:1234567899,queued:1234567890,skipped:8,rejected:1,
          flushed:1234567879,write_failed:2,unconfirmed:9},snapshot_1016:{queued:10,flushed:10,write_failed:0,unconfirmed:0}}}},
        slow_stages:{dispatch:{over_100ms:2,peak_ms:170}}},
      garden_cache:{used_bytes:4096,capacity_bytes:33554432,prepared:5,served:9,reused:4,over_budget:2},
      database:{total_bytes:4412544531,version:'16',lock_waiters:1,committed_transactions:1256,rolled_back_transactions:2},
      runtime:{pid:111,registration:'open',uptime_seconds:3600,requests:271492,unimplemented_requests:7,worker_threads:8,
        admin_worker_threads:2,logical_cpus:8,password_workers:1,game_port:11033,http_port:18881,frequent_missing_requests:[{name:'RequestA',count:5}]},
      persistence:{game_pool_limit:64,game_pool_size:58,game_pool_idle:19,chat_queued_commands_and_publications:29,chat_queue_slots:512},
      world:{enabled_pools:[{name:'常驻招募'},{name:'特别招募',actor:'测试角色'}],configured_pools:4,recent_notices:[{title:'测试活动'}],release:{version:'1.1.12'}},
      recent_players:[player,{...player,username:'fixture2',nickname:'值班角色',is_gm:true,uid:12346}]
    };
    window.render = async (mode='full')=>{
      window.lifetime?.abort();
      const life = window.lifetime = new AbortController();
      state.operations = mode==='viewer' ? {} : {'capacity.set':{},'codes.issue':{},'accounts.list':{}};
      if (mode==='full' || mode==='no-manifest') state.operations['sakura.lines']={};
      const ctx = {
        signal:life.signal,onDispose:fn=>life.signal.addEventListener('abort',fn,{once:true}),
        canVisit:id=>mode!=='viewer' && !(mode==='no-manifest' && id==='sakura'),
        go:(route,opts)=>{window.visited=[route,opts];},
        syncTopTelemetry:t=>{window.latest=t;},
        api: async (name,body)=>{
          if (name==='capacity.set') return {used:window.telemetry.capacity.used,limit:body.limit};
          assertTelemetry(name);
          if (window.fail) throw Error('fixture unavailable');
          sampledAt += window.interval || 15000;
          return structuredClone(window.telemetry);
        },
      };
      function assertTelemetry(name) {
        if (name!=='realm.telemetry') throw Error('Unexpected operation: '+name);
      }
      await renderOverview(host,ctx);
    };
    await window.render();
  });
  const button = label=>page.getByRole('button',{name:label,exact:true});
  const patch = async data=>page.evaluate(data=>{Object.assign(window.telemetry,data);document.querySelector('.wb-actions .solid-btn').click();},data);
  assert.equal(await page.locator('.load-row progress').nth(1).getAttribute('aria-valuetext'),'39 / 64');
  await page.locator('.overview-attention button').first().focus();
  await patch({counts:{online:187,pending_reports:12345,mail_batches:37,active_notices:4,resolved_reports:91,photos:48,active_codes:14,gm_grants:3}});
  assert.equal(await page.evaluate(()=>document.activeElement.textContent),'处理举报');
  await button('游戏线路 →').click();
  assert.equal(await page.evaluate(()=>window.visited[0]),'sakura');
  await page.evaluate(async()=>{
    const {state}=await import('/admin/api.js');
    delete state.operations['sakura.lines'];
    window.visited=null;
  });
  await button('游戏线路 →').click();
  assert.equal(await page.evaluate(()=>window.visited),null);
  await page.evaluate(async()=>{
    const {state}=await import('/admin/api.js');
    state.operations['sakura.lines']={};
  });
  await fits(1440,'light');
  await shot('overview-desktop');
  await fits(390,'dark');
  await shot('overview-mobile');
  await button('查看负载').click();
  assert.match(await page.locator('.diagnostic-advice').innerText(),/连接余量 18.*长事务/);
  assert.equal(await page.evaluate(()=>document.activeElement.textContent),'资源负载');
  const diagnostics = page.locator('.diagnostic-perf');
  const group = diagnostics.getByRole('combobox',{name:'选择性能诊断组'});
  const values = name=>diagnostics.locator('tbody tr').filter({hasText:name}).locator('td').allTextContents();
  assert.deepEqual(await values('消息处理'),['512 µs','4.096 ms','99*']);
  assert.deepEqual(await values('心跳排队'),['—','—','0']);
  assert.deepEqual(await values('批次写入'),['8.192 ms','超范围','120']);
  assert.match(await diagnostics.innerText(),/少于 100/);
  await page.locator('.diagnostic-details summary').click();
  await button('本页趋势').click();
  for (const used of [60,45,79,0,35,88]) await patch({capacity:{used,limit:200}});
  const chart = page.locator('.trend-chart');
  assert.equal(await chart.locator('circle').count(),8);
  assert.match(await chart.getAttribute('aria-label'),/最近 88 · 峰值 182/);
  await chart.press('Home');
  assert.equal(await chart.getAttribute('aria-valuenow'),'1');
  assert.match(await chart.getAttribute('aria-valuetext'),/08:00:15 · 182/);
  await chart.press('ArrowRight');
  assert.equal(await chart.getAttribute('aria-valuenow'),'2');
  await chart.press('End');
  assert.equal(await chart.getAttribute('aria-valuenow'),'8');
  await chart.evaluate(node=>node.blur());
  await fits(1280,'dark');
  await shot('overview-history');
  await page.locator('.trend-tools select').selectOption('2');
  assert.match(await chart.getAttribute('aria-label'),/数据库占用/);
  await page.locator('.trend-tools select').selectOption('0');
  await button('调整连接上限').click();
  const input = page.locator('.cap-editor input[type=number]');
  await input.fill('16384');
  await patch({capacity:{used:45,limit:600}});
  assert.equal(await input.inputValue(),'16384');
  const before = await chart.locator('circle').count();
  await button('应用上限').click();
  assert.equal(await chart.locator('circle').count(),before);
  assert.match(await page.locator('.cap-bar-wrap').innerText(),/16,384/);
  await page.locator('.runtime-details summary').click();
  await page.locator('.diagnostic-details summary').click();
  await group.selectOption('locks');
  assert.deepEqual(await values('移动读取等锁'),['8 µs','16 µs','100']);
  assert.deepEqual(await values('移动读取持锁'),['32 µs','64 µs','125']);
  assert.match(await diagnostics.innerText(),/抽样 1\/64/);
  assert.doesNotMatch(await diagnostics.innerText(),/少于 100/);
  const network = await page.evaluate(()=>window.telemetry.network);
  const changed = structuredClone(network);
  changed.performance.timings.movement_read_wait.samples = 132;
  await group.focus();
  await patch({network:changed});
  assert.equal(await group.evaluate(el=>el===document.activeElement),true);
  assert.equal(await group.inputValue(),'locks');
  assert.equal((await values('移动读取等锁'))[2],'132');
  for (const [key,name] of [['scene','快照编码'],['deck','调度延迟'],['save','分批写库'],['garden','布局预处理']]) {
    await group.selectOption(key);
    assert.equal((await values(name)).length,3);
  }
  assert.match(await diagnostics.innerText(),/4\.0 KiB.*32\.00 MiB.*预编码 5.*使用 9.*其中复用 4.*超预算 2/);
  await group.selectOption('delivery');
  assert.deepEqual(await values('本机写出'),['1,234,567,879','—','10','—']);
  assert.deepEqual(await values('写入失败'),['2','—','0','—']);
  assert.deepEqual(await values('未确认'),['9','—','0','—']);
  assert.match(await diagnostics.innerText(),/在途帧.*断开/);
  assert.match(await diagnostics.innerText(),/仍逐条发送.*普通移动 12 次.*同时就绪 7 次.*候选 48 帧.*相邻 19 帧/);
  const disabled = structuredClone(network);
  disabled.performance.delivery.movement_probe.enabled = false;
  await patch({network:disabled});
  assert.doesNotMatch(await diagnostics.innerText(),/移动观测已开启/);
  await fits(320,'dark');
  await patch({network:{slow_stages:network.slow_stages},garden_cache:null});
  assert.match(await diagnostics.innerText(),/未返回该组指标/);
  assert.equal(await diagnostics.locator('table').isVisible(),false);
  assert.match(await page.locator('.diagnostic-stages').innerText(),/2 次 · 170 ms/);
  assert.match(await page.locator('.diagnostic-missing').innerText(),/RequestA/);
  await patch({network,garden_cache:{capacity_bytes:0}});
  assert.equal(await group.inputValue(),'delivery');
  await group.selectOption('garden');
  assert.match(await diagnostics.innerText(),/布局缓存已关闭/);
  await group.selectOption('requests');
  await patch({recent_players:[{username:'LONG'.repeat(20),nickname:'长名字'.repeat(25),uid:800001}],
    world:{enabled_pools:[{name:'超长排期'.repeat(30)}]},runtime:{pid:111,requests:1234567890,uptime_seconds:4200}});
  for (const theme of ['light','dark']) for (const width of [320,360,390,430,768,820,1024,1280,1440,1920]) await fits(width,theme);
  await page.evaluate(()=>{window.fail=true;});
  await patch({});
  assert.equal(await page.locator('.overview-sample').getAttribute('data-state'),'stale');
  assert.equal(await page.evaluate(()=>window.latest),null);
  await page.evaluate(()=>{window.fail=false;});
  await patch({capacity:{used:7,limit:100}});
  assert.equal((await chart.locator('.trend-path').getAttribute('d')).match(/M/g).length,2);
  await page.evaluate(()=>{window.interval=61000;});
  await patch({capacity:{used:9,limit:100}});
  assert.equal((await chart.locator('.trend-path').getAttribute('d')).match(/M/g).length,3);
  await page.evaluate(()=>{window.interval=15000;});
  for (let i=0;i<32;i++) await patch({capacity:{used:i,limit:100}});
  assert.equal(await chart.locator('circle').count(),30);
  await patch({runtime:{pid:222,uptime_seconds:2}});
  assert.equal(await chart.isVisible(),false);
  assert.match(await page.locator('.trend-view').innerText(),/已记录一次/);
  await page.evaluate(async()=>{window.telemetry={};await window.render('viewer');});
  assert.equal(await diagnostics.evaluate(n=>n.hidden),true);
  assert.equal(await page.locator('.cap-editor,.quick-chip,.kpi-cell.interactive,.players-panel').count(),0);
  assert.equal(await page.getByText('处理举报').count(),0);
  assert.equal(await page.getByText('游戏线路 →').count(),0);
  assert.equal(await page.locator('.load-row progress:visible').count(),0);
  assert.equal(await page.locator('.world-panel .overview-empty').isVisible(),true);
  assert.doesNotMatch(await page.locator('#workbench').innerText(),/NaN|undefined|null/);
  await page.evaluate(()=>window.render('no-lines'));
  assert.equal(await page.getByText('游戏线路 →').count(),0);
  await page.evaluate(()=>window.render('no-manifest'));
  assert.equal(await page.getByText('游戏线路 →').count(),0);
  await page.evaluate(async()=>{window.fail=true;await window.render();});
  assert.equal(await page.locator('.overview-sample').getAttribute('data-state'),'error');
  assert.equal(await page.locator('.kpi-strip,.load-row').count(),0);
  assert.deepEqual(errors,[]);
  console.log('PASS overview modes, measured samples, role gates, focus and capacity writes, 20 theme/width combinations');
} finally {
  await browser.close();
}
