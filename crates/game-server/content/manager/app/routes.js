import { plugins } from './plugins.js';
export const ICONS = {
  ...Object.fromEntries(plugins.map(p=>[p.id,p.icon])),
  duty: ['M2.5 3.5h11v7.8h-11z','M6 13.5h4M4.2 7.7h2l1-2.1 1.5 4.2 1.1-2.1h1.8'],
  overview:   ['M2 3.5h5v5H2z', 'M9 3.5h5v3H9z', 'M9 8.5h5v4H9z', 'M2 10.5h5v2H2z'],
  players:    ['M8 8a2.6 2.6 0 1 0 0-5.2A2.6 2.6 0 0 0 8 8z', 'M3 13.5c0-2.3 2.2-3.8 5-3.8s5 1.5 5 3.8'],
  moderation: ['M8 2 3 4.2v3.6c0 3.2 2.1 5.4 5 6.2 2.9-.8 5-3 5-6.2V4.2L8 2z', 'm6 8 1.4 1.4L10.4 6.4'],
  gacha:      ['M8 2l1.6 3.5L13.5 6l-2.8 2.6.7 3.9L8 10.7l-3.4 1.8.7-3.9L2.5 6l3.9-.5L8 2z'],
  events:     ['M2.5 4h11v9.5h-11z', 'M5 2.2v2.4M11 2.2v2.4M2.5 6.8h11'],
  world:      ['M8 2.2a5.8 5.8 0 1 0 0 11.6A5.8 5.8 0 0 0 8 2.2z', 'M2.4 8h11.2', 'M8 2.4c1.7 1.6 1.7 9.6 0 11.2', 'M8 2.4c-1.7 1.6-1.7 9.6 0 11.2'],
  rewards:    ['M2.2 4.2h11.6v8H2.2z', 'm2.4 4.5 5.6 4.2 5.6-4.2'],
  notices:    ['M3 6.2h2.4L10.5 3v10L5.4 9.8H3z', 'M12.3 5.8a2.8 2.8 0 0 1 0 4.4'],
  settings:   ['M3 4.5h10M3 8h10M3 11.5h10', 'M5.5 3.2v2.6M10.5 6.7v2.6M6.8 10.2v2.6'],
};
const worldPermissions = {
  plaza:['plaza.catalog','plaza.get','plaza.set'],
  blessings:['blessings.catalog','blessings.get','blessings.set'],
  scenery:['scenery.get'],
  fireworks:['fireworks.get'],
};
export function canWorldTab(operations, tab) {
  return worldPermissions[tab]?.every(name=>operations[name]) || false;
}

// Workbench visibility comes from the manifest. Within a visible workbench a
// single readable list or an independent write can have its own panel.
const tabPermissions = {
  players: { directory:['accounts.list','accounts.find'], gm:['gm.list'] },
  moderation: { reports:['reports.list'], photos:['photos.list'] },
  rewards: { mail:['mail.send'], history:['mail.list'], codes:['codes.list','codes.issue'], catalog:['rewards.catalog'] },
  duty: { online:['realm.online'], incidents:['incidents.list'], safety:['safety.get'],
    mutes:['accounts.mutes','accounts.mute','accounts.unmute'], bans:['accounts.bans','accounts.ban','accounts.unban'],
    maintenance:['maintenance.get','maintenance.set'], audit:['audit.list'] },
};
export function canOpenTab(operations, route, tab) {
  if (!tab) return true;
  if (route === 'world') return canWorldTab(operations, tab);
  const tabs = tabPermissions[route];
  return !tabs || (Object.hasOwn(tabs, tab) && tabs[tab].some(name => operations[name] && operations[name].availability !== 'stopped'));
}

// Only presentation metadata and trusted module paths are bundled in the browser.
const views = new Map([
  ...plugins.map(p=>[p.id, p]),
  ['duty', { keywords:'值班 在线名单 异常 告警 判决 禁言 解禁 封禁 解封 检测 阈值 聊天频率 限速 维护 审计 日志 online incident mute ban safety audit maintenance', load:() => import('../features/settings/duty.js').then(m=>m.renderDuty) }],
  ['overview', { keywords: '总览 状态 在线 容量 监控 内存 数据库 pid overview status', load: () => import('../overview.js').then(m => m.renderOverview) }],
  ['players', { keywords: '玩家 账号 角色 密码 重置 删号 删除 注销 背包 物品 装备 踢下线 gm 管理员 审计 uid 昵称 accounts', load: () => import('../players.js').then(m => m.renderPlayers), countFn: t => t?.status?.accounts }],
  ['moderation', { keywords: '举报 审核 违规 照片墙 分享码 下架 reports photos', load: () => import('../features/community/moderation.js').then(m => m.renderModerationHub), warnFn: t => t?.counts?.pending_reports }],
  ['gacha', { keywords: '招募 抽卡 卡池 概率 保底 up 复刻 探索员 映像 gacha', load: () => import('../gacha.js').then(m => m.renderGachaStudio), countFn: t => t?.world?.enabled_pools?.length }],
  ['events', { keywords: '活动 签到 通行证 扭蛋 烟花 礼包 日历 events', load: () => import('../features/calendar/events.js').then(m => m.renderEventsStudio) }],
  ['world', { keywords: '罗塔 广场 布景 万圣节 南瓜 海上舞台 烟花 街机 祈愿树 兑换 节点 plaza blessings fireworks', load: () => import('../features/world/workbench.js').then(m => m.renderWorldDirector) }],
  ['rewards', { keywords: '邮件 附件 投递 兑换码 礼包码 物品 图鉴 金币 星石 mail codes rewards', load: () => import('../features/rewards/workbench.js').then(m => m.renderRewardsHub) }],
  ['notices', { keywords: '游戏内跑马灯 横幅 定时 广播 公告 通知 附图 客户端 登陆器 更新包 版本 发布 撤回 notice release', load: () => import('../features/community/notices.js').then(m => m.renderNoticesHub) }],
  ['operators', { keywords: '区服 管理员 账号 权限 创建 删除 委派 授权', load: () => import('../features/settings/operators.js').then(m => m.renderOperators) }],
  ['granted', { keywords: '已授权 可执行 操作', load: () => import('../operators.js').then(m => m.renderGranted) }],
  ['settings', { keywords: '参数 规则 连接上限 家具 组队 钓鱼 掉率 停服 备份 还原 rules capacity stop backup', load: () => import('../features/settings/realm.js').then(m => m.renderRealmSettings) }],
]);

// The session-specific manifest is the source of both navigation and shortcuts.
export function availableRoutes(manifest) {
  if (manifest.version !== 1 || !Array.isArray(manifest.workbenches)) {
    throw Error('管理端工作台目录版本不兼容，请刷新页面。');
  }
  return manifest.workbenches.filter(item => views.has(item.id)).map(item => ({
    ...views.get(item.id), id: item.id, title: item.title, group: item.group, description: item.description,
  }));
}
