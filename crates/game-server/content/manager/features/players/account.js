import { api, state, h, fmtPlayerActivity, copyText, notify } from '../../api.js';
import { createInventoryView } from './inventory.js';
import { renderProfile, renderDeletion } from './profile.js';
import { playerActions, restrictionTags } from '../duty/restrictions.js';

export function buildAccountManager(ctx, accountRef, onRefreshList, onClose) {
  const wrap = h('section', 'panel acct-workbench',
    h('div', 'panel-body', h('p', 'muted-note', '正在加载账号与背包档案…'))
  );
  let subTab = 'inventory';
  const renderInventory = createInventoryView();
  let revision = 0;
  let snapshot;
  async function reloadDetail(preserveTab = true) {
    const request = ++revision;
    try {
      const result = await ctx.api('accounts.detail', { account_ref: accountRef });
      if (request !== revision || ctx.signal.aborted) return;
      snapshot = result;
      if (!preserveTab && !snapshot.account.has_character) {
        subTab = 'profile';
      }
      draw();
    } catch (err) {
      if (request !== revision || ctx.signal.aborted) return;
      wrap.replaceChildren(
        h('div', 'panel-head',
          h('h3', null, '账号管理'),
          h('button', { type: 'button', class: 'ghost-btn xs', onClick: onClose }, '关闭')
        ),
        h('div', 'panel-body', h('p', 'alert-banner danger', err.message))
      );
    }
  }
  function applySnapshot(updated) {
    revision++;
    snapshot = updated;
    draw();
  }
  function draw() {
    const acct = snapshot.account;
    const bagItems = snapshot.bag_items || [];
    const instCounts = snapshot.instance_counts || {};
    const totalInst = Object.values(instCounts).reduce((a, b) => a + (b || 0), 0);

    const hero = h('div', 'acct-hero',
      h('div', null,
        h('div', 'acct-hero-title',
          h('span', null, acct.nickname || '尚未取名'),
          acct.uid
            ? h('button', {
                type: 'button', class: 'ghost-btn xs mono', title: '复制公开 UID',
                onClick: () => copyText(acct.uid, `已复制 UID ${acct.uid}`),
              }, `UID ${acct.uid}`)
            : h('span', 'tag warn', '尚未进图建角'),
          acct.is_online ? h('span', 'tag ok', '● 当前在线') : h('span', 'tag', '离线'),
          acct.is_gm && h('span', 'tag accent', '游戏内 GM'),
          acct.import_state === 'applied' && h('span', 'tag violet', '已继承存档'),
          ...restrictionTags(acct, true)
        ),
        h('div', 'acct-hero-meta',
          h('span', 'mono', `登录账号：${acct.username}`),
          acct.level && h('span', 'mono', `Lv.${acct.level} · 世界 W${acct.world_level ?? 0}`),
          acct.birthday && h('span', null, `生日：${acct.birthday}`),
          h('span', null, `最后活跃 ${fmtPlayerActivity(acct)}`)
        )
      ),
      h('div', 'row-actions',
        ...playerActions(ctx, acct, () => {
          reloadDetail(true);
          onRefreshList();
          ctx.refreshTelemetrySilent?.();
        }, { size:'sm' }),
        acct.has_character && state.operations['accounts.life.max'] && h('button', {
          type:'button', class:'ghost-btn sm',
          onClick:async event => {
            if (!window.confirm(`将「${acct.username}」的所有生活职业提升至各自等级上限？`)) return;
            const button = event.currentTarget;
            button.disabled = true;
            try {
              const result = await api('accounts.life.max', {account_ref:acct.account_ref});
              notify(result.changed ? `已提升 ${result.changed} 项生活职业` : '该玩家的生活职业均已满级', 3200, 'ok');
            } catch (error) { notify(error.message); }
            finally { button.disabled = false; }
          },
        }, '一键满生活等级'),
        state.operations['accounts.kick'] && h('button', {
          type: 'button', class: 'ghost-btn sm',
          onClick: async () => {
            if (!window.confirm(`强制断开账号「${acct.username}」当前的在线连接？角色进度将正常保存。`)) return;
            try {
              const res = await api('accounts.kick', { account_ref: acct.account_ref });
              notify(res.kicked ? `已将「${acct.username}」强制下线` : `「${acct.username}」当前不在线`, 2600, 'ok');
              await reloadDetail(true);
              onRefreshList();
              ctx.refreshTelemetrySilent?.();
            } catch (err) { notify(err.message); }
          },
        }, acct.is_online ? '强制踢下线' : '断开连接'),
        ctx.canVisit('rewards', 'mail') && h('button', {
          type: 'button', class: 'ghost-btn sm',
          onClick: () => ctx.go('rewards', { tab: 'mail', recipient: acct.username }),
        }, '发送邮件'),
        h('button', {
          type: 'button', class: 'ghost-btn sm',
          onClick: () => reloadDetail(true),
        }, '刷新档案'),
        h('button', {
          type: 'button', class: 'ghost-btn sm',
          onClick: onClose,
        }, '收起面板')
      )
    );

    const subBar = h('div', 'acct-subbar',
      h('div', { class: 'seg-tabs', role: 'tablist' },
        ...[
          ['inventory', `背包与物品管理 (${bagItems.length + totalInst})`],
          ['profile', '角色资料与安全'],
          ...(state.operations['accounts.delete'] ? [['danger', '注销与彻底删号']] : []),
        ].map(([id, label]) =>
          h('button', {
            type: 'button', class: 'seg-tab', role: 'tab',
            'aria-selected': String(subTab === id),
            onClick: () => { subTab = id; draw(); },
          }, label)
        )
      ),
      h('span', 'muted-note mono', acct.account_ref)
    );

    const content = h('div', 'panel-body');

    if (subTab === 'inventory') renderInventory(content, snapshot, reloadDetail, onRefreshList);
    else if (subTab === 'profile') renderProfile(content, acct, applySnapshot, reloadDetail, onRefreshList);
    else renderDeletion(content, acct, ctx, onRefreshList, onClose);
    wrap.replaceChildren(hero, subBar, content);
  }

  reloadDetail(false);
  return wrap;
}
