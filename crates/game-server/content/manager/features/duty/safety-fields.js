import { h } from '../../api.js';
import { select } from './common.js';

const names = {
  actions:'动作请求', movement:'移动请求', requests:'游戏请求', skills:'技能请求',
  fireworks:'烟花请求', chat_speed:'聊天频率', mod:'Mod 请求', login:'登录', logout:'登出', chat_repeat:'重复发言',
};
const chatFields = [
  ['nearby_ms','附近发言间隔','毫秒',100,60000,1000],
  ['world_ms','世界发言间隔','毫秒',100,60000,3000],
  ['private_ms','私聊发言间隔','毫秒',100,60000,1000],
  ['repeat_max','重复消息上限','次',1,10,2],
  ['repeat_seconds','重复统计时长','秒',5,600,90],
];

function numeric(label, value, min, max, editable) {
  return h('input', { type:'number', value, min, max, step:1, inputmode:'numeric',
    'aria-label':label, required:true, disabled:!editable });
}
function valid(input, min, max) {
  const ok = /^\d+$/.test(input.value) && Number(input.value) >= min && Number(input.value) <= max;
  input.setAttribute('aria-invalid', String(!ok));
  return ok;
}
function describe({ category, warn, kick }) {
  if (!warn) return '停用检测';
  const outcome = category === 'login' ? '拒绝新登录' : '断线';
  return '告警 ' + warn + ' 次' + (kick ? '，' + outcome + ' ' + kick + ' 次' : '，不断线');
}

export function ruleField(rule, editable) {
  const { category, warn, kick, can_kick, min_warn, min_kick, max, default_warn, default_kick } = rule;
  const name = names[category] || category;
  const modes = { warn:'仅告警', ...(can_kick && { kick:category === 'login' ? '持续超限时拒绝新登录' : '告警并在持续超限时断线' }), off:'停用检测' };
  const mode = select(name + '处理方式', modes);
  mode.disabled = !editable;
  const hint = h('span', 'safety-hint');
  const warning = numeric(name + '告警次数', 0, min_warn, max, editable);
  const limit = numeric(name + '断线次数', 0, min_kick, max, editable);
  const warnField = h('label', 'safety-limit', h('span',null,'告警次数'), warning);
  const kickField = h('label', 'safety-limit', h('span',null,'断线次数'), limit);
  const cell = (field, text) => h('div', 'safety-slot', field, h('span', 'muted-note', text));
  const node = h('div', { class:'safety-row', dataset:{ category } },
    h('div', 'safety-type', h('strong', null, name), h('small', 'muted-note', '每 ' + rule.window_ms/1000 + ' 秒')),
    mode, cell(warnField, '已停用'), cell(kickField, can_kick ? '不断线' : '仅支持告警'),
    h('small','safety-default',describe({category,warn:default_warn,kick:default_kick})), hint);
  function set(w, k) {
    mode.value = !w ? 'off' : k ? 'kick' : 'warn';
    warning.value = w || default_warn || min_warn;
    limit.value = k || default_kick || Math.max(min_kick, Number(warning.value) + 1);
    warning.setAttribute('aria-invalid','false');
    limit.setAttribute('aria-invalid','false');
  }
  function read() {
    const off = mode.value === 'off', stop = mode.value === 'kick';
    warnField.hidden = off;
    kickField.hidden = !stop;
    warning.disabled = off || !editable;
    limit.disabled = !stop || !editable;
    node.dataset.mode = mode.value;
    const w = off ? 0 : Number(warning.value), k = stop ? Number(limit.value) : 0;
    const warningOk = off || valid(warning, min_warn, max);
    const lower = Math.max(min_kick, warningOk ? w + 1 : min_kick);
    limit.min = lower;
    const kickOk = !stop || (can_kick && valid(limit, lower, max));
    let error = '';
    if (!warningOk) error = '告警次数应为 ' + min_warn + ' 至 ' + max + ' 的整数。';
    else if (!kickOk) error = lower > max ? '请降低告警次数或选择仅告警。'
      : '断线次数要高于告警次数，请填写 ' + lower + ' 至 ' + max + ' 的整数。';
    hint.textContent = error;
    hint.hidden = !error;
    const payload = { category, warn:w, kick:k };
    const change = error || warn !== w || kick !== k;
    node.classList.toggle('edited', !!change);
    return { payload, invalid:error && (warningOk ? limit : warning),
      diff:change ? [name, describe(rule), describe(payload)] : null };
  }
  set(warn, kick);
  return { node, read, restore:() => set(default_warn, default_kick) };
}

export function chatFieldsFor(chat, editable) {
  return chatFields.map(([key, label, unit, min, max, recommended]) => {
    const input = numeric(label, chat[key], min, max, editable);
    input.name = key;
    const hint = h('small', 'muted-note', '推荐 ' + recommended + ' ' + unit);
    const node = h('label', 'safety-chat-field', h('span',null,label),
      h('span', 'safety-unit', input, h('span',null,unit)), hint);
    function read() {
      const ok = valid(input,min,max), value = Number(input.value);
      const change = !ok || chat[key] !== value;
      node.classList.toggle('edited', change);
      hint.textContent = ok ? '推荐 ' + recommended + ' ' + unit : '请输入 ' + min + ' 至 ' + max + ' 的整数';
      hint.classList.toggle('safety-hint', !ok);
      return { payload:[key,value], invalid:!ok && input, diff:change ? [label, chat[key] + ' ' + unit, value + ' ' + unit] : null };
    }
    return { node, read, restore:() => { input.value = recommended; } };
  });
}
