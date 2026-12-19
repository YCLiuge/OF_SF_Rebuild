import { api, state, h, fmtNum, notify } from '../../api.js';
import { buildResetDrawer } from './password.js';

export function renderProfile(content, acct, applySnapshot, reloadDetail, onRefreshList) {
  const canUpdate = Boolean(state.operations['accounts.profile.update']);
  const nickInput = h('input', {
    type: 'text', value: acct.nickname || '', maxlength: '16', disabled: !canUpdate,
    placeholder: '1–16 个可见字符（全服唯一）', 'aria-label': '修改角色昵称',
  });
  const levelInput = h('input', {
    type: 'number', min: '1', max: '100', step: '1',
    value: String(acct.level ?? 10), disabled: !canUpdate || !acct.has_character,
    'aria-label': '修改角色等级',
  });
  const wlevelInput = h('input', {
    type: 'number', min: '0', max: '5', step: '1',
    value: String(acct.world_level ?? 0), disabled: !canUpdate || !acct.has_character,
    'aria-label': '修改世界等级',
  });
  const saveProfileBtn = h('button', { type: 'submit', class: 'solid-btn sm' }, '保存角色资料');
  const profileForm = h('form', 'panel',
    h('div', 'panel-head',
      h('h3', null, canUpdate ? '角色基础资料修改' : '角色基础资料'),
      canUpdate && h('span', 'muted-note', acct.is_online ? '保存资料时若角色在线，将自动安全下线以避免存档覆盖' : '修改立即写入账号与角色数据库')
    ),
    h('div', 'panel-body',
      h('div', 'field-grid',
        h('label', 'field', h('span', null, '角色昵称（全服查重）'), nickInput),
        h('label', 'field', h('span', null, '队长等级 (1–100)'), levelInput),
        h('label', 'field', h('span', null, '世界等级 (0–5)'), wlevelInput),
        h('div', 'field',
          h('span', null, '个性签名 / 获赞'),
          h('p', 'muted-note', `签名：${acct.sign || '（未填写）'} · 家园获赞：${fmtNum(acct.garden_likes)}`)
        )
      )
    ),
    h('div', 'panel-foot',
      h('span', 'muted-note mono', `内部角色 ID：${acct.player_id_text ?? acct.player_id ?? '未生成'} · 密码代数：v${acct.password_version}`),
      canUpdate && saveProfileBtn
    )
  );
  profileForm.onsubmit = async e => {
    e.preventDefault();
    if (!canUpdate || saveProfileBtn.disabled) return;
    const payload = { account_ref: acct.account_ref };
    const trimmedNick = nickInput.value.trim();
    if (trimmedNick && trimmedNick !== (acct.nickname || '')) payload.nickname = trimmedNick;
    if (acct.has_character) {
      const lv = Math.trunc(Number(levelInput.value));
      const wl = Math.trunc(Number(wlevelInput.value));
      if (lv !== acct.level) payload.level = lv;
      if (wl !== acct.world_level) payload.world_level = wl;
    }
    if (Object.keys(payload).length < 2) {
      notify('资料未发生变更。');
      return;
    }
    saveProfileBtn.disabled = true;
    try {
      const updated = await api('accounts.profile.update', payload);
      notify(updated.kicked_online ? '角色资料已保存（在线会话已安全断开以同步）' : '角色资料已保存', 2800, 'ok');
      applySnapshot(updated);
      onRefreshList();
    } catch (err) {
      notify(err.message);
    } finally {
      saveProfileBtn.disabled = false;
    }
  };

  content.append(profileForm);
  if (!state.operations['accounts.reset']) return;
  const inlineReset = buildResetDrawer(acct, async ok => {
    if (ok) {
      await reloadDetail(true);
      onRefreshList();
    }
  }, false);
  content.append(h('div', { style: 'margin-top:14px' }, inlineReset));
}

export function renderDeletion(content, acct, ctx, onRefreshList, onClose) {
  const confirmInput = h('input', {
    type: 'text', id: 'confirm-delete-username', class: 'mono',
    autocomplete: 'off', spellcheck: 'false',
    placeholder: `请完整输入登录账号 ${acct.username} 以确认删号`,
    'aria-label': '输入登录账号确认删号',
  });
  const delBtn = h('button', {
    type: 'button', class: 'danger-btn', disabled: true,
    onClick: async () => {
      if (!window.confirm(`最后确认：永久删除账号「${acct.username}」及其名下角色「${acct.nickname || '未建角'}」的全部存档数据？此操作不可恢复！`)) return;
      delBtn.disabled = true;
      try {
        const res = await api('accounts.delete', {
          username: acct.username,
          account_ref: acct.account_ref,
          confirm_username: confirmInput.value.trim(),
        });
        notify(
          `已永久删除账号「${res.username}」${res.uid ? `（原 UID ${res.uid}）` : ''}，账号名与角色名均已释放。`,
          4000,
          'ok'
        );
        onClose();
        onRefreshList();
        ctx.refreshTelemetrySilent?.();
      } catch (err) {
        notify(err.message);
        delBtn.disabled = false;
      }
    },
  }, '确认永久删除该账号与角色');

  confirmInput.oninput = () => {
    delBtn.disabled = confirmInput.value.trim().toLowerCase() !== acct.username.toLowerCase();
  };

  content.append(
    h('div', 'danger-zone',
      h('h3', null, `危险操作：永久注销并清理账号「${acct.username}」`),
      h('ul', null,
        h('li', null, '若该玩家当前在线，系统将先强制断开其游戏连接并拦截断线位姿回写。'),
        h('li', null, '将原子清理账号库（登录凭据、未消费登录票、重连令牌、邮件投递映射）与游戏库（角色属性、背包物品、装备/宠物实例、探索员、任务成就、家园、好友关系与照片墙作品）。'),
        h('li', null, '删除完成后，原登录账号与原角色昵称立即释放，可供重新注册；操作记录将写入安全审计流水。')
      ),
      h('label', 'field',
        h('span', null, `二次确认：请输入目标登录账号「${acct.username}」`),
        confirmInput
      ),
      h('div', 'row-actions', delBtn)
    )
  );
}
