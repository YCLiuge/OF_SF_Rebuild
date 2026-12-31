import { h, fmtNum, notify, readScope } from '../../api.js';
import { deckModes as modes, deckAreas as areas, deckSummary } from '../../operation-labels.js';
import { btn, can, dialog } from '../duty/common.js';

const actions = ['close', 'open', 'drain'];
const phases = { lobby:'招募中', loading:'加载中', countdown:'倒计时', playing:'对战中', result:'结算中' };
const field = (name, control) => h('label','field',h('span',null,name),control);
const choice = (value, label) => h('option',{value},label);
const sameVersion = (a,b) => a && a.instance === b.instance && a.revision === b.revision;
const metric = (label,value) => h('div','kpi-cell',h('span','kpi-heading',label),h('strong','kpi-val',value));

function roomRows(rooms) {
  const labels = ['房间','频道','赛制','阶段','人数','局次','比分 / 就绪','阶段剩余'];
  const row = r => {
    const side = r.size / 2;
    const cells = ['#' + r.id, r.channel, side + 'v' + side,
      h('span', 'tag ' + (r.phase === 'playing' ? 'ok' : 'accent'), phases[r.phase]),
      r.seats + ' / ' + r.size, r.round, r.phase === 'lobby' ? r.ready + ' 人就绪' : r.scores?.join(' ∶ ') ?? '—',
      (r.left >= 60 ? Math.floor(r.left / 60) + '分 ' : '') + r.left % 60 + '秒'];
    return h('tr',null,cells.map((value,i) => h('td',{'data-label':labels[i]},value)));
  };
  return h('table',{class:'data-table deck-rooms','aria-label':'当前对局'},
    h('thead',null,h('tr',null,labels.map(text => h('th',{scope:'col'},text)))),
    h('tbody',null,rooms.map(row)));
}

