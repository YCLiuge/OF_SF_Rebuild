import { state, h, svgIcon, notify, fmtNum, LIFECYCLE_LABELS, capacityEditorRange, readScope } from './api.js';
import { ICONS } from './app/routes.js';
import { metricsView, playersView, runtimeView, worldView, operationsView } from './overview-panels.js';

const POLL_KEY = 'of_sf_overview_poll';
const POLL_STEPS = [0, 15, 30];
const clock = new Intl.DateTimeFormat('zh-CN', {
  hour:'2-digit', minute:'2-digit', second:'2-digit', hour12:false, timeZone:'Asia/Shanghai',
});

function capacityEditor(onSave) {
  const {min, max} = capacityEditorRange();
  const input = h('input', {type:'number', min, max, step:1, required:true, 'aria-label':'最大同时连接数'});
  const range = h('input', {type:'range', min, max, step:1, 'aria-label':'拖动调节最大同时连接数'});
  const save = h('button', {type:'submit',class:'solid-btn sm'}, '应用上限');
  const close = h('button', {type:'button',class:'ghost-btn sm', onClick:()=>toggle(false)}, '收起');
  const help = h('small','muted-note');
  const node = h('form', {class:'cap-editor',id:'cap-editor',hidden:true},
    h('div','cap-instruction', h('strong',null,'同时连接上限'),help),
    h('div','cap-inputs',range,input),
    h('div','qty-presets', ...[96,512,2048,4096,16384]
      .filter(n => n >= min && n <= max).map(n => h('button', {
        type:'button',class:'ghost-btn xs mono',onClick:()=>set(n),
      },String(n)))),
    h('div','row-actions',close,save));
  const trigger = h('button', {type:'button', class:'ghost-btn sm', 'aria-controls':node.id,
    'aria-expanded':'false', onClick:()=>toggle(node.hidden)}, '调整连接上限');
  let current;
  function set(value) {
    input.value = range.value = String(value);
  }
  function toggle(open) {
    node.hidden = !open;
    trigger.setAttribute('aria-expanded', String(open));
    if (open) {
      set(current ?? min);
      input.focus();
      input.select();
    } else {
      trigger.focus();
    }
  }
  input.oninput = () => { if (input.validity.valid) range.value = input.value; };
  range.oninput = () => { input.value = range.value; };
  node.onkeydown = event => {
    if (event.key !== 'Escape' || save.disabled) return;
    event.preventDefault();
    event.stopPropagation();
    toggle(false);
  };
  node.onsubmit = async event => {
    event.preventDefault();
    if (save.disabled || !node.reportValidity()) return;
    trigger.disabled = save.disabled = node.inert = true;
    const success = await onSave(input.valueAsNumber);
    trigger.disabled = save.disabled = node.inert = false;
    if (success && node.isConnected) toggle(false);
  };
  function update(t) {
    const limit = t.capacity?.limit;
    if (limit == null || current === limit) return;
    current = limit;
    help.textContent = `当前 ${limit} · 可设 ${min}–${max}，提交后立即生效`;
    if (node.hidden) set(limit);
  }
  return {node,trigger,update};
}

function shortcuts(link) {
  const actions = [
    ['duty','online','在线名单'],
    ['duty','audit','操作审计'],
    ['rewards','mail','撰写邮件'],
    ['rewards','codes','签发兑换码'],
    ['gacha',null,'招募卡池'],
    ['world','plaza','海上舞台'],
    ['notices',null,'公告与版本'],
    ['players','gm','GM 授权'],
  ];
  const buttons = actions.map(([route,tab,label]) => {
    if (tab === 'codes' && !state.operations['codes.issue']) return null;
    const icon = tab === 'audit' ? ['M3 2h10v12H3z','M5.5 5h5m-5 3h5m-5 3h3']
      : tab === 'codes' ? ['M2 4h12v3a1 1 0 0 0 0 2v3H2V9a1 1 0 0 0 0-2z','M10 4v1.5m0 2v1m0 2V12'] : ICONS[route];
    return link(route,'quick-chip',{tab},svgIcon(icon,16),label);
  }).filter(Boolean);
  return buttons.length ? h('section',{class:'quick-actions-bar','aria-label':'常用操作'},
    h('h2','quick-actions-label','常用操作'), ...buttons) : null;
}

