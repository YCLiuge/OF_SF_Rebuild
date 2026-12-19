import { h, notify } from '../../api.js';
import { can, btn, dialog, identity, time } from './common.js';
import { playerActions } from './restrictions.js';

export const categories = {
  skills:'技能异常', fireworks:'烟花异常', login:'频繁登录', logout:'频繁登出',
  chat_speed:'聊天过快', chat_repeat:'重复发言', actions:'动作异常',
  requests:'请求异常', movement:'移动异常', mod:'Mod 异常',
};
export const statuses = { open:'待处理', resolved:'已确认', dismissed:'已忽略' };
export const priorities = { high:'紧急 · 已自动处理', repeat:'关注 · 多次触发', normal:'一般 · 首次触发' };
export const priority = row => row.kicked ? 'high' : row.occurrences > 1 ? 'repeat' : 'normal';
export function severity(row) {
  const level = priority(row);
  const label = row.kicked ? (row.category === 'login' ? '紧急 · 已拒绝登录' : '紧急 · 已踢下线') : priorities[level];
  return h('span', 'tag ' + ({ high:'danger', repeat:'warn', normal:'blue' })[level], label);
}
export function activity(row) {
  const window = row.window_ms >= 1000 ? (row.window_ms / 1000) + ' 秒' : row.window_ms + ' 毫秒';
  return '采样峰值 ' + row.peak + ' 次 / ' + window;
}

export function incidentDetail(ctx, item, refresh) {
  const open = item.state === 'open';
  const review = open && can('incidents.review');
  const title = categories[item.category] || '其他异常';
  const facts = [
    ['首次触发', time(item.first_at)], ['最近触发', time(item.last_at)],
    ['消息编号', item.packet_id ? '#' + item.packet_id : item.category === 'login' ? '账号登录' : 'Mod 中继'], ['告警样本', item.occurrences + ' 条'],
    ['窗口统计', activity(item)], ['自动处置', item.kicked ? item.category === 'login' ? '已拒绝新登录' : '已踢下线' : '仅告警'],
  ];
  const summary = h('div', 'panel-body duty-stack',
    h('div', 'duty-target', identity(item), severity(item)),
    h('dl', 'incident-facts', ...facts.map(([label, value]) => h('div', null, h('dt', null, label), h('dd', null, value)))),
    h('p', 'muted-note', '采样峰值取自触发告警时的统计窗口。样本数不代表操作总数，请核对时间和玩家行为再判决。'));
  const box = dialog(ctx.signal, title + ' · 告警 #' + item.id, summary);
  if (!open) {
    summary.append(h('div', 'incident-verdict', h('strong', null, statuses[item.state] || '已处理'),
      h('span', 'muted-note', [item.reviewer, item.reviewed_at && time(item.reviewed_at)].filter(Boolean).join(' · ')),
      h('p', null, item.note || '未填写判决说明')));
    return;
  }
  const result = h('p', { role:'status', class:'muted-note' }, '处置立即生效，告警仍需单独判决。');
  const feedback = h('p', { role:'alert', class:'alert-banner danger', hidden:true });
  const buttons = playerActions(ctx, item, message => { result.textContent = message + '。告警仍待处理。'; },
    { kick:true, size:'sm' });
  if (buttons.length) summary.append(h('div', 'duty-heading', h('strong', null, '玩家处置'),
    h('div', 'row-actions', ...buttons)), result);
  if (!review) {
    summary.append(h('p', 'muted-note', '该告警待有判决权限的管理员核实。'));
    return;
  }
  const note = h('textarea', { name:'note', rows:3, maxlength:300, required:true, placeholder:'填写依据或已执行的处置，最多 300 字' });
  const form = h('form', null, h('div', 'panel-body duty-stack',
    h('label', 'duty-field', '判决说明', note), h('p', 'muted-note', '确认和忽略都只记录判决。已有禁言和封禁仍按原期限生效。'), feedback),
    h('div', 'panel-foot', h('button', { type:'submit', class:'ghost-btn', value:'dismissed' }, '忽略告警'),
      h('button', { type:'submit', class:'solid-btn', value:'resolved' }, '确认异常')));
  box.append(form);
  form.onsubmit = async e => {
    e.preventDefault();
    const state = e.submitter?.value;
    if (!state || box.inert || ctx.signal.aborted) return;
    try {
      if (!note.value.trim()) throw Error('请填写判决说明。');
      box.inert = true;
      await ctx.api('incidents.review', { id:item.id, revision:item.revision, state, note:note.value.trim() });
      if (ctx.signal.aborted) return;
      box.close();
      notify('告警 #' + item.id + ' ' + statuses[state], 3200, 'ok');
      refresh();
    } catch (error) {
      feedback.hidden = false;
      feedback.textContent = error.message;
      if ([404,409,412].includes(error.status)) {
        feedback.append(btn('关闭并刷新', () => { box.close(); refresh(); }));
        form.querySelectorAll('[type=submit]').forEach(button => { button.disabled = true; });
      }
    } finally { box.inert = false; }
  };
}
