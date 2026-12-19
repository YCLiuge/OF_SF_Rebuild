import { h, notify } from '../../api.js';
import { can, btn, dialog, identity, select, time } from './common.js';

const names = { mute:'禁言', ban:'封禁', unmute:'解除禁言', unban:'解除封禁', kick:'踢下线' };
const effect = {
  mute:'限制玩家发送聊天消息，账号仍可登录。', ban:'玩家将被断开连接，封禁期间无法登录。',
  unmute:'恢复该账号的发言权限。', unban:'允许该账号重新登录。', kick:'仅断开本次连接，玩家可以重新登录。',
};
const status = { mute:'muted', ban:'banned' };
const maxDuration = 315360000;

export function restrictionTags(player, details=false) {
  return Object.keys(status).filter(k => player[status[k]]).map(k => {
    const expiry = player[k + '_expires_at'];
    const title = expiry == null ? '长期' + names[k] : names[k] + '至 ' + time(expiry) + '（北京）';
    return h('span', { class:'tag ' + (k === 'ban' ? 'danger' : 'warn'), title }, details ? title : names[k] + '中');
  });
}

function duration(kind) {
  const options = select('执行时长', {
    600:'10 分钟', 3600:'1 小时', 86400:'1 天', 604800:'7 天', 2592000:'30 天',
    custom:'自定义时长', date:'指定截止时间', forever:'长期，直至手动解除',
  });
  options.value = kind === 'ban' ? '86400' : '600';
  const quantity = h('input', { type:'number', min:1, step:1, value:1, 'aria-label':'时长数值' });
  const unit = select('时长单位', { 1:'秒', 60:'分钟', 3600:'小时', 86400:'天' });
  unit.value = '3600';
  const until = h('input', { type:'datetime-local', name:'expires_at', step:1, 'aria-label':'截止时间（北京）' });
  const agree = h('input', { type:'checkbox' });
  const custom = h('div', 'duty-custom', quantity, unit);
  const deadline = h('label', 'duty-field', '截止时间（北京）', until);
  const confirm = h('label', 'check-line duty-confirm', agree, '我确认长期' + names[kind] + '，直至手动解除');
  const estimate = h('small', 'muted-note');
  function read() {
    if (options.value === 'forever') {
      if (!agree.checked) throw Error('请确认长期' + names[kind] + '。');
      return {};
    }
    if (options.value === 'date') {
      const seconds = Date.parse(until.value + '+08:00') / 1000;
      if (!Number.isSafeInteger(seconds) || seconds <= Date.now() / 1000) throw Error('截止时间须晚于当前北京时间。');
      return { expires_at:seconds };
    }
    const value = options.value === 'custom' ? Number(quantity.value) : Number(options.value);
    const seconds = options.value === 'custom' ? value * Number(unit.value) : value;
    if (!Number.isSafeInteger(value) || seconds < 1 || seconds > maxDuration) throw Error('请输入正整数，时长应在 1 秒至 3650 天之间。');
    return { duration_seconds:seconds };
  }
  function update() {
    quantity.disabled = custom.hidden = options.value !== 'custom';
    until.disabled = deadline.hidden = options.value !== 'date';
    agree.disabled = confirm.hidden = options.value !== 'forever';
    agree.required = !agree.disabled;
    until.required = !until.disabled;
    quantity.required = !quantity.disabled;
    if (confirm.hidden) agree.checked = false;
    estimate.hidden = !deadline.hidden || !confirm.hidden;
    if (!estimate.hidden) {
      try { estimate.textContent = '预计 ' + time(Date.now() / 1000 + read().duration_seconds) + ' 解除（北京）'; }
      catch (error) { estimate.textContent = error.message; }
    }
  }
  const node = h('div', 'duty-stack', h('label', 'duty-field', '执行时长', options), custom, deadline, confirm, estimate);
  node.addEventListener('input', update);
  update();
  return { node, read };
}

