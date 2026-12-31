/* Shared authenticated API transport, DOM/SVG helpers, toast notifications, and formatters */
export const state = {
  identity: null,
  session: 0,
  lifecycle: null,
  operations: {},
  telemetry: null,
};

export const el = id => document.getElementById(id);
export const VIEW_CLOSED = '工作台已关闭';
const SESSION_CLOSED = '会话已结束';

// The router binds workbench reads to a view. Submitted writes run to completion.
let viewSignal;
export function bindView(signal) {
  viewSignal = signal;
}

// Keep cancellation local to one search, list or tab. The route still owns
// the outer lifetime and all outstanding reads end when it closes.
export function readScope(owner = viewSignal) {
  let controller;
  function cancel() {
    controller?.abort(new DOMException(VIEW_CLOSED, 'AbortError'));
  }
  return {
    cancel,
    next() {
      cancel();
      controller = new AbortController();
      return owner ? AbortSignal.any([owner, controller.signal]) : controller.signal;
    },
  };
}

export function capacityEditorRange() {
  const field = state.operations['capacity.set']?.inputSchema?.properties?.limit;
  return { min: field?.minimum ?? 1, max: field?.maximum ?? 1000000 };
}

const FRIENDLY_ERRORS = {
  deck_view_required:'请同时勾选「查看训练甲板对局与招募设置」。',
  deck_changed:'服务已重启或设置已更新。请重新读取后再修改。',
  deck_confirm:'请核对训练甲板的招募方式和操作影响后重新确认。',
  partners_view_required:'请同时勾选「查看跨服互通与连接状态」。',
  partner_revision:'另一位管理员已更新配置。请重新读取后再编辑。',
  partner_registry:'合作服清单已变动。请重新读取。',
  partner_address:'地址不在这条线路的批准列表中。',
  partner_protected:'预设线路不可移除。管理台新增的线路需先取消选用并保存，再移除。',
  partner_duplicate:'该入口或固定服名已登记，请核对合作服列表。',
  partner_public:'请使用公网 IPv4 和 1024 至 65535 的 UDP 端口，并核对稳定服名。',
  partner_full:'合作服名额已满，请先移除不再使用的管理台登记项。',
  partner_unavailable:'跨服功能暂不可用，请核对服务器的地址清单。',
  partner_label:'简称需要 1 至 12 个字符，各线路不能重名。可使用中英文、数字、空格、点、短横线和下划线。',
  partner_protocol:'启用前请先确认对方支持 RemoteLink v2 和 UDP 转发。',
  partner_none:'请先选择至少一个合作服，再开启跨服互通。',
  partner_scope:'请为已启用的合作服选择互通范围并填写频道。',
  partner_room:'地图或线路无效。请检查地图是否开放、线路范围及同一地图内的对应关系。',
  partner_world:'世界频道编号超出范围或重复。请检查两侧的一对一映射。',
  partner_limits:'请核对限流范围。整服每秒消息数不能低于单频道。',
  partner_confirm:'启用互通前请确认消息范围。',
  sakura_unavailable:'线路服务暂时无法同步，请稍后重新读取。',
  sakura_changed:'这条线路已变动。请重新读取并核对最新备注。',
  sakura_busy:'已有线路操作正在确认，请稍后重试。',
  restriction_active:'该玩家已有生效中的同类限制，请刷新查看原因和到期时间。',
  safety_view_required:'请同时勾选查看检测阈值的权限。',
  incident_view_required:'请同时勾选查看异常告警的权限。',
  sakura_view_required:'请同时勾选「查看游戏线路与账号流量」。',
  delivery_changed:'另一位管理员已改过限速。请读取最新设置后重试。',
  delivery_unavailable:'无法读取或保存下载设置，请检查分发控制目录及权限。',
  mod_invalid_files:'检查发布路径、模块编号、文件类型及必需的主模块。',
  mod_limit_exceeded:'发布文件或清单超过大小限制。',
  mod_digest_mismatch:'上传文件的摘要不符，请重新选择文件。',
  mod_object_missing:'未找到完整的上传文件，请重新选择后发布。',
  mod_chunk_offset:'上传位置已变化，请再次提交以续传。',
  mod_publish_busy:'已有管理员正在发布，请稍后重新读取。',
  mod_unknown_module:'这个模块不在已签发的可选模块中，请重新读取，或导入审核过的安装包。',
  mod_sequence_changed:'当前版本已变化，请重新读取并核对差异。',
  mod_generation_exists:'检测到尚未完成的发布版本，请联系站长检查目录。',
  mod_publishing_unavailable:'签名或发布目录不可用，请联系站长检查。',
  invalid_credentials: '管理员账号或密码不正确。',
  unauthorized: '登录已过期或权限已变更，请重新登录。',
  rate_limited: '请求过于频繁，请稍后重试。',
  operator_store_unconfigured: '区服未配置管理员数据库，请联系区服负责人。',
  unknown_account: '没有找到该玩家账号，请核对登录名。',
  character_not_created: '玩家尚未创建角色。',
  confirmation_mismatch: '两次输入的账号不一致。',
  nickname_taken: '该角色昵称已被使用，请更换昵称。',
  instance_not_found: '该物品实例不存在，请刷新背包。',
  pet_warehouse_full: '玩家的宠物仓库已满。',
  unsupported_grant: '所选物品不支持直接发放到背包。',
  code_already_issued: '这个兑换码已经签发，请更换口令。',
  unknown_code: '未找到此兑换码，请核对口令。',
  batch_conflict: '此批次已用于其他邮件。请先核对投递历史，再新建邮件。',
  not_found: '未找到目标记录，请刷新后重试。',
  state_busy: '区服正在处理另一项操作，请稍后重试。',
  realm_not_running: '游戏服务已暂停，正在更新区服状态。',
  publication_busy: '有其他发布正在进行，请稍后重试。',
  digest_mismatch: '更新包的 SHA-256 摘要不匹配。',
  resource_hash_mismatch: '资源文件摘要不匹配。',
  version_must_increase: '新版本号必须高于已发布的版本。',
  storage_error: '服务端读写失败，请核对当前状态后再试。',
  reader_failed: '服务端暂时无法读取数据，请稍后重试。',
  invalid_mail: '服务端的邮件数据格式有误。',
  invalid_rewards: '服务端的奖励数据格式有误。',
  invalid_stored_rules: '区服已存储的规则格式有误。',
  invalid_stored_settings: '区服已存储的配置格式有误。',
  payload_too_large: '提交内容过大，请减少数据量后重试。',
  invalid_origin: '管理地址与区服配置不匹配，请核对后重新连接。',
  invalid_host: '管理地址不可用，请核对后重新连接。',
  unknown_operation: '此区服不支持该操作，请刷新页面。',
  invalid_method: '操作方式与服务端不匹配，请刷新页面。',
  unsupported_media_type: '提交格式与服务端不匹配，请刷新页面。',
  invalid_feature_catalog:'素材清单未能发布。请检查服务器目录、文件大小、摘要及 Unity 资源类型。',
  schedule_in_past:'定时发送时间须晚于当前时间。', already_dispatched:'这条横幅已经开始投递，无法撤销。', operation_id_conflict:'本次提交编号已被其他内容使用。',
  forbidden:'当前管理员没有此项权限。', already_exists:'这个管理员账号已存在，请更换账号名。',
  fireworks_overlap: '放映时段重叠，请检查开始和结束时间（包括次日凌晨）。',
  invalid_request: '请检查必填项及输入格式。',
  revision_conflict: '状态已被其他管理员修改，请刷新后再操作。',
  'Incorrect administrator name or password.': '管理员账号或密码不正确。',
  'Too many login attempts. Retry shortly.': '登录尝试过于频繁，请稍后再试。',
  'Operator permissions have changed. Refresh and retry.': '其他核心管理员已修改此账号的权限，请刷新后重试。',
  'Missing permission for this operation.': '当前账号没有执行此操作的权限。',
  'Server state is in use. Stop the server and retry.': '区服正在处理另一项操作，请稍后重试。',
  'Cannot open before the native calendar': '活动开始时间不能早于原表排期。',
  'Cannot close after the native calendar': '活动结束时间不能晚于原表排期。',
  'Activity window is empty': '请检查活动的起止时间（结束须晚于开始）。',
  'Empty blessing tree window': '祈愿树结束时间须在开始时间之后。',
  'Plaza opening must precede closing': '海上舞台的结束时间须晚于开始时间。',
  'Choose one edition of the courtyard dialogue': '幽冥庭院的首期与复刻共用剧情，请仅勾选其中一期。',
  'Choose one photo competition at a time': '同一舞台排期只能安排一场摄影比赛。',
  'Choose one battle pass season at a time': '同一舞台排期只能选择一期通行证。',
  'Reward weights must be integer basis points totaling 10000': '奖励组概率合计须精确等于 100%。',
};