function attentionView(link, inspect) {
  const label = h('strong', {role:'status', 'aria-atomic':'true'});
  let previous;
  const review = link('moderation','ghost-btn sm',{tab:'reports'},'处理举报');
  const pressure = h('button', {type:'button',class:'ghost-btn sm',onClick:inspect},'查看负载');
  const node = h('div',{class:'overview-attention',role:'region','aria-label':'待处理事项',hidden:true},
    h('div','overview-attention-body',svgIcon(['M8 2 1.5 14h13z','M8 6v3m0 2v.1'],18),label),
    h('div','row-actions',review,pressure));
  function update(next) {
    const pending = next.counts?.pending_reports;
    const cap = next.capacity || {};
    const lifecycle = next.status?.lifecycle;
    const messages = [];
    const queue = next.persistence;
    const highCap = cap.limit > 0 && cap.used >= cap.limit * .9;
    const highQueue = queue?.chat_queue_slots > 0 &&
      queue.chat_queued_commands_and_publications >= queue.chat_queue_slots * .9;
    const locks = next.database?.lock_waiters;
    if (lifecycle && lifecycle !== 'running') messages.push('区服' + (LIFECYCLE_LABELS[lifecycle] || lifecycle));
    if (highCap) messages.push(`连接容量已使用 ${Math.floor(cap.used / cap.limit * 100)}%`);
    if (highQueue) messages.push('聊天队列接近上限');
    if (locks > 0) messages.push('数据库锁等待 ' + fmtNum(locks));
    if (pending > 0) messages.push(`待审核举报 ${pending} 条`);
    const text = messages.join(' · ');
    if (text !== previous) {
      label.setAttribute('aria-label',text);
      label.replaceChildren(...messages.map(message=>h('span',null,message)));
      previous = text;
    }
    if (node.hidden !== !text) node.hidden = !text;
    const showReview = pending > 0;
    if (review && review.hidden !== !showReview) review.hidden = !showReview;
    pressure.hidden = !(highQueue || highCap || locks > 0);
    node.dataset.level = cap.limit > 0 && cap.used >= cap.limit ? 'full' : 'notice';
  }
  return {node,update};
}

