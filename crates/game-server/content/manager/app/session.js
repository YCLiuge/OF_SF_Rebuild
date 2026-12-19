import { api, el, notify, state } from '../api.js';
import { availableRoutes } from './routes.js';

export function installSession(router, navigation) {
  const form = el('login'), password = el('admin-password'), status = el('login-status');
  const workspaceControls = ['workspace','logout','global-refresh','cmd-trigger','nav-toggle'];
  const address = el('server-address');
  address.value = location.origin;
  function showLoginCover() {
    const image = document.querySelector('.manager-cover img');
    if (!image.hasAttribute('src')) image.src = image.dataset.src;
  }

  function leave(message = '') {
    ++state.session;
    state.identity = null;
    state.operations = {};
    state.telemetry = null;
    router.stop();
    navigation.closeCommands();
    password.value = '';
    password.type = 'password';
    el('toggle-password').textContent = '显示';
    el('toggle-password').setAttribute('aria-label', '显示密码');
    el('filter').value = '';
    for (const id of [...workspaceControls,'live-pill']) el(id).hidden = true;
    el('connect').hidden = false;
    showLoginCover();
    el('top-crumb').textContent = '管理员登录';
    status.textContent = message;
    notify('');
    el('admin-username').focus({preventScroll:true});
  }

  async function enter(identity, epoch) {
    const [manifest, schema] = await Promise.all([api('/admin/v1/workbenches'), api('/admin/v1/schema')]);
    if (epoch !== state.session) return;
    const routes = availableRoutes(manifest);
    if (!routes.length) throw Error('此管理账号没有可用的工作台。');
    navigation.closeCommands();
    state.identity = identity;
    state.operations = schema.operations;
    el('rail-meta').textContent = identity.username + ' · ' + (identity.role === 'root' ? '核心管理员' : '管理员');
    status.textContent = '';
    el('connect').hidden = true;
    for (const id of workspaceControls) el(id).hidden = false;
    await router.start(routes);
  }
  async function restore() {
    const epoch = state.session;
    try {
      const identity = await api('/admin/v1/auth/session');
      if (epoch === state.session) await enter(identity, epoch);
    } catch (error) {
      if (epoch !== state.session) return;
      if (error.status === 401 && !state.identity) {
        showLoginCover();
        if (document.activeElement === document.body) el('admin-username').focus({preventScroll:true});
      } else { leave(error.message); }
    }
  }
  function selectedOrigin() {
    const raw = address.value.trim();
    let url;
    const local = host => host === 'localhost' || host === '[::1]' || /^127\.\d+\.\d+\.\d+$/.test(host);
    try {
      url = new URL(raw.includes('://') ? raw : 'https://' + raw);
      if (!raw.includes('://') && local(url.hostname)) url = new URL('http://' + raw);
    } catch { /* handled below */ }
    const loopback = url && local(url.hostname);
    if (!url || (url.protocol !== 'https:' && !(url.protocol === 'http:' && loopback))
        || url.username || url.password || url.search || url.hash || !['/', '/admin', '/admin/', '/admin/index.html'].includes(url.pathname)) {
      throw Error('请输入区服 HTTPS 管理地址，或本机回环地址。');
    }
    return url.origin;
  }
  function switchServer() {
    const origin = selectedOrigin();
    if (origin === location.origin) return false;
    password.value = '';
    location.assign(origin + '/admin/');
    return true;
  }
  const openServer = el('open-server');
  address.addEventListener('input', () => {
    try { openServer.hidden = selectedOrigin() === location.origin; }
    catch { openServer.hidden = !address.value.trim(); }
  });
  openServer.onclick = () => {
    try { switchServer(); } catch (error) { status.textContent = error.message; address.focus(); }
  };
  address.addEventListener('keydown', event => {
    if (event.key === 'Enter' && !openServer.hidden) { event.preventDefault(); openServer.click(); }
  });
  form.addEventListener('submit', async event => {
    event.preventDefault();
    const submit = form.querySelector('[type=submit]');
    if (submit.disabled) return;
    submit.disabled = true;
    const epoch = ++state.session;
    try {
      if (switchServer()) return;
      status.textContent = '正在登录…';
      const identity = await api('/admin/v1/auth/login', {
        username:el('admin-username').value.trim(), password:password.value,
      }, {method:'POST'});
      if (epoch !== state.session) return;
      password.value = '';
      await enter(identity, epoch);
    } catch (error) {
      if (epoch === state.session) status.textContent = error.message;
    } finally { submit.disabled = false; }
  });
  el('toggle-password').onclick = () => {
    password.type = password.type === 'password' ? 'text' : 'password';
    const label = password.type === 'text' ? '隐藏' : '显示';
    el('toggle-password').textContent = label;
    el('toggle-password').setAttribute('aria-label', label+'密码');
  };
  el('logout').onclick = async () => {
    if (!router.confirmLeave()) return;
    try { await api('/admin/v1/auth/logout', {}, {method:'POST'}); leave(); }
    catch (error) { if (state.identity) notify(error.message); }
  };
  document.addEventListener('manager-session-ended', () => leave('登录已过期或权限已变更，请重新登录。'));
  let refreshing = false;
  document.addEventListener('manager-permissions-changed', async () => {
    if (refreshing || !state.identity) return;
    refreshing = true;
    try { await restore(); } finally { refreshing = false; }
  });
  window.addEventListener('pageshow', event => { if (event.persisted) restore(); });
  try { sessionStorage.removeItem('of_sf_admin_session_token'); } catch {}
  restore();
}
