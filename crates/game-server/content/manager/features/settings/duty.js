import { h, readScope } from '../../api.js';
import { operationTitle, outcomeTitle, auditDetail } from '../../operation-labels.js';
import { openIncidents } from '../../app/incident-count.js';
import { can, btn as button, time } from '../duty/common.js';
import { playerActions } from '../duty/restrictions.js';
import { renderIncidents } from '../duty/incidents.js';
import { renderRestrictions } from '../duty/lists.js';

const sections = [
  ['online', '在线玩家'], ['incidents','异常告警'], ['safety','检测阈值'], ['mutes','禁言管理'],
  ['bans', '封禁管理'], ['maintenance', '维护开关'], ['audit', '操作审计'],
];
function table(columns, rows, empty) {
  if (!rows.length) return h('p', 'muted-note', empty);
  return h('div', 'table-wrap', h('table', 'data-table', h('thead', null,
    h('tr', null, ...columns.map(c => h('th', { scope: 'col' }, c)))),
    h('tbody', null, ...rows.map(r => h('tr', null, ...r.map(c => h('td', null, c ?? '—')))))));
}
export async function renderDuty(host, ctx, opts = {}) {
  const tabs = sections.filter(([tab]) => ctx.canVisit('duty', tab));
  if (!tabs.length) {
    if (can('incidents.review') && ctx.canVisit('granted')) {
      host.replaceChildren(h('h1', 'wb-title', '在线值班'), h('div', 'panel panel-body duty-stack',
        h('p', 'muted-note', '你可以凭告警编号和记录版本提交判决。查看告警列表需要单独授权。'),
        button('提交告警判决', () => ctx.go('granted', { operation:'incidents.review' }))));
    } else {
      host.replaceChildren(h('p', 'panel panel-body', '当前账号缺少查看值班页面的权限，请联系核心管理员。'));
    }
    return;
  }
  const tabsEl = h('div', { class: 'seg-tabs duty-tabs', role: 'tablist' });
  const pending = h('span', 'tag warn');
  const drawCount = () => {
    pending.hidden = !openIncidents;
    pending.textContent = openIncidents || '';
    pending.title = openIncidents + ' 条待处理';
  };
  document.addEventListener('incidents-count', drawCount, { signal:ctx.signal });
  drawCount();
  const body = h('section', 'panel panel-body');
  host.replaceChildren(h('div', 'wb-header', h('h1', 'wb-title', '在线值班'), tabsEl), body);
  const reads = readScope(ctx.signal);
  let offset = 0, query = '';
  const openForm = (operation, values, target) => ctx.go('granted', { operation, values, target });
  async function show(id) {
    if (!ctx.confirmLeave()) return;
    ctx.selectTab(id);
    const signal = reads.next();
    const read = (name, params) => ctx.api(name, params, { signal });
    tabsEl.replaceChildren(...tabs.map(([key, label]) => h('button', {
      type: 'button', class: 'seg-tab', role: 'tab',
      'aria-selected': String(id === key), onClick: () => show(key)
    }, label, key === 'incidents' && pending)));
    const local = { ...ctx, signal, api:(name, data, options) => ctx.api(name, data, { signal, ...options }) };
    body.setAttribute('aria-busy', 'true');
    body.replaceChildren();
    const put = (...nodes) => { if (!signal.aborted) body.replaceChildren(...nodes.filter(Boolean)); };
    try {
      if (id === 'online') {
        const size = 40;
        const data = await read('realm.online', { limit: size, offset, query });
        const find = can('accounts.find') && ctx.canVisit('players', 'directory');
        const actions = can('accounts.find') && ['accounts.ban','accounts.mute','accounts.kick'].some(can);
        const search = h('input', { type: 'search', value: query, 'aria-label': '按昵称或 UID 查找在线玩家', placeholder: '昵称或 UID' });
        const filter = h('form', 'toolbar', search, h('button', { type: 'submit', class: 'ghost-btn sm' }, '查找'));
        filter.onsubmit = e => { e.preventDefault(); query = search.value.trim(); offset = 0; show(id); };
        const prev = button('上一页', () => { offset = Math.max(0, offset - size); show(id); });
        const next = button('下一页', () => { offset += size; show(id); });
        prev.disabled = !offset; next.disabled = offset + size >= data.total;
        const online = table(['昵称', '玩家 UID', '场景编号', '频道', ...(find || actions ? ['操作'] : [])],
          data.players.map(p => [p.nickname, p.uid, p.scene, p.channel, ...(find || actions ? [
            h('div', 'row-actions', find && button('查找玩家', () =>
              ctx.go('players', { tab:'directory', mode:'uid', query:String(p.uid) })),
              ...playerActions(local, p, () => show(id), { kick:true, size:'sm' }))] : [])]), '没有匹配的在线玩家。');
        online.classList.add('duty-online');
        put(filter, online,
          h('div', 'toolbar', h('span', 'muted-note', '共 ' + data.total + ' 人'), prev, next));
      } else if (id === 'bans' || id === 'mutes') {
        await renderRestrictions(body, local, id);
      } else if (id === 'incidents') {
        await renderIncidents(body, local);
      } else if (id === 'safety') {
        const { renderSafety } = await import('../duty/safety.js');
        if (!signal.aborted) await renderSafety(body, local);
      } else if (id === 'maintenance') {
        const current = can('maintenance.get') ? await read('maintenance.get') : null;
        const status = current ? h('div', 'op-heading', h('h2', null, current.enabled ? '维护中' : '正常开放'),
          current.reason ? h('span', 'muted-note', current.reason) : null) : null;
        const actions = h('div', 'toolbar');
        if (can('maintenance.set')) {
          for (const enabled of [true, false]) if (current?.enabled !== enabled) actions.append(
            button(enabled ? '开启维护' : '结束维护', () => openForm('maintenance.set', { enabled, revision: current?.revision })));
        }
        put(...[status, actions].filter(Boolean));
      } else {
        const { records } = await read('audit.list', { limit: 100 });
        put(table(['操作时间（北京）', '管理员', '操作', '玩家 UID', '结果', '详情'], records.map(r => [
          time(r.time), r.source, operationTitle(r.command), r.uid_text, outcomeTitle(r.outcome), auditDetail(r)]), '暂无操作记录。'));
      }
    } catch (err) { put(h('p', 'alert-banner danger', err.message)); }
    finally { if (!signal.aborted) body.setAttribute('aria-busy', 'false'); }
  }
  await show(tabs.find(([id]) => opts.tab === id)?.[0] || tabs[0][0]);
}
