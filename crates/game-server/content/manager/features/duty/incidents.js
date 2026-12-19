import { h, readScope, svgIcon } from '../../api.js';
import { publishCount } from '../../app/incident-count.js';
import { btn, can, identity, pager, select, time } from './common.js';
import { activity, categories, incidentDetail, priority, priorities, severity, statuses } from './incident-detail.js';

export async function renderIncidents(body, ctx) {
  const { signal } = ctx;
  const scope = readScope(signal);
  const stamp = h('span', 'muted-note');
  const dropped = h('p', { class:'alert-banner warn', hidden:true });
  const warning = h('p', { class:'alert-banner danger', role:'alert', hidden:true });
  const amount = h('strong', { class:'incident-amount', 'aria-live':'polite' }, '—');
  const head = h('div', 'duty-heading', h('div', 'incident-heading',
    svgIcon(['M8 2a4 4 0 0 0-4 4v2l-1.5 3h11L12 8V6a4 4 0 0 0-4-4M6.5 13a1.7 1.7 0 0 0 3 0'], 21),
    h('h2', null, '异常告警'), amount, h('span', 'muted-note', '待处理')),
    h('div', 'row-actions', stamp, btn('刷新', () => load())));
  const states = { ...statuses, all:'全部' };
  let state = 'open';
  const tabs = h('div', { class:'filter-pills', role:'group', 'aria-label':'处理状态' },
    ...Object.entries(states).map(([key, value]) => {
      const button = btn(value, () => {
        if (state === key) return;
        state = key;
        for (const b of tabs.children) b.setAttribute('aria-pressed', String(b === button));
        page.reset();
        load();
      }, 'filter-pill');
      button.setAttribute('aria-pressed', String(state === key));
      return button;
    }));
  const category = select('本页异常类型', { '':'所有类型', ...categories });
  const level = select('本页优先级', { '':'所有优先级', ...priorities });
  const page = pager(load);
  const list = h('div', 'duty-list');
  const tools = h('div', 'duty-tools', tabs, h('div', 'duty-selects', h('small', 'muted-note', '本页筛选'), category, level));
  const root = h('div', 'incident-inbox', head,
    h('p', 'muted-note', '按最近记录核查异常，优先关注已自动处理和反复触发的玩家。时间均为北京时间。'),
    tools, dropped, warning, list, page.bar);
  body.replaceChildren(root);
  const actions = ['accounts.kick','accounts.mute','accounts.ban'].some(can);
  let rows = [], timer, fingerprint, busy = false;
  function draw() {
    const focused = list.contains(document.activeElement) ? document.activeElement.closest('article')?.dataset.id : null;
    const filtered = rows.filter(row => (!category.value || category.value === row.category) &&
      (!level.value || level.value === priority(row)));
    list.replaceChildren(...filtered.map(row => {
      const review = row.state === 'open' && can('incidents.review');
      const action = review ? '核查判决' : row.state === 'open' && actions ? '核查处置' : '查看详情';
      return h('article', { class:'incident-row', dataset:{ priority:priority(row), id:row.id } },
        h('div', 'incident-kind', h('strong', null, categories[row.category] || '其他异常'), severity(row)),
        identity(row), h('div', 'incident-data', h('span', null, activity(row)),
          h('small', 'muted-note', '样本 ' + row.occurrences + ' 条 · 告警 #' + row.id)),
        h('div', 'incident-time', h('span', null, time(row.last_at)),
          h('small', row.state === 'open' ? 'pending' : 'muted-note', statuses[row.state] || '已处理')),
        btn(action, () => incidentDetail(ctx, row, () => load()), review ? 'accent-btn sm' : 'ghost-btn sm'));
    }));
    if (focused) {
      const match = [...list.children].find(element => element.dataset.id === focused);
      (match?.querySelector('button') || tabs.querySelector('[aria-pressed=true]')).focus({ preventScroll:true });
    }
    if (!filtered.length) list.append(h('p', 'duty-empty', rows.length || page.before != null ? '本页没有符合筛选条件的告警。'
      : state === 'open' ? '当前没有待处理的告警。' : '此状态下暂无告警记录。'));
  }
  category.onchange = level.onchange = draw;

  // Keep the filters, keyboard focus and any open decision form intact.
  function canPoll() {
    return !document.hidden && !document.querySelector('dialog[open]');
  }
  function schedule() {
    clearTimeout(timer);
    if (signal.aborted) return;
    timer = setTimeout(() => {
      if (!busy && canPoll()) load(true);
      else schedule();
    }, 10000);
  }
  async function load(background=false) {
    if (signal.aborted) return;
    clearTimeout(timer);
    const current = scope.next();
    busy = true;
    if (!background) {
      list.setAttribute('aria-busy', 'true');
      list.replaceChildren(h('p', 'duty-empty', '正在读取告警…'));
      rows = [];
      fingerprint = undefined;
      page.bar.inert = true;
      warning.hidden = true;
    }
    try {
      const result = await ctx.api('incidents.list', { state, limit:30, before:page.before }, { signal:current });
      if (current.aborted || (background && !canPoll())) return;
      publishCount(result.open_count);
      amount.textContent = String(result.open_count);
      dropped.hidden = !result.dropped;
      dropped.textContent = result.dropped ? '另有 ' + result.dropped + ' 条告警未入库。请核查服务端写入状态。' : '';
      warning.hidden = true;
      stamp.textContent = '每 10 秒刷新 · ' + time(Date.now() / 1000).slice(-8);
      const updated = JSON.stringify(result.incidents);
      if (updated !== fingerprint) {
        rows = result.incidents;
        draw();
        fingerprint = updated;
      }
      page.update(result.next_before);
    } catch (error) {
      if (current.aborted) return;
      warning.hidden = false;
      warning.textContent = error.message + (background && rows.length ? ' 当前保留上次读取的记录。' : ' 稍后自动重试。');
      if (!background) {
        list.replaceChildren();
        page.update(null);
      }
    } finally {
      if (!current.aborted) {
        busy = false;
        page.bar.inert = false;
        list.setAttribute('aria-busy', 'false');
        schedule();
      }
    }
  }
  signal.addEventListener('abort', () => clearTimeout(timer), { once:true });
  document.addEventListener('visibilitychange', () => { if (!busy && canPoll()) load(true); }, { signal });
  await load();
}
