// Draft semantics are shared by the editor, confirmation and browser tests.
export const flows = {both:'双向', receive:'只接收', send:'只发送', visible:'仅互见'};
export const limits = [
  ['interval_ms','同一角色间隔（毫秒）',250,10000],
  ['burst','允许连发（条）',1,5],
  ['repeat','相同内容连发（条）',1,3],
  ['channel_rate','单频道每秒（条）',1,15],
  ['peer_rate','本线路每秒（条）',1,50],
  ['visitors','每线最多访客（人）',1,32],
  ['movement','位置每秒同步（次）',1,5]
];
export const address = a => a.ip+':'+a.port;
export const maxIgnored=128;
const utf8=new TextEncoder();
const unsafeName=/[\p{Cc}\p{Cs}<>\u061c\u200b-\u200f\u2028-\u202e\u2060-\u206f\ufeff]/u;
const endpoint=/:\/\/|(?:\d{1,3}\.){3}\d{1,3}|::|(?:[\da-f]{1,4}:){2}|:\d{1,5}\b/i;

// Only the part before "&" survives a restart. Never use advertised identities as addresses.
export function serverName(origin){
  if(typeof origin!=='string'||origin.length>144||unsafeName.test(origin)||utf8.encode(origin).length>144)return '';
  const name=origin.split('&',1)[0].trim();
  return name && utf8.encode(name).length<=96 && !endpoint.test(name)?name:'';
}
export function ignoreIssue(names){
  if(names.length>maxIgnored)return '最多可忽略 '+maxIgnored+' 个服名。';
  const seen=new Set();
  for(const name of names){
    if(!name || serverName(name)!==name)return '请输入完整服名，不能含地址、& 后缀、首尾空格或特殊控制字符，最长 96 字节。';
    const key=name.toLowerCase();
    if(seen.has(key))return '名单中已有这个服名，匹配时不区分大小写。';
    seen.add(key);
  }
  return '';
}
export const formatScope = p => [
  p.presence && '广场互见',
  p.presence && p.nearby && p.rooms.some(r=>r.dir!=='visible') && '附近文字',
  p.world && '世界文字'
].filter(Boolean).join(' · ') || '未选范围';

export function validate(plan, report) {
  const message=ignoreIssue(plan.ignored??[]);
  if(message)return {message};
  const names=new Set();
  for (const [index,p] of plan.partners.entries()) {
    const fail=message=>({index,message});
    const name=p.label.trim();
    if (!name || name!==p.label || [...name].length>12 || names.has(name.toLowerCase()) ||
        !/^[\p{L}\p{N} ._·-]+$/u.test(name))
      return fail('请使用 1 至 12 个字的不同简称，两端不要加空格。');
    names.add(name.toLowerCase());
    if(p.enabled && p.protocol!=='link_v2') return fail('请先确认对方支持 RemoteLink v2 和 UDP 转发。');
    if(p.enabled && !(p.presence || p.world)) return fail('请为这条线路选择互通范围。');
    for(const world of [false,true]) {
      const [min,max]=world?report.world:report.scene;
      const rows=world?p.channels:p.rooms;
      const label=world?'世界频道':'广场线路';
      if((world?p.world:p.presence) && !rows.length) return fail(label+'至少需要一条映射。');
      const left=new Set(), right=new Set();
      for (const r of rows) {
        if(!Number.isInteger(r.local)||r.local<min||r.local>max ||
           !Number.isInteger(r.peer)||r.peer<1||r.peer>(world?9999:99999)) return fail(label+'编号超出范围。本服可选 '+min+' 至 '+max+'。');
        if(left.has(r.local)||right.has(r.peer)) return fail(label+'需要一对一映射。请去掉重复编号。');
        left.add(r.local);right.add(r.peer);
      }
    }
    for(const [id,title,min,max] of limits) {
      const n=p.limits[id];
      if(!Number.isInteger(n)||n<min||n>max) return fail(title+'应在 '+min+' 到 '+max+' 之间。');
    }
    if(p.limits.peer_rate<p.limits.channel_rate) return fail('本线路每秒消息数不能低于单频道。');
  }
  if(plan.enabled && !plan.partners.some(p=>p.enabled)) return {message:'请先选择至少一个合作服，或关闭互通总开关。'};
  return null;
}

export function confirmation(plan) {
  if(!plan.enabled) return '保存设置并断开全部跨服连接？本服游戏和聊天照常运行。';
  const rows=(list,near)=>list.map(r=>r.local+' ↔ '+r.peer+'（'+(near?flows[r.dir]:'仅互见')+'）').join('、');
  const lines=plan.partners.filter(p=>p.enabled).map(p=>[
    p.label+' · '+address(p.address),
    p.presence && '广场 '+rows(p.rooms,p.nearby),
    p.world && '世界 '+rows(p.channels,true),
  ].filter(Boolean).join('  ')).join('\n');
  const mode=plan.mesh?'开启多服互通，已选线路之间可按范围转发访客和文字。不会自动连接发现的地址。':'仅直连已选合作服。';
  const ignored=plan.ignored?.length?'本服忽略 '+plan.ignored.length+' 个来源。忽略无法阻止对端转发。':'';
  return '确认按以下范围开启互通？编号左侧为本服，右侧为对方。\n\n'+lines+
    '\n\n'+mode+ignored+'\n互见会共享昵称、基础角色和位置。允许发送的频道还会共享文字。'+
    '对端网络可能继续转发这些信息。RemoteLink v2 本身不加密，请先核实对方和传输线路。';
}
