import { el, h, state, svgIcon, LIFECYCLE_LABELS } from '../api.js';
import { ICONS } from './routes.js';
import { installCommands } from './commands.js';
import { trackIncidents } from './incident-count.js';

function matchingTab(id, search) {
  const terms = {
    world: [['烟花','fireworks'],['firework','fireworks'],['祈愿','blessings']],
    rewards: [['兑换','codes'],['礼包码','codes'],['图鉴','catalog'],['物品','catalog'],['历史','history']],
    moderation: [['照片','photos'],['举报','reports']], players: [['gm','gm']],
    duty: [['检测','safety'],['阈值','safety'],['频率','safety'],['限速','safety'],['safety','safety'],
      ['禁言','mutes'],['解禁','mutes'],['mute','mutes'],['异常','incidents'],['告警','incidents'],['判决','incidents'],
      ['incident','incidents'],['封禁','bans'],['解封','bans'],['维护','maintenance'],['审计','audit'],['日志','audit']],
  };
  return terms[id]?.find(([keyword]) => search.includes(keyword))?.[1];
}

export function installNavigation(router) {
  const commands = installCommands(router);
  const filter = el('filter');
  const menu = el('nav-toggle');
  const narrow = matchMedia('(max-width:820px)');
  const nav = el('operations');
  let lastRoutes, lastSearch, activeId, counter;
  let items = [];
  function toggleRail(open, focus = false) {
    el('workspace').classList.toggle('nav-open', open);
    menu.setAttribute('aria-expanded', String(open));
    if (focus) (open ? filter : menu).focus();
  }
  menu.onclick = () => toggleRail(menu.getAttribute('aria-expanded') !== 'true', true);
  narrow.addEventListener('change', () => toggleRail(false));
  document.querySelector('.skip-workbench').onclick = event => { event.preventDefault(); el('workbench').focus(); };
  function draw() {
    const search = filter.value.trim().toLowerCase();
    const routes = router.routes();
    if (activeId !== router.current() || !state.identity) toggleRail(false);
    activeId = router.current();
    if (lastRoutes === routes && lastSearch === search) { updateItems(); return; }
    if (lastRoutes !== routes) {
      counter?.abort();
      counter = router.canTab('duty', 'incidents') ? trackIncidents(updateItems) : null;
    }
    lastSearch = search;
    lastRoutes = routes;
    items = [];
    const sections = new Map();
    for (const route of routes) {
      if (![route.title,route.group,route.description,route.keywords].join(' ').toLowerCase().includes(search)) continue;
      if (!sections.has(route.group)) sections.set(route.group,
        h('div','rail-group',h('div','rail-group-label',route.group)));
      const tab = matchingTab(route.id, search);
      const options = tab && router.canTab(route.id,tab) ? {tab} : {};
      const badge = h('span','rail-badge');
      const button = h('button',{
        type:'button',class:'rail-item',dataset:{nav:route.id},
        onClick:async () => {
          if (await router.open(route.id, options) && narrow.matches && menu.getAttribute('aria-expanded') === 'true') {
            toggleRail(false); el('workbench').focus({preventScroll:true});
          }
        },
      }, h('span','rail-item-main',svgIcon(ICONS[route.id] || ICONS.overview,15,'rail-item-ico'),h('span',null,route.title)),
      badge);
      items.push({route,button,badge});
      sections.get(route.group).append(button);
    }
    nav.replaceChildren(...sections.values());
    if (state.identity && !sections.size) nav.append(h('p','muted-note','未找到匹配模块'));
    updateItems();
  }
  function updateItems() {
    for (const {route, button, badge} of items) {
      const selected = String(route.id === router.current());
      if (button.getAttribute('aria-current') !== selected) button.setAttribute('aria-current', selected);
      const warning = route.id === 'duty' ? counter?.count : route.warnFn?.(state.telemetry);
      if (route.id === 'duty') badge.title = warning ? warning + ' 条异常告警待处理' : '';
      const count = warning || route.countFn?.(state.telemetry);
      const value = count > 0 ? String(count) : '';
      if (badge.textContent !== value) badge.textContent = value;
      badge.hidden = !value;
      badge.classList.toggle('warn', !!warning);
    }
  }
  function updateTelemetry(tel) {
    state.telemetry = tel;
    const chip = el('live-pill');
    chip.hidden = false;
    if (!tel) {
      chip.dataset.state = 'warn';
      el('live-pill-text').textContent = '采样失败';
      chip.title = '未取得最新数据，打开总览重新读取';
      updateItems(); return;
    }
    const lifecycle = tel.status?.lifecycle;
    chip.title = '最近采样 '+new Date().toLocaleTimeString('zh-CN',{hour12:false})+'，打开运行总览';
    chip.dataset.state = lifecycle === 'running' ? 'ok' : ['stopping','busy'].includes(lifecycle) ? 'warn' : 'bad';
    el('live-pill-text').textContent = (LIFECYCLE_LABELS[lifecycle] || lifecycle || '—')
      + ' · ' + (tel.capacity?.used ?? '—') + '/' + (tel.capacity?.limit ?? '—');
    updateItems();
  }
  filter.oninput = draw;
  filter.onkeydown = e => { if (e.key === 'Enter') el('operations').querySelector('.rail-item')?.click(); };
  el('live-pill').onclick = () => router.open('overview');
  el('global-refresh').onclick = router.refresh;
  document.addEventListener('keydown', e => {
    if (!state.identity || el('workspace').hidden || document.querySelector('dialog[open]')) return;
    if (!el('cmd-modal').hidden) {
      if (e.key === 'Escape') { e.preventDefault(); commands.close(); }
      return;
    }
    const editing = ['INPUT','TEXTAREA','SELECT'].includes(document.activeElement?.tagName);
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'k') {
      e.preventDefault(); commands.open();
    } else if (e.key === '/' && !editing && !e.ctrlKey && !e.metaKey) {
      e.preventDefault(); if (narrow.matches) toggleRail(true); filter.focus(); filter.select();
    } else if (e.key === 'Escape' && menu.getAttribute('aria-expanded') === 'true') {
      toggleRail(false, true);
    } else if (e.key === 'Escape' && !editing && router.current() !== 'overview') {
      router.open('overview');
    }
  });
  return {draw, updateTelemetry, closeCommands:commands.close};
}