function inferTone(text) {
  if (!text) return 'info';
  if (/失败|错误|无效|不一致|拒绝|超限|401|403|500/.test(text)) return 'danger';
  if (/请|至少|冲突|其他操作者|注意|未保存/.test(text)) return 'warn';
  if (/已|成功|完成|恢复|开启|复制/.test(text)) return 'ok';
  return 'info';
}

let toastTimer = null;
export function notify(text, duration = 4200, tone = '') {
  if (text === VIEW_CLOSED || text === SESSION_CLOSED) return;
  const box = document.getElementById('toast');
  const span = document.getElementById('status');
  if (!box || !span) return;
  clearTimeout(toastTimer);
  span.textContent = text || '';
  box.dataset.tone = tone || inferTone(text);
  box.hidden = !text;
  if (text && duration > 0) {
    toastTimer = setTimeout(() => { box.hidden = true; }, duration);
  }
}

document.addEventListener('click', e => {
  if (e.target?.id === 'toast-close') {
    const box = document.getElementById('toast');
    if (box) box.hidden = true;
    clearTimeout(toastTimer);
  }
});

// Coalesce only concurrent reads within one view. Writes invalidate the map
// both before dispatch and on completion, including ambiguous network errors.
const inFlight = new Map();
export async function api(name, payload, options = {}) {
  const epoch = state.session;
  const operation = name.startsWith('/') ? name.match(/^\/admin\/v1\/operations\/([^?]+)/)?.[1] : name;
  const spec = operation && state.operations[operation];
  if (operation && (!spec || spec.availability === 'stopped' || operation === 'realm.stop')) throw Error(FRIENDLY_ERRORS.forbidden);
  const readOnly = options.method ? options.method === 'GET' : (spec ? spec.readOnly : payload === undefined);
  const method = readOnly ? 'GET' : 'POST';
  if (spec && readOnly !== spec.readOnly) throw Error(FRIENDLY_ERRORS.invalid_method);
  const workbenchRequest = spec || name.startsWith('/admin/v1/operators');
  if (workbenchRequest && state.lifecycle && state.lifecycle !== 'running' && operation !== 'realm.start') {
    throw Error(FRIENDLY_ERRORS.realm_not_running);
  }
  const owner = options.signal ?? (workbenchRequest ? viewSignal : undefined);
  owner?.throwIfAborted();
  const signal = readOnly ? owner : (options.timeoutMs ? AbortSignal.timeout(options.timeoutMs) : undefined);
  let path = name.startsWith('/') ? name : '/admin/v1/operations/' + name;

  if (readOnly && payload && typeof payload === 'object') {
    const q = new URLSearchParams();
    for (const [k, v] of Object.entries(payload)) {
      if (v !== undefined && v !== null && v !== '') {
        const propType = spec?.inputSchema?.properties?.[k]?.type;
        q.set(k, propType === 'string' ? String(v) : JSON.stringify(v));
      }
    }
    const qs = q.toString();
    if (qs) path += '?' + qs;
  }

  const headers = {};
  if (options.tag) headers['If-Match'] = options.tag;
  let body;
  if (!readOnly) {
    headers['Content-Type'] = 'application/json';
    body = typeof payload === 'string' ? payload : JSON.stringify(payload ?? {});
  }

  if (!readOnly) inFlight.clear();
  const key = readOnly && owner ? JSON.stringify([epoch, path, options.tag, !!options.snapshot]) : null;
  const pending = key && inFlight.get(key);
  if (pending && pending.owner === owner) {
    // Editors mutate their snapshots. No consumer may see another's edits.
    return structuredClone(await pending.promise);
  }
  const promise = request(path, {method, headers, body, signal}, epoch, owner, options.snapshot);
  if (key) inFlight.set(key, {owner, promise});
  try {
    return await promise;
  } finally {
    if (!readOnly) inFlight.clear();
    else if (key && inFlight.get(key)?.promise === promise) inFlight.delete(key);
  }

}

