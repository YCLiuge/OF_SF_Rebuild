import { api, el, notify, state, LIFECYCLE_LABELS } from '../api.js';
import { availableRoutes } from './routes.js';

const PHASE_INFO = {
  stopping: '区服正在安全停服。在线玩家会收到通知，倒计时结束后将保存进度。此页会自动更新。',
  standby: '游戏服务已停止，管理端仍可使用。开服后将自动返回工作台。',
  starting: '正在按原有配置启动区服。管理连接可能短暂中断，恢复后将自动返回工作台。',
  start_failed: '游戏服务未能启动。请检查宿主机日志和区服配置，排除问题后重试。',
};
const mayStart = () => ['standby', 'start_failed'].includes(state.lifecycle);

export function installSession(router, navigation) {
  const form = el('login'), password = el('admin-password'), status = el('login-status');
  const workspaceControls = ['workspace','global-refresh','cmd-trigger','nav-toggle'];
  const panel = el('realm-control'), start = el('realm-start'), refresh = el('realm-refresh');
  const message = el('realm-message');
  let timer, checking, writing = false, failures = 0, reload = false;
  const address = el('server-address');
  address.value = location.origin;
  function showLoginCover() {
    const image = document.querySelector('.manager-cover img');
    if (!image.hasAttribute('src')) image.src = image.dataset.src;
  }

  function leave(message = '') {
    ++state.session;
    cancelRead();
    failures = 0;
    writing = reload = false;
    state.identity = null;
    state.operations = {};
    state.telemetry = null;
    state.lifecycle = null;
    router.stop();
    navigation.closeCommands();
    password.value = '';
    password.type = 'password';
    el('toggle-password').textContent = '显示';
    el('toggle-password').setAttribute('aria-label', '显示密码');
    el('filter').value = '';
    for (const id of [...workspaceControls,'live-pill','logout','realm-control']) el(id).hidden = true;
    el('realm-operator').textContent = '';
    el('connect').hidden = false;
    showLoginCover();
    el('top-crumb').textContent = '管理员登录';
    status.textContent = message;
    notify('');
    el('admin-username').focus({preventScroll:true});
  }

  function updateButtons() {
    start.hidden = !mayStart();
    start.disabled = writing || !!failures || !state.operations['realm.start'];
    refresh.disabled = writing || !!checking;
    for (const button of document.querySelectorAll('[data-standby]')) button.disabled = writing;
  }
  function showMessage(text = '') {
    message.textContent = text;
    message.hidden = !text;
  }
  function pause(phase) {
    const first = panel.hidden;
    state.lifecycle = phase;
    state.telemetry = null;
    navigation.closeCommands();
    router.stop(); // Dispose workbench requests, telemetry and incident timers.
    for (const id of [...workspaceControls, 'live-pill']) el(id).hidden = true;
    el('top-crumb').textContent = '区服状态';
    el('realm-target').textContent = location.host;
    el('realm-operator').textContent = state.identity.username;
    el('realm-title').textContent = LIFECYCLE_LABELS[phase] || '正在核对区服状态';
    const denied = mayStart() && !state.operations['realm.start'];
    el('realm-info').textContent = (PHASE_INFO[phase] || '正在恢复管理连接，请勿重复提交。')
      + (denied ? ' 当前账号没有开服权限，请联系有权限的管理员。' : '');
    start.textContent = phase === 'start_failed' ? '重试开服' : '开服';
    panel.dataset.phase = phase;
    panel.hidden = false;
    showMessage();
    updateButtons();
    if (first) el('realm-title').focus();
  }
  async function enter(identity, epoch, signal) {
    const schema = await api('/admin/v1/schema', undefined, { signal });
    if (epoch !== state.session || signal?.aborted) return;
    const phase = schema.lifecycle ?? identity.lifecycle ?? 'running';
    let routes;
    if (phase === 'running') {
      const manifest = await api('/admin/v1/workbenches', undefined, { signal });
      if (epoch !== state.session || signal?.aborted) return;
      routes = availableRoutes(manifest);
      if (!routes.length) throw Error('此管理账号没有可用的工作台。');
    }
    navigation.closeCommands();
    state.identity = identity;
    // Full shutdown is reserved for host scripts, including in the generic command directory.
    state.operations = { ...schema.operations };
    delete state.operations['realm.stop'];
    password.value = '';
    el('rail-meta').textContent = identity.username + ' · ' + (identity.role === 'root' ? '核心管理员' : '管理员');
    status.textContent = '';
    el('connect').hidden = true;
    el('logout').hidden = false;
    if (phase !== 'running') return pause(phase);
    panel.hidden = true;
    state.lifecycle = phase;
    for (const id of workspaceControls) el(id).hidden = false;
    // A slow workbench must not prevent the session monitor from seeing standby.
    void router.start(routes);
  }
  function cancelRead() {
    clearTimeout(timer);
    checking?.abort();
    checking = null;
  }
  function schedule(delay) {
    clearTimeout(timer);
    if (document.hidden || writing || checking || (!state.identity && !failures)) return;
    const interval = { running:30000, standby:10000, start_failed:10000, stopping:3000, starting:2000 };
    const next = failures ? Math.min(30000, 1000 * (2 ** Math.min(failures, 5))) : interval[state.lifecycle];
    timer = setTimeout(restore, delay ?? next ?? 2000);
  }
  // Only read the authenticated session while the game is offline. No status grant is required.
  async function restore() {
    if (checking || writing || document.hidden || form.querySelector('[type=submit]').disabled) return;
    clearTimeout(timer);
    const owner = checking = new AbortController();
    const signal = AbortSignal.any([owner.signal, AbortSignal.timeout(10000)]);
    const epoch = state.session;
    updateButtons();
    try {
      const identity = await api('/admin/v1/auth/session', undefined, { signal });
      if (epoch !== state.session || owner.signal.aborted) return;
      const phase = identity.lifecycle ?? 'running';
      const previous = state.identity;
      if (reload || !previous || previous.username !== identity.username || previous.role !== identity.role
          || previous.revision !== identity.revision || (phase === 'running' && state.lifecycle !== phase)) {
        await enter(identity, epoch, signal);
        if (epoch !== state.session || owner.signal.aborted) return;
        reload = false;
      } else if (state.lifecycle !== phase) pause(phase);
      if (failures) showMessage();
      failures = 0;
    } catch (error) {
      if (epoch !== state.session || owner.signal.aborted) return;
      if (error.status === 401 && !state.identity) {
        if (failures) status.textContent = '';
        failures = 0;
        showLoginCover();
        if (document.activeElement === document.body) el('admin-username').focus({preventScroll:true});
      } else if (error.status === 403 || error.status === 401) leave(error.message);
      else {
        failures++;
        const retry = '管理连接暂时中断，正在自动重连。';
        if (!state.identity) { showLoginCover(); status.textContent = retry; }
        else if (!panel.hidden) showMessage(retry);
        else if (failures === 1) notify(retry, 5000, 'warn');
      }
    } finally {
      if (checking === owner) {
        checking = null;
        updateButtons();
        schedule();
      }
    }
  }
  async function change(stop) {
    const op = stop ? 'realm.standby' : 'realm.start';
    if (writing || !state.operations[op] || (stop ? state.lifecycle !== 'running' : !mayStart() || failures)) return;
    if (stop && !router.confirmLeave()) return;
    const text = stop
      ? '确认安全停服？在线玩家将收到通知并在倒计时结束后断开。管理端会保留。'
        + (state.operations['realm.start'] ? '停服后可在此重新开服。' : '当前账号没有开服权限，需由其他管理员开服。')
      : '确认按原有配置开服？';
    if (!window.confirm(location.host + '\n' + text)) return;
    cancelRead();
    writing = true;
    updateButtons();
    showMessage();
    const epoch = state.session;
    try {
      // A lost POST reply is ambiguous. Only the read-only probe may be retried.
      const result = await api(op, {}, { method:'POST', timeoutMs:15000 });
      if (epoch !== state.session) return;
      if (!result?.requested || result.lifecycle !== (stop ? 'stopping' : 'starting')) throw Error();
      pause(result.lifecycle);
    } catch (error) {
      if (epoch !== state.session) return;
      if (!error.status || error.status === 409) {
        pause('checking');
        notify(error.status === 409 ? error.message : '未收到确认，正在核对区服状态。请勿重复提交。', 6000, 'warn');
      }
      else if (!panel.hidden) showMessage(error.message);
      else notify(error.message);
    } finally {
      if (epoch === state.session) {
        writing = false;
        updateButtons();
        schedule(250);
      }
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
    cancelRead();
    failures = 0;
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
      await enter(identity, epoch, AbortSignal.timeout(10000));
    } catch (error) {
      if (epoch === state.session) {
        status.textContent = error.message;
        if (error.network || error.name === 'TimeoutError' || error.status >= 500) {
          failures = 1;
          status.textContent = '未能确认登录状态，正在重新连接。';
        }
      }
    } finally { submit.disabled = false; schedule(); }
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
  document.addEventListener('manager-permissions-changed', () => {
    if (!state.identity) return;
    reload = true;
    schedule(100);
  });
  const checkSoon = () => schedule(100);
  document.addEventListener('manager-check-lifecycle', checkSoon);
  document.addEventListener('visibilitychange', () => {
    if (document.hidden) clearTimeout(timer);
    else if (state.identity || failures) checkSoon();
    else if (!status.textContent && !password.value) restore();
  });
  window.addEventListener('online', checkSoon);
  window.addEventListener('pageshow', event => { if (event.persisted) { reload = true; restore(); } });
  refresh.onclick = restore;
  start.onclick = () => change(false);
  try { sessionStorage.removeItem('of_sf_admin_session_token'); } catch {}
  restore();
  return { standby: () => change(true) };
}