export function restrictionDialog(ctx, kind, player, done) {
  const op = 'accounts.' + kind;
  if (!can(op) || ctx.signal.aborted) return;
  const label = names[kind];
  const reference = player?.account_ref ? null : h('input', { required:true, name:'account_ref', maxlength:64, autocomplete:'off' });
  const target = reference
    ? h('label', 'duty-field', '玩家账号引用', reference, h('small', 'muted-note', '从玩家详情或查询结果中复制账号引用，请勿填写昵称或 UID。'))
    : h('div', 'duty-target', identity(player), ...restrictionTags(player));
  const reason = kind in status && h('textarea', {
    name:'reason', required:true, rows:3, maxlength:300, placeholder:'说明事实与依据，最多 300 字',
  });
  const schedule = reason && duration(kind);
  const old = kind.startsWith('un') ? kind.slice(2) : '';
  const feedback = h('p', { role:'alert', class:'alert-banner danger', hidden:true });
  const submit = h('button', { type:'submit', class:old ? 'solid-btn' : 'danger-btn' }, '确认' + label);
  const form = h('form', null,
    h('div', 'panel-body duty-stack', target, h('p', 'muted-note', effect[kind]),
      old && player?.reason && h('p', 'duty-reason', '原处置原因　' + player.reason),
      schedule?.node, reason && h('label', 'duty-field', label + '原因', reason), feedback),
    h('footer', 'panel-foot', btn('取消', () => box.close()), submit));
  const box = dialog(ctx.signal, label + '玩家', form);
  form.onsubmit = async event => {
    event.preventDefault();
    if (box.inert || ctx.signal.aborted) return;
    let message;
    try {
      const account_ref = player?.account_ref || reference.value.trim();
      if (!account_ref) throw Error('请填写玩家账号引用。');
      const payload = { account_ref };
      if (reason) {
        if (!reason.value.trim()) throw Error('请填写' + label + '原因。');
        payload.reason = reason.value.trim();
        Object.assign(payload, schedule.read());
      }
      if (old && player?.[old + '_revision'] != null) payload.revision = player[old + '_revision'];
      if (reference && !window.confirm('确认对账号引用「' + account_ref + '」执行' + label + '？')) return;
      box.inert = true;
      const result = await ctx.api(op, payload);
      if (ctx.signal.aborted) return;
      const name = player?.nickname || player?.username || result.username || '目标玩家';
      message = '「' + name + '」' + (kind === 'kick' && !result.kicked ? '当前不在线' :
        result.changed === false ? '的状态未变' : '已' + label);
    } catch (error) {
      feedback.hidden = false;
      feedback.textContent = error.message;
      if (old && [404,409,412].includes(error.status)) {
        submit.disabled = true;
        feedback.append(btn('关闭并刷新', () => { box.close(); done?.(); }));
      }
      return;
    } finally { box.inert = false; }
    box.close();
    notify(message, 3600, 'ok');
    done?.(message);
  };
}

// Online rows expose only public identities. Resolve exactly one UID on demand.
export function playerActions(ctx, player, done, { kick=false, size='xs' } = {}) {
  if (!player.account_ref && !(player.uid && can('accounts.find'))) return [];
  const choices = ['mute','ban'].map(k => player[status[k]] ? 'un' + k : k);
  if (kick) choices.push('kick');
  const buttons = choices.filter(k => can('accounts.' + k)).map(kind => btn(names[kind], async event => {
    const clicked = event.currentTarget;
    let target = player;
    if (!player.account_ref) {
      buttons.forEach(b => { b.disabled = true; });
      try {
        const { accounts } = await ctx.api('accounts.find', { field:'uid', value:String(player.uid) });
        if (accounts.length !== 1 || String(accounts[0].uid) !== String(player.uid) || !accounts[0].account_ref)
          throw Error('无法核实该玩家的账号，请刷新名单。');
        target = accounts[0];
        if (target[status[kind]]) {
          const release = 'un' + kind;
          // Resolving an online UID may reveal an active restriction. Never
          // turn a click on an apply button into the opposite operation.
          if (can('accounts.' + release)) {
            clicked.replaceWith(btn(names[release], () => restrictionDialog(ctx, release, target, done), 'ghost-btn ' + size));
          }
          notify('该玩家已被' + names[kind] + '，本次未作更改。', 4200, 'warn');
          return;
        }
      } catch (error) { notify(error.message); return; }
      finally { buttons.forEach(b => { b.disabled = false; }); }
    }
    restrictionDialog(ctx, kind, target, done);
  }, 'ghost-btn ' + size));
  return buttons;
}
