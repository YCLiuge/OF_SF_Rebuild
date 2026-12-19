import { el, h, state } from '../api.js';
import { PALETTES, applyPalette } from './appearance.js';
import { groupTitle, operationTitles } from '../operation-labels.js';

export function installCommands(router) {
  let cmdIndex = 0;
  let cmdFiltered = [];
  let catalog = [];
  let opener;
  let optionNodes = [];
  const input = el('cmd-input');
  const modal = el('cmd-modal');
  const shortcuts = [
    ['rewards','mail','投递全服 / 个人游戏邮件','发邮件 群发 补偿 附件 mail'],
    ['rewards','history','查看邮件投递历史','邮件 批次 mail'],
    ['rewards','codes','签发限量或继承兑换码','礼包码 口令 兑换码 code','codes.issue'],
    ['rewards','codes','查询已签发的兑换码','礼包码 口令 兑换码 code','codes.list'],
    ['rewards','catalog','检索全物品图鉴目录','图鉴 道具 物品 时装 家具 catalog'],
    ['players','gm','游戏内 /gm 授权与安全审计','gm 授权 管理员 审计'],
    ['world','plaza','自定义罗塔广场海上舞台','罗塔 广场 舞台 街机 主题 plaza'],
    ['world','blessings','编排祈愿树排期','祈愿树 复刻 兑换树 blessings'],
    ['world','scenery','切换广场万圣节布景','罗塔 南瓜 幽灵 广场 布景 scenery halloween'],
    ['world','fireworks','查看广场烟花时段','烟花 fireworks'],
    ['moderation','reports','查看玩家举报工单','举报 工单 reports'],
    ['moderation','photos','巡检公开照片墙作品','照片墙 截图 下架 photos'],
    ['duty','online','查找在线玩家','在线 名单 online'],
    ['duty','incidents','打开异常告警收件箱','待处理 判决 异常 告警 incident'],
    ['duty','safety','查看检测阈值与聊天限速','频率 动作 断线 safety'],
    ['duty','mutes','打开禁言管理','禁言 解禁 mute'],
    ['duty','bans','打开封禁管理','封禁 解封 ban'],
    ['duty','maintenance','查看维护开关','维护 maintenance'],
    ['duty','audit','查看操作审计','操作 日志 audit'],
  ];
  function buildCommandCatalog() {
    const routes = router.routes();
    const commands = routes.map(item => ({ group: '导航至工作台', hint: '工作台',
      label: item.title, keywords: item.keywords, run: () => router.open(item.id) }));
    for (const [route, tab, label, keywords, operation] of shortcuts) {
      if (operation && !state.operations[operation]) continue;
      const item = routes.find(item => item.id === route);
      if (item && router.canTab(route, tab)) commands.push({group: '高频运维动作', label,
        hint: item.title, keywords, run: () => router.open(route, {tab})});
    }
    if (routes.some(item => item.id === 'operators') &&
        (state.identity?.role === 'root' || state.identity?.operations?.includes('operators.create'))) {
      commands.push({group:'高频运维动作',label:'创建管理员账号',hint:'管理员权限',keywords:'新建管理员 委派授权 operators.create',
        run:()=>router.open('operators',{create:true})});
    }
    commands.push({group:'高频运维动作',label:'立即刷新当前工作台数据',hint:'系统',keywords:'刷新 重载 refresh',run:router.refresh});
    if (routes.some(item => item.id === 'granted')) {
      for (const [name,spec] of Object.entries(state.operations)) {
        if (spec.availability === 'stopped') continue;
        commands.push({group:'管理操作目录',label:operationTitles[name] || name,hint:groupTitle(name),keywords:name,
          run:()=>router.open('granted',{operation:name})});
      }
    }
    for (const p of PALETTES) commands.push({group:'界面色系与外观',label:'切换主题色系：'+p.name,
      hint:p.short,keywords:'主题 配色 颜色 '+p.name+' '+p.id,run:()=>applyPalette(p.id,true)});
    commands.push({group:'界面色系与外观',label:'切换浅色 / 深色毛玻璃模式',hint:'外观',keywords:'深色 浅色 夜间 light dark',run:()=>el('theme-toggle').click()},
      {group:'界面色系与外观',label:'切换流畅模式 / 毛玻璃渲染特效',hint:'性能',keywords:'流畅 性能 lite glass',run:()=>el('perf-toggle').click()});
    return commands;
  }
  function renderCmdList() {
    const listEl = el('cmd-list');
    const q = (el('cmd-input')?.value || '').trim().toLowerCase();
    const all = catalog;
    cmdFiltered = q
      ? all.filter(c => `${c.label} ${c.group} ${c.hint} ${c.keywords}`.toLowerCase().includes(q))
      : all.filter(c => c.group !== '管理操作目录');
    if (cmdIndex >= cmdFiltered.length) cmdIndex = 0;

    listEl.replaceChildren();
    optionNodes = [];
    input.removeAttribute('aria-activedescendant');
    if (!cmdFiltered.length) {
      listEl.append(h('p', { class: 'muted-note', style: undefined }, '没有匹配的指令或工作台'));
      return;
    }

    let currentGroup = '';
    cmdFiltered.forEach((item, idx) => {
      if (item.group !== currentGroup) {
        currentGroup = item.group;
        listEl.append(h('div', 'cmd-group-title', currentGroup));
      }
      const opt = h('button', {
        type: 'button',
        class: 'cmd-option',
        role: 'option',
        id: `command-${idx}`, tabindex: '-1', 'aria-selected':'false',
        onMouseenter: () => selectOption(idx, false),
        onClick: () => {
          closeCmdModal();
          item.run();
        },
      },
        h('span', null, item.label),
        h('small', 'mono', item.hint)
      );
      listEl.append(opt);
      optionNodes.push(opt);
    });
    selectOption(cmdIndex, false);
  }
  function selectOption(index, scroll) {
    const node = optionNodes[index];
    if (!node) return;
    optionNodes[cmdIndex]?.setAttribute('aria-selected', 'false');
    cmdIndex = index;
    node.setAttribute('aria-selected', 'true');
    input.setAttribute('aria-activedescendant', node.id);
    if (scroll) node.scrollIntoView({block:'nearest'});
  }

  function openCmdModal() {
    if (el('workspace')?.hidden) return;
    opener = document.activeElement;
    catalog = buildCommandCatalog();
    el('display-settings').open = false;
    modal.hidden = false;
    input.setAttribute('aria-expanded','true');
    input.value = '';
    cmdIndex = 0;
    renderCmdList();
    input.focus();
  }

  function closeCmdModal() {
    if (modal.hidden) return;
    modal.hidden = true;
    input.setAttribute('aria-expanded','false');
    input.removeAttribute('aria-activedescendant');
    input.value = '';
    el('cmd-list').replaceChildren();
    catalog = []; cmdFiltered = []; optionNodes = [];
    if (opener?.isConnected) opener.focus({preventScroll:true});
    opener = undefined;
  }

  el('cmd-trigger')?.addEventListener('click', openCmdModal);
  el('cmd-close')?.addEventListener('click', closeCmdModal);
  el('cmd-modal')?.addEventListener('click', e => {
    if (e.target === el('cmd-modal')) closeCmdModal();
  });
  modal.addEventListener('keydown', e => {
    if (e.key === 'Tab') {
      e.preventDefault();
      (document.activeElement === input ? el('cmd-close') : input).focus();
    } else if (e.key === 'Escape') {
      e.preventDefault(); e.stopPropagation(); closeCmdModal();
    }
  });
  el('cmd-input')?.addEventListener('input', () => {
    cmdIndex = 0;
    renderCmdList();
  });
  el('cmd-input')?.addEventListener('keydown', e => {
    if (e.key === 'ArrowDown') {
      e.preventDefault();
      if (cmdFiltered.length) selectOption((cmdIndex + 1) % cmdFiltered.length, true);
    } else if (e.key === 'ArrowUp') {
      e.preventDefault();
      if (cmdFiltered.length) selectOption((cmdIndex - 1 + cmdFiltered.length) % cmdFiltered.length, true);
    } else if (e.key === 'Enter') {
      e.preventDefault();
      const chosen = cmdFiltered[cmdIndex];
      if (chosen) {
        closeCmdModal();
        chosen.run();
      }
    }
  });
  return { open: openCmdModal, close: closeCmdModal };
}