export async function renderOverview(host, ctx) {
  const title = h('h1','wb-title','运行总览');
  const sample = h('p',{class:'wb-sub overview-sample',role:'status'},'正在读取区服状态…');
  const actions = h('div','wb-actions');
  const header = h('div','wb-header',h('div',null,title,sample),actions);
  host.replaceChildren(header);

  let latest;
  const telemetry = async signal => {
    const next = await ctx.api('realm.telemetry', undefined, {signal});
    if (!next || typeof next !== 'object' || Array.isArray(next)) throw Error('未返回有效的采样数据');
    return next;
  };
  try { latest = await telemetry(ctx.signal); }
  catch (error) {
    if (!host.isConnected) return;
    ctx.syncTopTelemetry(null);
    sample.dataset.state = 'error';
    sample.textContent = '读取失败：' + error.message;
    actions.append(h('button',{type:'button',class:'ghost-btn',onClick:()=>ctx.go('overview')},'重新读取'));
    host.append(h('p','panel panel-body overview-empty',
      '没有可用的运行数据。请检查区服连接和总览读取权限，再重新读取。'));
    return;
  }
  if (!host.isConnected) return;

  let pollSec = 0;
  try {
    const stored = Number(sessionStorage.getItem(POLL_KEY));
    if (POLL_STEPS.includes(stored)) pollSec = stored;
  } catch { /* Use manual refresh. */ }
  let pollTimer, staleTimer, lastSample;
  const reads = readScope(ctx.signal);
  let reading = false;
  let saving = false;
  const pollBtn = h('button', {type:'button',title:'切换自动刷新间隔（关闭、15 秒、30 秒）',onClick:cycleInterval});
  const refreshBtn = h('button', {type:'button',class:'solid-btn sm',onClick:refresh}, '立即刷新');

  function link(route, className, opts, ...children) {
    const allowed = () => (route !== 'sakura' || state.operations['sakura.lines']) && ctx.canVisit(route,opts?.tab);
    if (!allowed()) return null;
    return h('button',{type:'button',class:className,onClick:()=>{ if (allowed()) ctx.go(route,opts); }}, ...children);
  }

  const editor = state.operations['capacity.set'] && capacityEditor(saveLimit);
  const operations = operationsView(link, clock);
  const attention = attentionView(link, operations.inspect);
  const runtime = runtimeView();
  const metrics = metricsView(link);
  const world = worldView(link);
  const players = state.operations['accounts.list'] && playersView(link);
  const quick = shortcuts(link);
  const panels = [editor,attention,runtime,metrics,players,world].filter(Boolean);
  actions.append(pollBtn);
  if (editor) actions.append(editor.trigger);
  actions.append(refreshBtn);
  if (editor) host.append(editor.node);
  host.append(attention.node, runtime.node, metrics.node);
  if (quick) host.append(quick);
  host.append(operations.node);
  host.append(h('div','overview-columns',players?.node,world.node));

  function displayInterval() {
    pollBtn.className = pollSec ? 'accent-btn sm' : 'ghost-btn sm';
    pollBtn.textContent = pollSec ? `自动刷新 ${pollSec}s` : '自动刷新：关';
  }
  function cycleInterval() {
    pollSec = POLL_STEPS[(POLL_STEPS.indexOf(pollSec) + 1) % POLL_STEPS.length];
    try { sessionStorage.setItem(POLL_KEY,String(pollSec)); } catch {}
    displayInterval();
    armStaleness();
    schedule();
  }
  function schedule() {
    clearTimeout(pollTimer);
    if (pollSec && host.isConnected && !document.hidden && !reading && !saving) {
      pollTimer = setTimeout(refresh,pollSec * 1000);
    }
  }
  function stale(reason) {
    clearTimeout(staleTimer);
    sample.dataset.state = 'stale';
    runtime.markStale();
    operations.markStale();
    sample.textContent = reason + ' · 上次成功采样 ' + clock.format(lastSample) + '（北京）';
    ctx.syncTopTelemetry(null);
  }
  function armStaleness() {
    clearTimeout(staleTimer);
    if (!pollSec || document.hidden || sample.dataset.state !== 'current') return;
    staleTimer = setTimeout(()=>stale('数据已过期'), Math.max(0,lastSample + pollSec * 2000 - Date.now()));
  }
  function record(next) {
    latest = next;
    for (const panel of panels) panel.update(next);
    lastSample = Date.now();
    operations.record(next, lastSample);
    sample.dataset.state = 'current';
    sample.textContent = '最近采样 ' + clock.format(lastSample) + '（北京）';
    ctx.syncTopTelemetry(next);
    armStaleness();
  }
  async function refresh() {
    if (reading || saving || !host.isConnected || document.hidden) return;
    reading = true;
    const signal = reads.next();
    refreshBtn.setAttribute('aria-busy','true');
    clearTimeout(pollTimer);
    try {
      const next = await telemetry(signal);
      if (!signal.aborted) record(next);
    } catch (error) {
      if (!signal.aborted) stale('更新失败 · ' + error.message);
    } finally {
      reading = false;
      refreshBtn.removeAttribute('aria-busy');
      schedule();
    }
  }
  async function saveLimit(limit) {
    saving = true;
    reads.cancel();
    clearTimeout(pollTimer);
    try {
      const capacity = await ctx.api('capacity.set',{limit});
      if (!host.isConnected) return false;
      // The write returns both capacity fields. Preserve the full sample's age.
      latest = {...latest, capacity};
      for (const panel of [editor,attention,runtime,metrics]) panel.update(latest);
      operations.updateCapacity(latest);
      if (sample.dataset.state === 'current') ctx.syncTopTelemetry(latest);
      else runtime.markStale();
      notify('连接上限已更新为 ' + limit);
      return true;
    } catch (error) {
      if (host.isConnected) notify(error.message);
      return false;
    } finally {
      saving = false;
      schedule();
    }
  }
  ctx.onDispose(() => { clearTimeout(pollTimer); clearTimeout(staleTimer); });
  document.addEventListener('visibilitychange', () => {
    clearTimeout(pollTimer);
    armStaleness();
    if (!document.hidden && pollSec) refresh();
  },{signal:ctx.signal});
  displayInterval();
  record(latest);
  schedule();
}
