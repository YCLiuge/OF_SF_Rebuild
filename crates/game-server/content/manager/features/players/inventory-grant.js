import { api, h, notify } from '../../api.js';
import { rewardPicker } from '../../reward_picker.js';

export async function confirmInventoryGrant(acct, items) {
  const target = [`账号「${acct.username}」`, acct.nickname, acct.uid && `UID ${acct.uid}`].filter(Boolean).join(' · ');
  const list = items.map(({ item, quantity }) => `物品 #${item} × ${quantity}`).join('\n');
  if (!window.confirm(`确认直接发放到以下玩家的背包？\n${target}\n\n${list}`)) return null;
  return api('accounts.items.mutate', { account_ref: acct.account_ref, action: 'grant', items });
}

export function inventoryGrant(acct, reloadDetail, onRefreshList) {
  const picker = rewardPicker('inventory', () => {}, {
    title: '图鉴检索 · 直接发放到背包',
    basketLabel: '待直发物品清单',
    emptyText: '从上方勾选要直接塞入该角色背包的物品（支持货币、材料、武器、护甲、映像、时装、宠物、家具等）。',
    ariaLabel: '检索直发物品名称或编号',
  });
  const grantBtn = h('button', {
    type: 'button', class: 'solid-btn full',
    onClick: async () => {
      if (grantBtn.disabled || !picker.reportValidity()) return;
      const items = picker.values();
      if (!items.length) {
        notify('请先从图鉴勾选至少 1 种要发放的物品。');
        return;
      }
      picker.host.inert = grantBtn.disabled = true;
      try {
        const res = await confirmInventoryGrant(acct, items);
        if (!res) return;
        picker.clear();
        notify(
          res.delivered_live
            ? `已成功发放 ${items.length} 种物品，在线玩家背包已实时同步到账！`
            : `已成功向「${acct.nickname || acct.username}」背包发放 ${items.length} 种物品。`,
          3200,
          'ok'
        );
        await reloadDetail(true);
        onRefreshList();
      } catch (err) {
        notify(err.message);
      } finally {
        picker.host.inert = grantBtn.disabled = false;
      }
    },
  }, '立即发放到角色背包');

  picker.host.append(
    h('div', 'panel-foot',
      h('span', 'muted-note', acct.is_online ? '玩家当前在线：发放将通过 PackNotice 实时推送到客户端，无需踢下线' : '玩家当前离线：物品将直接写入角色背包存档'),
      grantBtn
    )
  );
  return picker.host;
}
