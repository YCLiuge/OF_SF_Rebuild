// Titles for operators. The server manifest still owns permissions, schemas and parameters.
export const operationTitles = {
  'deck.view':'查看训练甲板对局与招募设置',
  'deck.manage':'调整训练甲板招募、信标区域和房间上限',
  'safety.get':'查看检测阈值与聊天限速', 'safety.set':'修改检测阈值与聊天限速',
  'accounts.life.max':'一键满生活等级',
  'operators.create':'创建管理员账号',
  'operators.delete':'删除自己创建的管理员账号',
  'resources.features.reload':'发布区服特色资源',
  'mod.publish':'直接发布受管 Mod（含 DLL 和资源，限站长授权）',
  'delivery.manage':'设置游戏下载限速和并发',
  'partners.view':'查看跨服互通与连接状态',
  'partners.manage':'设置跨服范围和开关',
  'sakura.lines':'查看游戏线路与账号流量',
  'sakura.manage':'编辑线路备注和维护标记',
  'banner.list':'查看游戏横幅记录', 'banner.publish':'立即或定时发送游戏横幅', 'banner.cancel':'撤销待发游戏横幅',
  'accounts.ban':'封禁玩家', 'accounts.bans':'查看封禁名单', 'accounts.delete':'删除玩家账号',
  'accounts.mute':'禁言玩家', 'accounts.mutes':'查看禁言名单', 'accounts.unmute':'解除玩家禁言',
  'incidents.list':'查看异常操作告警', 'incidents.review':'判决异常操作告警',
  'accounts.detail':'查看玩家详情', 'accounts.find':'查找玩家', 'accounts.items.mutate':'调整玩家背包',
  'accounts.kick':'断开玩家连接', 'accounts.list':'查看玩家名录', 'accounts.profile.update':'修改角色资料',
  'accounts.reset':'重置玩家密码', 'accounts.unban':'解除玩家封禁', 'audit.list':'查询管理审计记录',
  'blessings.catalog':'查看祈愿树目录', 'blessings.get':'读取祈愿树排期', 'blessings.set':'更新祈愿树排期',
  'capacity.get':'查看连接上限', 'capacity.set':'调整连接上限', 'codes.issue':'签发兑换码',
  'codes.list':'查找兑换码', 'codes.withdraw':'撤回兑换码', 'events.catalog':'查看活动目录',
  'events.get':'读取活动排期', 'events.set':'更新活动排期', 'fireworks.get':'查看烟花设置',
  'fireworks.set':'修改烟花设置', 'gacha.catalog':'查看招募目录', 'gacha.enable':'启停招募卡池',
  'gacha.get':'读取卡池配置', 'gacha.set':'保存卡池配置', 'gm.grant':'授予 GM 权限',
  'gm.list':'查看 GM 名单', 'gm.revoke':'撤销 GM 权限', 'mail.list':'查看奖励邮件记录',
  'mail.send':'发送奖励邮件', 'maintenance.get':'查看维护状态', 'maintenance.list':'查看公告与维护记录',
  'maintenance.set':'更新维护设置', 'notice.edit':'编辑公告', 'notice.publish':'发布公告',
  'notice.withdraw':'撤回公告', 'photos.list':'查看公开照片', 'photos.withdraw':'下架公开照片',
  'scenery.get':'查看广场布景', 'scenery.set':'切换广场布景',
  'plaza.catalog':'查看广场目录', 'plaza.get':'读取广场配置', 'plaza.set':'保存广场配置',
  'realm.online':'查看在线玩家', 'realm.status':'查看区服状态', 'realm.stop':'退出游戏与管理服务（脚本）',
  'realm.standby':'安全停服', 'realm.start':'开服',
  'realm.telemetry':'查询运行指标', 'release.publish':'发布客户端更新', 'release.withdraw':'撤回客户端更新',
  'reports.list':'查看玩家举报', 'reports.resolve':'处理玩家举报', 'resources.catalog':'查看资源目录',
  'resources.get':'查询资源设置', 'resources.import':'导入资源', 'resources.set':'设置资源版本',
  'rewards.catalog':'检索奖励图鉴', 'rules.catalog':'查看区服规则目录', 'rules.get':'读取当前规则',
  'rules.schedule':'安排规则变更', 'update-warning':'发送更新跑马灯',
};

export function operationTitle(name) { return operationTitles[name] || name; }

export const deckModes = ['已关闭','开放招募','仅完成现有对局'];
export const deckAreas = { 1:'广场出生点', 2:'广场出生点和扩展区' };
export const deckSummary = o => deckModes[o.mode] + ' · 上限 ' + o.limit + ' 间 · ' + deckAreas[o.area];

export function auditDetail(record) {
  if (record.command === 'deck.manage') {
    try {
      const { before, after } = JSON.parse(record.detail);
      if ([before,after].every(o => deckModes[o?.mode] && deckAreas[o.area] && Number.isInteger(o.limit))) {
        return deckSummary(before) + ' → ' + deckSummary(after);
      }
    } catch { /* Preserve older audit values verbatim. */ }
  }
  return record.detail;
}

const outcomes = {
  dismissed:'已忽略', muted:'已禁言', unmuted:'已解除禁言', banned:'已封禁', unbanned:'已解除封禁',
  prepared:'等待确认', unknown:'结果待核实', unavailable:'服务不可用', conflict:'线路有变动', expired:'已过期', invalid:'无效请求',
  enabled:'已开启', disabled:'已关闭', ok:'成功', requested:'已请求', denied:'无权限', granted:'已授权',
  revoked:'已撤销', changed:'已修改', unchanged:'未变更', rejected:'已拒绝', stored:'已保存', published:'已发布',
  withdrawn:'已撤回', issued:'已发出', complete:'已完成', cancelled:'已撤销', queued:'已排队', resolved:'已处理',
};
export const outcomeTitle = name => outcomes[name] || name || '—';
export const gmSource = source => ({chat:'游戏聊天', native:'游戏指令'})[source] || source || '—';

const groups = {
  deck:'训练甲板',
  safety:'检测阈值',
  incidents:'异常告警',
  sakura:'Sakura FRP 线路', mod:'受管 Mod', scenery:'广场布景',
  accounts:'玩家账号', operators:'管理员账号', audit:'管理审计', banner:'游戏横幅', blessings:'祈愿树', capacity:'连接容量',
  codes:'兑换码', delivery:'游戏下载', events:'活动', fireworks:'广场烟花', gacha:'招募卡池', gm:'游戏管理员',
  mail:'游戏邮件', maintenance:'维护状态', notice:'公告', photos:'公开照片', plaza:'广场舞台',
  realm:'区服运行', release:'启动器版本', reports:'玩家举报', resources:'客户端资源',
  rewards:'奖励图鉴', rules:'区服规则', state:'存档', 'update-warning':'游戏横幅',
};
export const groupTitle = name => groups[name.split('.')[0]] || '扩展操作';
