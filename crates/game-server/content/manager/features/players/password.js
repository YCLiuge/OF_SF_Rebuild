import { api, h, notify } from '../../api.js';

export function buildResetDrawer(row, onDone, autofocus = true) {
  const pw1 = h('input', { type: 'password', id: 'new_password', autocomplete: 'new-password', placeholder: '输入 8–128 位新密码', required: true });
  const pw2 = h('input', { type: 'password', id: 'confirm-password', autocomplete: 'new-password', placeholder: '再次输入新密码确认', required: true });
  const showToggle = h('button', {
    type: 'button', class: 'ghost-btn xs',
    onClick: () => {
      const show = pw1.type === 'password';
      pw1.type = pw2.type = show ? 'text' : 'password';
      showToggle.textContent = show ? '隐藏密码' : '显示密码';
    },
  }, '显示密码');
  const submitBtn = h('button', { type: 'submit', class: 'solid-btn sm' }, '确认重置密码');
  const cancelBtn = h('button', {
    type: 'button', class: 'ghost-btn sm',
    onClick: () => {
      pw1.value = pw2.value = '';
      onDone(false);
    },
  }, '取消');

  const form = h('form', 'drawer',
    h('div', 'toolbar',
      h('strong', null, `重置账号密码：${row.username}`),
      h('span', 'tag mono', row.uid ? `UID ${row.uid}` : '未建角色'),
      row.nickname && h('span', 'tag', row.nickname),
      h('span', 'muted-note', '重置后该账号所有未消费登录票与断线重连令牌立即失效。')
    ),
    h('div', 'field-grid',
      h('label', 'field', h('span', null, '新密码 *', showToggle), pw1),
      h('label', 'field', h('span', null, '确认新密码 *'), pw2)
    ),
    h('div', 'preset-chips', submitBtn, cancelBtn)
  );

  form.onsubmit = async e => {
    e.preventDefault();
    if (submitBtn.disabled) return;
    const v1 = pw1.value, v2 = pw2.value;
    if ([...v1].length < 8 || [...v1].length > 128) {
      notify('新密码长度须为 8 至 128 个字符。');
      return;
    }
    if (v1 !== v2) {
      notify('两次输入的新密码不一致。');
      return;
    }
    submitBtn.disabled = true;
    try {
      await api('accounts.reset', {
        username: row.username,
        account_ref: row.account_ref,
        password_version: row.password_version,
        new_password: v1,
      });
      pw1.value = '';
      pw2.value = '';
      notify(`已重置「${row.username}」的登录密码，玩家需使用新密码重新登录。`, 3200, 'ok');
      onDone(true);
    } catch (err) {
      notify(err.message);
      submitBtn.disabled = false;
    }
  };
  if (autofocus) requestAnimationFrame(() => { if (pw1.isConnected) pw1.focus(); });
  return form;
}