async function request(path, init, epoch, owner, snapshot) {
  const { method, signal } = init;
  let response, data;
  for (const delay of [0, 150, 400, 750]) {
    if (delay) await new Promise(r => setTimeout(r, delay));
    if (epoch !== state.session) throw Error(SESSION_CLOSED);
    signal?.throwIfAborted();
    try {
      response = await fetch(path, { ...init, credentials: 'same-origin', cache: 'no-store', redirect: 'error' });
      data = await response.json();
    } catch {
      if (epoch !== state.session) throw Error(SESSION_CLOSED);
      if (owner?.aborted && owner.reason?.name !== 'TimeoutError') throw Error(VIEW_CLOSED);
      throw Object.assign(Error(method === 'GET' ? '读取失败，请检查区服连接后重试。' : '未能确认提交结果，请刷新核对后再试。'),
        { network:true });
    }
    signal?.throwIfAborted();
    if (method !== 'GET' || data.error?.code !== 'state_busy') break;
  }
  if (epoch !== state.session) throw Error(SESSION_CLOSED);
  if (state.identity && state.lifecycle === 'running') {
    const phase = path.endsWith('/realm.status') ? data.result?.lifecycle :
      path.endsWith('/realm.telemetry') ? data.result?.status?.lifecycle : null;
    if ((phase && phase !== 'running') || data.error?.code === 'realm_not_running') {
      document.dispatchEvent(new Event('manager-check-lifecycle'));
    }
  }
  if (!response.ok || !data.ok) {
    if (response.status === 401 && state.identity) document.dispatchEvent(new Event('manager-session-ended'));
    if (response.status === 403 && state.identity) document.dispatchEvent(new Event('manager-permissions-changed'));
    if (owner?.aborted) throw Error(VIEW_CLOSED);
    const raw = data.error?.message;
    if (response.status === 412 || data.error?.code === 'config_changed') {
      throw Object.assign(Error('配置已被其他操作者修改，请点击「重新读取」后再试。'),
        { status:response.status, code:data.error?.code });
    }
    const message = FRIENDLY_ERRORS[data.error?.code] || FRIENDLY_ERRORS[raw] || raw || 'HTTP ' + response.status;
    throw Object.assign(new Error(message), { status: response.status, code: data.error?.code });
  }
  return snapshot ? { data: data.result, tag: response.headers.get('ETag') } : data.result;
}

