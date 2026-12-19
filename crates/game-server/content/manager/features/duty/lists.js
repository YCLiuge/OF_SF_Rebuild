import { h, readScope } from '../../api.js';
import { can, btn, identity, pager, time } from './common.js';
import { restrictionDialog } from './restrictions.js';

export async function renderRestrictions(body, ctx, tab) {
  const kind = tab === 'mutes' ? 'mute' : 'ban';
  const label = kind === 'mute' ? '禁言' : '封禁';
  const read = can('accounts.' + tab);
  const revoke = can('accounts.un' + kind);
  const scope = readScope(ctx.signal);
  const actions = h('div', 'row-actions');
  const results = h('div', 'duty-list');
  const page = pager(load);
  const warning = h('p', { class:'alert-banner danger', role:'alert', hidden:true });
  const find = h('input', { type:'search', placeholder:'筛选本页昵称、UID 或账号', 'aria-label':'筛选本页玩家' });
  let rows = [];
  if (ctx.canVisit('players','directory')) actions.append(btn('前往玩家名录', () => ctx.go('players', { tab:'directory' })));
  if (can('accounts.' + kind)) actions.append(btn(label + '玩家', () => restrictionDialog(ctx, kind, null, load), 'solid-btn sm'));
  if (!read && revoke) actions.append(btn('解除' + label, () => restrictionDialog(ctx, 'un' + kind)));
  const head = h('div', 'duty-heading',
    h('div', null, h('h2', null, label + '名单'), h('p', 'muted-note',
      read ? '仅列出生效中的记录。所有时间均为北京时间。' :
        '你没有查看该名单的权限，可按玩家账号引用执行已授权的操作。')), actions);
  body.replaceChildren(head);
  if (!read) return;
  const total = h('span', 'muted-note');
  body.append(h('div', 'duty-tools', find, total, btn('刷新', load)), warning, results, page.bar);
  find.oninput = draw;
  function draw() {
    const q = find.value.trim().toLowerCase();
    const filtered = rows.filter(r => [r.uid, r.username, r.nickname].some(s => String(s ?? '').toLowerCase().includes(q)));
    total.textContent = '本页 ' + filtered.length + ' / ' + rows.length + ' 人';
    results.replaceChildren(...filtered.map(r => {
      const target = { ...r, [kind + '_revision']:r.revision };
      const details = h('div', 'duty-reason', h('div', null, r.reason || '未记录原因'),
        h('small', 'muted-note', [r.actor || '未记录操作人', r.created_at && time(r.created_at)].filter(Boolean).join(' · ')));
      return h('article', 'restriction-row', identity(r), details,
        h('div', 'duty-expiry', h('small', 'muted-note', '自动解除'), r.expires_at == null
          ? h('span', 'tag warn', '长期') : h('span', null, time(r.expires_at))),
        revoke && btn('解除' + label, () => restrictionDialog(ctx, 'un' + kind, target, load)));
    }));
    if (!filtered.length) results.append(h('p', 'duty-empty', q || page.before != null ? '本页没有符合条件的玩家。' : '当前没有生效的' + label + '。'));
  }
  async function load() {
    if (ctx.signal.aborted || !read) return;
    const signal = scope.next();
    results.setAttribute('aria-busy', 'true');
    results.inert = page.bar.inert = true;
    warning.hidden = true;
    try {
      const result = await ctx.api('accounts.' + tab, { limit:40, before:page.before }, { signal });
      if (signal.aborted) return;
      rows = result[tab];
      page.update(result.next_before);
      draw();
    } catch (error) {
      if (signal.aborted) return;
      warning.hidden = false;
      warning.textContent = error.message + ' 请刷新名单。';
      rows = [];
      results.replaceChildren();
      total.textContent = '';
      page.update(null);
    } finally {
      if (!signal.aborted) {
        results.inert = page.bar.inert = false;
        results.setAttribute('aria-busy', 'false');
      }
    }
  }
  await load();
}