export async function renderDeck(host,ctx) {
  if (!can('deck.view')) return;
  const writable = can('deck.manage');
  const reads = readScope(ctx.signal);
  let data, base, timer, review, busy = false, dirty = false, offline = false;
  const status = h('span','muted-note','正在读取对局…');
  const refreshButton = btn('刷新状态', () => refresh());
  const error = h('p',{class:'alert-banner danger',role:'alert',hidden:true});
  const summary = h('section',{class:'panel deck-summary','aria-label':'对局统计',hidden:true});
  const active = h('span','tag');
  const current = h('p','muted-note');
  const rooms = h('div','table-wrap');
  const diagnostics = h('p','muted-note');
  const list = h('section',{class:'panel',hidden:true},
    h('header','panel-head',h('h2',null,'当前房间'),active),rooms,h('footer','panel-foot',diagnostics));
  const mode = h('select',{name:'mode'},choice(1,modes[1]),choice(2,modes[2]),choice(0,'立即关闭'));
  const area = h('select',{name:'area'},choice(1,areas[1]),choice(2,areas[2]));
  const limit = h('input',{name:'limit',type:'number',min:1,max:32,step:1,required:true});
  const impact = h('p','muted-note');
  const affected = h('p',{role:'status'});
  const conflict = h('p',{class:'alert-banner warn',role:'alert',hidden:true},
    '服务已重启或设置已被修改。草稿已保留，请先还原为当前设置，再重新编辑。');
  const apply = h('button',{type:'submit',class:'solid-btn sm',disabled:true},'应用设置');
  const revert = btn('还原为当前设置',discard);
  const form = h('form',{class:'panel',hidden:true,onSubmit:e=>{e.preventDefault(); save();}},
    h('header','panel-head',h('h2',null,'临时设置'),writable ? current : h('span','tag','只读')),
    writable ? h('div','panel-body duty-stack',
      h('div','deck-options',field('招募方式',mode),field('并发房间上限（1–32）',limit),field('信标区域',area)),
      impact,conflict) : h('div','panel-body',current),
    writable && h('footer','panel-foot',h('span','muted-note','上限和区域仅影响新建房间。'),
      h('div','row-actions',revert,apply)));
  host.replaceChildren(
    h('div','wb-header',h('div',null,h('h1','wb-title','训练甲板'),
      h('p','wb-sub','PC 枪战 · 设置与计数仅在本次进程有效。重启后开放招募，上限 12 间，仅限广场出生点。')),
      h('div','wb-actions',status,refreshButton)),error,summary,form,list);

  function options() {
    return { mode:Number(mode.value), area:Number(area.value), limit:limit.valueAsNumber };
  }
  function sync() {
    if (!base || !writable) return;
    const next = options();
    const stale = !sameVersion(base,data);
    dirty = stale || Object.keys(next).some(k => next[k] !== base.options[k]);
    ctx.setDirty(dirty,{save,discard});
    conflict.hidden = !stale;
    revert.disabled = !dirty || busy;
    apply.disabled = !dirty || stale || busy || offline;
    apply.className = (next.mode === 0 ? 'danger-btn' : 'solid-btn') + ' sm';
    apply.textContent = busy ? '正在应用…' : next.mode === 1 ? '应用设置' : '核对并应用';
    impact.className = ['alert-banner danger','muted-note','alert-banner warn'][next.mode];
    impact.textContent = [
      '立即结束所有房间，包括正在进行的对局。所有参与者将返回广场。',
      '允许放置信标、加入房间和再来一局。',
      '撤回所有招募信标。正在加载、倒计时和对战的房间可完成本局，结算后不能再开一局。',
    ][next.mode];
  }
  function discard() {
    if (busy || !data) return;
    base = data;
    mode.value = base.options.mode;
    area.value = base.options.area;
    limit.value = base.options.limit;
    sync();
  }
  function show(snapshot) {
    data = snapshot;
    offline = false;
    error.hidden = true;
    status.textContent = new Date().toLocaleTimeString('zh-CN',{hour12:false,timeZone:'Asia/Shanghai'}) + ' 更新（北京） · 每 5 秒刷新';
    summary.hidden = form.hidden = list.hidden = false;
    const o = data.options;
    active.className = 'tag ' + ['danger','ok','warn'][o.mode];
    active.textContent = modes[o.mode];
    current.textContent = '当前生效　' + deckSummary(o);
    summary.replaceChildren(metric('房间 / 上限',data.rooms.length + ' / ' + o.limit),
      metric('对战中',data.rooms.filter(r => r.phase === 'playing').length + ' 局'),
      metric('参与人数',fmtNum(data.members)),metric('等待开局',fmtNum(data.waiting)),
      metric('模块连接',fmtNum(data.clients)),metric('累计完成',fmtNum(data.completed) + ' 局'));
    rooms.replaceChildren(data.rooms.length ? roomRows(data.rooms) :
      h('p','duty-empty',o.mode === 1 ? '暂无房间。玩家放置信标后，招募信息会出现在这里。' : '当前没有对局，招募已暂停。'));
    diagnostics.textContent = '本次进程累计　对战掉线 ' + fmtNum(data.lost) + ' 次 · 请求被拒 ' +
      fmtNum(data.declined) + ' 次' + (data.reason ? ' · 最近原因　' + data.reason : '');
    if (!dirty && !sameVersion(base,data)) discard();
    else sync();
    if (review?.open) {
      if (!sameVersion(base,data)) review.close();
      else showAffected();
    }
  }
  function schedule() {
    clearTimeout(timer);
    if (!ctx.signal.aborted && !document.hidden && !busy) timer = setTimeout(refresh,5000);
  }
  async function refresh() {
    if (busy || ctx.signal.aborted) return;
    clearTimeout(timer);
    const signal = reads.next();
    refreshButton.disabled = true;
    try {
      const snapshot = await ctx.api('deck.view',undefined,{signal:AbortSignal.any([signal,AbortSignal.timeout(10000)])});
      if (!signal.aborted) show(snapshot);
    } catch (e) {
      if (signal.aborted) return;
      offline = true;
      error.textContent = e.message + (data ? ' 当前显示上次读取的数据。' : '');
      error.hidden = false;
      review?.close();
      sync();
    } finally {
      if (!signal.aborted) { refreshButton.disabled = false; schedule(); }
    }
  }
  function showAffected() {
    const close = mode.value === '0';
    const count = close ? data.rooms.length : data.rooms.filter(r => r.phase === 'lobby').length;
    affected.textContent = (close ? '当前将解散 ' : '当前将取消招募的房间共 ') + count +
      ' 间，涉及 ' + (close ? data.members : data.waiting) + ' 人。以提交时的状态为准。';
  }
  function save() {
    // close() clears .open synchronously, but its close event can arrive after
    // the operator has already chosen another action.
    if (!writable || busy || review?.open || apply.disabled || !form.reportValidity()) return;
    const next = options();
    if (next.mode === 1) return submit(next);
    const close = next.mode === 0;
    const confirm = btn(close ? '立即结束全部对局' : '确认取消招募',() => {
      review.close();
      submit(next);
    },close ? 'danger-btn' : 'solid-btn');
    const check = h('input',{type:'checkbox',onChange:() => { confirm.disabled = !check.checked; }});
    confirm.disabled = close;
    showAffected();
    review = dialog(ctx.signal,close ? '立即关闭训练甲板？' : '仅完成现有对局？',
      h('div','panel-body duty-stack',h('p',impact.className,impact.textContent),affected,
        h('p','muted-note','房间上限 ' + next.limit + ' 间 · ' + areas[next.area]),
        close && h('label','check-line',check,'我确认结束全部对局，无法恢复本局进度。')),
      h('footer','panel-foot',btn('取消',()=>review.close()),confirm));
    review.addEventListener('close',e => { if (review === e.target) review = null; },{once:true});
  }
  async function submit(next) {
    if (busy || apply.disabled || ctx.signal.aborted) return;
    busy = true;
    clearTimeout(timer);
    reads.cancel();
    refreshButton.disabled = form.inert = true;
    sync();
    try {
      const result = await ctx.api('deck.manage',{instance:base.instance,revision:base.revision,
        options:next,confirm:actions[next.mode]},{timeoutMs:12000});
      if (ctx.signal.aborted) return;
      dirty = false;
      busy = false;
      show(result);
      notify('训练甲板设置已生效');
    } catch (e) {
      if (ctx.signal.aborted) return;
      notify(e.message,6000,'danger');
      busy = false;
      await refresh();
    } finally {
      busy = false;
      refreshButton.disabled = form.inert = false;
      sync();
      schedule();
    }
  }
  form.addEventListener('input',sync);
  document.addEventListener('visibilitychange',() => {
    if (document.hidden) clearTimeout(timer);
    else refresh();
  },{signal:ctx.signal});
  ctx.onDispose(() => clearTimeout(timer));
  await refresh();
}