export function h(tag, attrs, ...children) {
  const node = document.createElement(tag);
  if (attrs) {
    if (typeof attrs === 'string') {
      node.className = attrs;
    } else {
      for (const [k, v] of Object.entries(attrs)) {
        if (v === undefined || v === null || v === false) continue;
        if (k === 'class') node.className = v;
        else if (k === 'dataset') Object.assign(node.dataset, v);
        else if (k.startsWith('on') && typeof v === 'function') node.addEventListener(k.slice(2).toLowerCase(), v);
        else if (k === 'checked' || k === 'disabled' || k === 'readOnly' || k === 'required' || k === 'hidden') node[k] = Boolean(v);
        else if (k === 'value') node.value = String(v);
        else if (v === true) node.setAttribute(k, '');
        else node.setAttribute(k, String(v));
      }
    }
  }
  for (const child of children.flat()) {
    if (child === undefined || child === null || child === false) continue;
    node.append(child instanceof Node ? child : document.createTextNode(String(child)));
  }
  return node;
}

const SVG_NS = 'http://www.w3.org/2000/svg';
export function svgIcon(paths, size = 15, cls = '') {
  const svg = document.createElementNS(SVG_NS, 'svg');
  svg.setAttribute('viewBox', '0 0 16 16');
  svg.setAttribute('width', String(size));
  svg.setAttribute('height', String(size));
  svg.setAttribute('fill', 'none');
  svg.setAttribute('stroke', 'currentColor');
  svg.setAttribute('stroke-width', '1.5');
  svg.setAttribute('stroke-linecap', 'round');
  svg.setAttribute('stroke-linejoin', 'round');
  svg.setAttribute('aria-hidden', 'true');
  if (cls) svg.setAttribute('class', cls);
  for (const d of (Array.isArray(paths) ? paths : [paths])) {
    const p = document.createElementNS(SVG_NS, 'path');
    p.setAttribute('d', d);
    svg.appendChild(p);
  }
  return svg;
}

