import { h, state } from '../../api.js';
import { canWorldTab } from '../../app/routes.js';

const tabs = {
  plaza: ['海上舞台导演台 (58 套)', () => import('./plaza.js')],
  scenery: ['广场布景', () => import('./scenery.js')],
  blessings: ['祈愿树排期 (63 期)', () => import('./blessings.js')],
  fireworks: ['广场烟花', () => import('./fireworks.js')],
};

export async function renderWorldDirector(host, ctx, opts = {}) {
  let active;
  let generation = 0;
  const available=Object.entries(tabs).filter(([tab])=>canWorldTab(state.operations,tab));
  async function show(id, refresh = false) {
    if (!available.some(([tab])=>tab===id)) id=available[0]?.[0];
    if (!id) return;
    if (active && !refresh && (active === id || !ctx.confirmLeave())) return;
    active = id;
    ctx.selectTab(id);
    const revision = ++generation;
    const current = () => revision === generation && host.isConnected && !ctx.signal?.aborted;
    const header = h('div', 'wb-header');
    const body = h('div');
    const buildTabs = (actions = []) => h('div', 'wb-actions',
      h('div', { class: 'seg-tabs', role: 'tablist' }, ...available.map(([key, [label]]) =>
        h('button', { type: 'button', class: 'seg-tab', role: 'tab', 'aria-selected': String(key === id),
          onClick: () => show(key) }, label))), ...actions);
    const pageContext = { ...ctx, setDirty: (...args) => { if (current()) ctx.setDirty(...args); } };
    ctx.setDirty(false);
    header.append(buildTabs());
    host.replaceChildren(header, body);
    try {
      const page = await tabs[id][1]();
      if (current()) await page.render({ header, body, buildTabs, ctx: pageContext, current,
        reload: () => current() && show(id, true) });
    } catch (error) {
      if (current()) body.replaceChildren(h('p', 'alert-banner danger', error.message));
    }
  }
  await show(opts.tab);
}
