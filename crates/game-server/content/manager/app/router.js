import { api, bindView, el, h, state, VIEW_CLOSED } from '../api.js';
import { applyPalette } from './appearance.js';
import { canOpenTab } from './routes.js';

// A workbench owns its mount, outstanding reads, dirty form and disposal hooks.
// Late completions can only affect the detached mount they originally received.
export function createRouter(onChange, onTelemetry, standby) {
  let directory = new Map();
  let routeList = [];
  let active = null;
  let dirty = null;

  function setDirty(handlers) {
    dirty = handlers;
    el('dirty-banner').hidden = !dirty;
  }
  function confirmLeave() {
    return !dirty || window.confirm('当前页面有未保存的配置修改，确定放弃并离开？');
  }
  function dispose() {
    if (active) {
      const previous = active;
      active = null;
      previous.controller.abort(new DOMException(VIEW_CLOSED, 'AbortError'));
      previous.mount.remove();
    }
    bindView(undefined);
    setDirty(null);
  }
  function canTab(id, tab) {
    return directory.has(id) && canOpenTab(state.operations, id, tab);
  }
  function fallback() {
    if (state.identity?.role === 'root' && directory.has('overview')) return 'overview';
    return routeList.find(route => route.id !== 'granted')?.id || 'granted';
  }
  function fromLocation() {
    return location.hash.replace(/^#\/?/, '');
  }
  function writeLocation(id, replace) {
    if (fromLocation() === id) return;
    history[replace ? 'replaceState' : 'pushState'](null, '', '#' + id);
  }

  async function open(id, opts = {}, { restore = false, force = false } = {}) {
    const target = directory.get(id);
    if (!target || !canTab(id, opts.tab)) return;
    if (!force && !confirmLeave()) {
      if (restore && active) writeLocation(active.id, false);
      return;
    }
    const changed = active?.id !== id;
    dispose();
    const controller = new AbortController();
    const mount = h('div', { class: 'wb-view', dataset: { workbench: id }, 'aria-busy': 'true' });
    const view = { id, opts, controller, mount };
    active = view;
    bindView(controller.signal);
    el('workbench').replaceChildren(mount);
    el('top-crumb').textContent = target.title;
    writeLocation(id, restore);
    onChange();
    if (changed) {
      window.scrollTo(0, 0);
      el('workbench').focus({preventScroll:true});
    }
    const current = () => active === view;
    const ctx = {
      signal: controller.signal,
      onDispose(cleanup) {
        if (controller.signal.aborted) cleanup();
        else controller.signal.addEventListener('abort', cleanup, { once: true });
      },
      api: (name, data, options = {}) => api(name, data, { signal: controller.signal, ...options }),
      go: (route, options) => current() && open(route, options),
      standby: () => current() && standby(),
      canVisit: (route, tab) => current() && canTab(route, tab),
      selectTab(tab) {
        if (!current() || !canTab(id, tab)) return;
        view.opts = { ...view.opts, tab };
      },
      setDirty: (value, handlers) => { if (current()) setDirty(value ? handlers : null); },
      confirmLeave: () => {
        if (!current() || !confirmLeave()) return false;
        setDirty(null);
        return true;
      },
      syncTopTelemetry: value => { if (current()) onTelemetry(value); },
      async refreshTelemetrySilent() {
        if (!current() || !state.operations['realm.telemetry']) return;
        try {
          const value = await api('realm.telemetry', undefined, { signal: controller.signal });
          if (current()) onTelemetry(value);
        } catch { /* Keep the latest successful sample. */ }
      },
      applyPalette,
    };
    try {
      const render = await target.load();
      if (current()) await render(mount, ctx, opts);
    } catch (error) {
      if (current()) mount.replaceChildren(h('p', 'alert-banner danger', error.message));
    } finally {
      if (current()) mount.setAttribute('aria-busy', 'false');
    }
    return current();
  }

  el('dirty-save').onclick = () => dirty?.save?.();
  el('dirty-discard').onclick = () => dirty?.discard?.();
  window.addEventListener('hashchange', () => {
    if (directory.size) open(directory.has(fromLocation()) ? fromLocation() : fallback(), {}, {restore:true});
  });
  return {
    open, canTab, confirmLeave,
    current: () => active?.id,
    routes: () => routeList,
    refresh: () => active && open(active.id, active.opts),
    start(routes) {
      routeList = routes;
      directory = new Map(routes.map(item => [item.id, item]));
      return open(directory.has(fromLocation()) ? fromLocation() : fallback(), {}, {restore:true, force:true});
    },
    stop() {
      dispose();
      directory.clear();
      routeList = [];
      onChange();
    },
  };
}