const numberFormat = new Intl.NumberFormat('zh-CN');
const timestamp = new Intl.DateTimeFormat('zh-CN', {
  timeZone: 'Asia/Shanghai', dateStyle: 'short', timeStyle: 'medium', hour12: false,
});
const shortDate = new Intl.DateTimeFormat('zh-CN', {
  timeZone: 'Asia/Shanghai', month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit', hour12: false,
});
export const fmtNum = v => (v === undefined || v === null ? '—' : numberFormat.format(Number(v)));

export function fmtBytes(bytes) {
  if (!bytes || bytes <= 0) return '0 B';
  if (bytes < 1024) return bytes + ' B';
  if (bytes < 1048576) return (bytes / 1024).toFixed(1) + ' KiB';
  return (bytes / 1048576).toFixed(2) + ' MiB';
}

export function fmtDuration(sec) {
  if (sec === undefined || sec === null) return '—';
  const s = Math.max(0, Math.floor(sec));
  if (s < 60) return s + 's';
  const m = Math.floor(s / 60), hr = Math.floor(m / 60), d = Math.floor(hr / 24);
  if (d > 0) return `${d}d ${hr % 24}h`;
  if (hr > 0) return `${hr}h ${m % 60}m`;
  return `${m}m ${s % 60}s`;
}

export function fmtTime(val) {
  if (!val) return '—';
  if (typeof val === 'number') {
    if (val <= 1700000000) return '首次建角前';
    const ms = val < 1e11 ? val * 1000 : val;
    return timestamp.format(ms);
  }
  return String(val);
}

export function fmtShortDate(val) {
  if (!val) return '—';
  if (typeof val === 'number') {
    if (val <= 1700000000) return '未进图';
    const ms = val < 1e11 ? val * 1000 : val;
    return shortDate.format(ms);
  }
  return String(val).slice(0, 16);
}

export function fmtPlayerActivity(player) {
  if (player.last_active_time) return fmtShortDate(player.last_active_time);
  return player.uid ? '暂无记录' : '未进图';
}

export function beijingOffsetWindow(days) {
  const now = new Date(Date.now() + 8 * 3600 * 1000);
  const end = new Date(now.getTime() + days * 86400 * 1000);
  const iso = d => d.toISOString().slice(0, 19).replace('T', ' ');
  return [iso(now), iso(end)];
}

export async function copyText(text, label = '已复制到剪贴板') {
  try {
    await navigator.clipboard.writeText(String(text));
    notify(label, 2200, 'ok');
  } catch {
    notify('复制失败，请手动选中复制', 3000, 'warn');
  }
}

export const LIFECYCLE_LABELS = {
  running: '运行中',
  stopping: '正在停服',
  standby: '已停服，等待开服',
  starting: '正在开服',
  start_failed: '开服失败',
  stopped: '已停服',
  busy: '维护占用',
  uninitialized: '未初始化',
  stale: '异常退出',
};
