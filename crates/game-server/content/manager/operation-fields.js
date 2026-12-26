// Labels are presentation data. Requests retain the server manifest's field names and types.
import { h } from './api.js';
import { RULE_LABELS } from './features/settings/rule-labels.js';



export const fieldLabels = {
  rules:'异常检测规则', chat:'聊天限速与重复消息限制',
  duration_seconds:'持续时长（秒）', state:'处理状态', note:'判决说明',
  halloween:'万圣节布景',
  ...RULE_LABELS,
  expected_revision:'当前设置版本', bytes_per_second:'每秒字节数', parallel:'并发下载数',
  account_ref: '玩家账号引用', username: '登录账号', nickname: '角色昵称', confirm_username: '再次输入登录账号',
  expires_at: '到期时间（北京时间）', reason: '原因', limit: '返回条数', field: '查找方式', value: '查找内容',
  action: '背包操作', count: '持有数量', instance_id: '装备实例编号', item_id: '物品编号', items: '物品清单',
  offset: '跳过条数', query: '搜索内容', level: '角色等级', world_level: '世界等级', new_password: '新密码',
  password_version: '当前密码版本', trees: '祈愿树排期', code: '兑换码', kind: '兑换类型', quota: '可领取次数',
  per_player_limit: '每角色领取上限', update_limit: '仅调整每角色上限', update_settings: '修改已签发兑换码',
  bulk: '读取全部匹配物品',
  rewards: '奖励清单', include_names: '显示物品名称', after: '上一页末尾的兑换码', events: '活动排期',
  mode: '运行模式', start: '开始时间（北京时间）', minutes: '时长（分钟）', windows: '每日放映时段',
  pools: '卡池清单', id: '记录编号', uid: '玩家 UID', before: '早于记录编号', body: '正文', days: '有效天数',
  request_id: '投递批次编号', scope: '收件范围', sender: '发件人', title: '标题', enabled: '启用状态',
  revision: '当前配置修订号', images: '公告配图', activities: '活动编号清单', arcade: '街机编号',
  closes_at: '结束时间（北京时间）', opens_at: '开始时间（北京时间）', theme: '广场主题编号',
  file: '服务端文件名', notes: '更新说明', sha256: '文件摘要（SHA-256）', version: '版本号',
  sequence: '查询发布序号', base_sequence: '当前发布序号', size: '文件大小（字节）',
  data: '分块内容（Base64）', files: '发布文件清单',
  resolved: '处理状态', release: '资源版本', channel: '发放渠道', group: '物品分组', archive: '备份文件',
  operation_id: '操作流水号', message: '横幅内容', scheduled_for: '发送时间（北京时间）',
};
const choices = {
  open:'待处理', resolved:'已确认', dismissed:'已忽略', all:'全部',
  status:'读取状态', set:'保存设置', chunk:'上传分块', publish:'发布更新',
  username: '登录账号', nickname: '角色昵称', uid: '玩家 UID', grant: '发放物品', set_count: '设置持有数量',
  remove_item: '移除物品', remove_instance: '移除装备实例', redemption: '普通兑换码', inherit: '继承码',
  calendar: '按活动日历', permanent: '常驻开放', daily: '每日定时', disabled: '关闭', auto: '自动',
  account: '指定玩家', existing: '当前已有玩家', ongoing: '包含后续加入的玩家', channel: '按频道', realm: '全服共享',
  mail: '邮件', codes: '兑换码', true: '是', false: '否',
};
export function fieldLabel(name, key) {
  if (name === 'codes.list' && key === 'status') return '兑换码状态';
  if (name === 'mod.publish' && key === 'action') return '发布操作';
  if (name === 'mod.publish' && key === 'offset') return '分块起点（字节）';
  if (name === 'delivery.manage' && key === 'action') return '操作';
  if (name === 'sakura.manage' && key === 'id') return '游戏线路编号';
  if (name === 'sakura.manage' && key === 'note') return 'Sakura 线路备注';
  if (name === 'sakura.manage' && key === 'maintenance') return '维护标记';
  if (name === 'release.withdraw' && key === 'version') return '要撤回的当前版本号';
  if (name === 'photos.withdraw' && key === 'code') return '照片分享码';
  if (name === 'capacity.set' && key === 'limit') return '同时连接上限';
  if (name === 'accounts.ban' && key === 'expires_at') return '解封时间（北京时间）';
  if (name === 'accounts.mute' && key === 'expires_at') return '解除禁言时间（北京时间）';
  if (name.startsWith('incidents.') && key === 'id') return '告警编号';
  return fieldLabels[key] || key;
}
const hints = {
  account_ref: '从玩家名录或查找玩家的结果中取得。', operation_id: '自动生成，重试时沿用此编号。',
  request_id: '自动生成，重试时沿用同一批次。', images:'输入服务器上的本地文件路径数组，最多 4 张。',
  rewards: '使用物品编号和数量，例如 [{"item":101,"quantity":1}]。',
};
export function field(name, key, spec, required, initial) {
  // The raw API still accepts {} for older clients. Always pin a target here.
  if (name === 'release.withdraw' && key === 'version') required = true;
  const types = [spec.type].flat();
  const temporal = ['expires_at', 'scheduled_for', 'opens_at', 'closes_at'].includes(key);
  let input;
  if (spec.enum || types.includes('boolean')) {
    input = h('select', null, h('option', { value: '' }, '请选择'),
      ...(spec.enum || [true, false]).map(v => h('option', { value: String(v) }, choices[v] || String(v))));
  } else if (types.includes('array') || types.includes('object')) {
    input = h('textarea', { rows: 3, placeholder: types.includes('array') ? '[ … ]' : '{ … }' });
  } else if (temporal) {
    input = h('input', { type: 'datetime-local', step: 1, dataset: { clock: types.includes('integer') ? 'epoch' : 'beijing' } });
  } else if (['body', 'reason', 'notes', 'message'].includes(key)) {
    input = h('textarea', { rows: 2, maxlength: spec.maxLength });
  } else {
    input = h('input', {
      type: spec.format === 'password' ? 'password' : key === 'start' ? 'time' : 'text',
      inputmode: types.includes('integer') ? 'numeric' : undefined, autocomplete: 'off', maxlength: spec.maxLength
    });
  }
  input.name = key; input.required = required;
  if (initial != null) input.value = String(initial);
  const hint = ['accounts.ban','accounts.mute'].includes(name) && key === 'expires_at' ?
    '时长与截止时间只能选一项。两项都留空时，需确认长期执行。' : hints[key];
  return h('label', { class: 'op-field', dataset: { wide: String(input.tagName === 'TEXTAREA') } },
    h('span', null, fieldLabel(name, key), required ? h('span', { class: 'required-mark', 'aria-hidden': 'true' }, ' *') : null),
    input, hint ? h('small', 'muted-note', hint) : null);
}
export function fieldWire(input, spec) {
  let value = input.value;
  if (input.dataset.clock) {
    if (value.length === 16) value += ':00';
    value = input.dataset.clock === 'epoch' ? String(Date.parse(value + '+08:00') / 1000) : value.replace('T', ' ');
  }
  const isString = [spec.type].flat().includes('string');
  const wire = isString ? JSON.stringify(value) : value.trim();
  // Validate structure without converting 64-bit integer text through JS Number.
  const parsed = JSON.parse(wire);
  if (spec.type === 'integer' && (!/^-?\d+$/.test(wire) || parsed < spec.minimum || parsed > spec.maximum)) throw Error();
  if (spec.type === 'array' && (!Array.isArray(parsed) || parsed.length > spec.maxItems)) throw Error();
  if (spec.type === 'object' && (parsed === null || Array.isArray(parsed) || typeof parsed !== 'object')) throw Error();
  return { wire, query: isString ? value : wire };
}
