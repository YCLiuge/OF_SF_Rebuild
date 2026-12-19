import { state, h } from './api.js';
import { createDirectory } from './features/players/directory.js';
import { renderGm } from './features/players/gm.js';

export async function renderPlayers(host, ctx, opts = {}) {
  const directory = createDirectory(ctx, opts);
  const header = h('div', 'wb-header');
  const choices = [];
  if (state.operations['accounts.list'] || state.operations['accounts.find']) {
    choices.push(['directory', '玩家名录与账号管理']);
  }
  if (state.operations['gm.list']) choices.push(['gm', '游戏内 GM 授权与审计']);
  if (!choices.length) {
    host.replaceChildren(h('p', 'muted-note', '当前账号没有读取玩家名录或 GM 清单的权限。'));
    return;
  }

  let selected;
  function selectTab(activeTab) {
    if (selected === activeTab) return;
    selected = activeTab;
    ctx.selectTab(activeTab);
    const tabs = h('div', { class: 'seg-tabs', role: 'tablist' });
    for (const [id, label] of choices) {
      tabs.append(h('button', {
        type: 'button', class: 'seg-tab', role: 'tab', 'aria-selected': String(activeTab === id),
        onClick: () => selectTab(id),
      }, label));
    }
    header.replaceChildren(
      h('div', null, h('h1', 'wb-title', '账号与角色管理'),
        h('p', 'wb-sub', '检索账号和角色，管理玩家背包、资料、登录密码与游戏内 GM 权限。')),
      tabs
    );
    // Each tab owns its DOM. A previous tab's pending request cannot replace this one.
    const body = h('div');
    host.replaceChildren(header, body);
    return activeTab === 'gm' ? renderGm(body, ctx) : directory(body);
  }

  const start = choices.find(([id]) => id === opts.tab) || choices[0];
  return selectTab(start[0]);
}
