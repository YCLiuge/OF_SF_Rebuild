// Build-time plugin registry. Only entries from the authenticated workbench
// manifest appear in navigation. A remote response can never choose a module URL.
export const plugins = [
  {
    id:'sakura', label:'打开游戏线路',
    icon:['M2.5 3.5h3v3h-3zM10.5 3.5h3v3h-3zM6.5 10h3v3h-3z','M4 6.5v1.8h8V6.5M8 8.3V10'],
    keywords:'线路 连接 流量 中继 入口 隧道 维护 备注 Sakura FRP',
    operations:['sakura.lines','sakura.manage'],
    load:() => import('../features/lines/workbench.js').then(m=>m.renderLines)
  },
  {
    id:'partners', label:'打开跨服互通',
    icon:['M6.2 4H4a3.9 3.9 0 0 0 0 7.8h2.2M9.8 4H12a3.9 3.9 0 0 1 0 7.8H9.8M4.8 7.9h6.4'],
    keywords:'跨服 互通 合作服 互见 聊天 附近 世界 广场 RemoteLink',
    operations:['partners.view','partners.manage'],
    load:() => import('../features/partners/workbench.js').then(m=>m.renderPartners)
  },
  {
    id:'deck', label:'打开训练甲板',
    icon:['M8 2.5a5.5 5.5 0 1 0 0 11 5.5 5.5 0 1 0 0-11Z','M8 1v3m0 8v3M1 8h3m8 0h3M7 8h2'],
    keywords:'训练甲板 PC 枪战 对局 房间 招募 信标 并发 1v1 2v2 deck',
    operations:['deck.view','deck.manage'],
    load:() => import('../features/deck/workbench.js').then(m=>m.renderDeck)
  }
];

// Structured editors own the entire workflow, including revisions and readback.
export function editorFor(name) {
  if (name === 'safety.set' || name === 'safety.get') return {id:'duty', tab:'safety', label:'打开检测阈值'};
  const plugin = plugins.find(entry => entry.operations.includes(name));
  if (plugin) return { id:plugin.id, label:plugin.label };
  if (name === 'mod.publish') return {id:'notices', tab:'mods', label:'打开受管 Mod 发布'};
  if (name === 'delivery.manage') return {id:'notices', tab:'delivery', label:'打开下载限速'};
  return null;
}
