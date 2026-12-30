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
// A pre-map room always meant Rota Plaza. World channels have no scene field.
export const plaza=9999;
export const roomScene=r=>r.scene===undefined?plaza:r.scene;
export const mapsOf=(report={})=>report.maps??[{id:plaza,label:'罗塔花园广场'}];
export const mapName=(report,id)=>mapsOf(report).find(m=>m.id===id)?.label??'地图 '+id;
export const maxPairs=report=>report.max_pairs??32;
export const scopeRows=(p,scene)=>scene===null?p.channels:p.rooms.filter(r=>roomScene(r)===scene);
export const formatScope = (p,report) => [
  p.presence && p.rooms.length>0 && [...new Set(p.rooms.map(r=>mapName(report,roomScene(r))))].join('、')+'互见',
  p.presence && p.nearby && p.rooms.some(r=>r.dir!=='visible') && '附近文字',
  p.world && '世界文字'
].filter(Boolean).join(' · ') || '未选范围';

function checkRows(rows,report,world){
  const [min,max]=world?report.world:report.scene, peerMax=world?9999:99999;
  const kind=world?'世界频道':'公开地图线路';
  if(rows.length>maxPairs(report))return kind+'最多可配置 '+maxPairs(report)+' 对。';
  const locals=new Set(),peers=new Set();
  for(const r of rows){
    const scene=world?null:roomScene(r);
    if(world && r.scene!==undefined)return '世界频道不能指定地图。';
    if(!world && !mapsOf(report).some(m=>m.id===scene))return '请选择允许互通的公开地图。';
    const label=world?kind:mapName(report,scene)+'线路';
    if(!Number.isSafeInteger(r.local)||r.local<min||r.local>max||r.local<1 ||
       !Number.isSafeInteger(r.peer)||r.peer<1||r.peer>peerMax)
      return label+'编号超出范围。本服可选 '+min+' 至 '+max+'，对方可选 1 至 '+peerMax+'。';
    if(!Object.hasOwn(flows,r.dir)||(world&&r.dir==='visible'))return label+'的文字方向无效。';
    const local=scene+'/'+r.local,peer=scene+'/'+r.peer;
    if(locals.has(local))return label+'的本服编号 '+r.local+' 已使用。';
    if(peers.has(peer))return label+'的对方编号 '+r.peer+' 已使用。';
    locals.add(local);peers.add(peer);
  }
  return '';
}

function parseNumbers(text,label,min,max,limit){
  // Bound both the pasted expression and its expansion before allocating any range.
  if(text.length>limit*24+16)return {error:label+'输入过长，请精简编号。'};
  if(!text.trim())return {error:'请输入'+label+'编号。'};
  const seen=new Set();
  for(const part of text.split(/[,，、]/)){
    const match=/^(\d{1,10})(?:\s*-\s*(\d{1,10}))?$/.exec(part.trim());
    if(!match)return {error:label+'格式有误，请用逗号分隔编号，用短横线表示连续范围。'};
    const first=Number(match[1]),last=Number(match[2]??match[1]);
    if(first>last)return {error:label+'的范围起点不能大于终点。'};
    if(first<min||last>max)return {error:label+'编号只允许 '+min+' 至 '+max+'。'};
    if(last-first+1>limit-seen.size)return {error:label+'一次最多可输入 '+limit+' 个编号。'};
    for(let n=first;n<=last;n++){
      if(seen.has(n))return {error:label+'编号 '+n+' 重复。'};
      seen.add(n);
    }
  }
  return {numbers:[...seen]};
}

// Preview is all-or-nothing. Never mutate the loaded plan or replace another map's rows.
export function previewPairs(p,report,scene,{local,peer='',dir='both',remove=false}){
  const world=scene===null, rows=world?p.channels:p.rooms;
  const [min,max]=world?report.world:report.scene, limit=maxPairs(report);
  if(!world&&!mapsOf(report).some(m=>m.id===scene))return {error:'请选择允许互通的公开地图。'};
  const left=parseNumbers(local,'本服',min,max,limit);
  if(left.error)return left;
  if(remove){
    const current=scopeRows(p,scene), keys=new Set(left.numbers);
    const matches=current.filter(r=>keys.has(r.local));
    if(matches.length!==keys.size||new Set(matches.map(r=>r.local)).size!==keys.size)
      return {error:'每个本服编号必须在当前范围内恰好匹配一条映射。'};
    return {rows:matches};
  }
  if(rows.length+left.numbers.length>limit)
    return {error:(world?'世界频道':'所有地图合计')+'最多 '+limit+' 对，当前还可添加 '+Math.max(0,limit-rows.length)+' 对。'};
  const right=peer===''?left:parseNumbers(peer,'对方',1,world?9999:99999,limit);
  if(right.error)return right;
  if(left.numbers.length!==right.numbers.length)return {error:'两侧编号数量不同，请按顺序一一对应。'};
  const additions=left.numbers.map((local,i)=>({
    ...(!world&&{scene}),local,peer:right.numbers[i],dir:!world&&!p.nearby?'visible':dir
  }));
  const error=checkRows([...rows,...additions],report,world);
  return error?{error}:{rows:additions};
}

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
      const rows=world?p.channels:p.rooms;
      const label=world?'世界频道':'公开地图线路';
      if((world?p.world:p.presence) && !rows.length) return fail(label+'至少需要一条映射。');
      const invalid=checkRows(rows,report,world);
      if(invalid){
        const scene=world?undefined:[...new Set(rows.map(roomScene))].find(id=>checkRows(scopeRows(p,id),report,false));
        return {...fail(invalid),scene};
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

export function confirmation(plan,report={}) {
  if(!plan.enabled) return '保存设置并断开全部跨服连接？本服游戏和聊天照常运行。';
  const rows=(list,near)=>{
    const runs=[];
    for(const r of list){
      const last=runs.at(-1);
      if(last&&last.local+last.count===r.local&&last.peer+last.count===r.peer&&last.dir===r.dir)last.count++;
      else runs.push({...r,count:1});
    }
    const range=(n,count)=>count===1?n:n+'-'+(n+count-1);
    return runs.map(r=>range(r.local,r.count)+' ↔ '+range(r.peer,r.count)+'（'+(near?flows[r.dir]:'仅互见')+'）').join('、');
  };
  const lines=plan.partners.filter(p=>p.enabled).map(p=>[
    p.label+' · '+address(p.address),
    ...(p.presence?[...new Set(p.rooms.map(roomScene))].map(id=>mapName(report,id)+'（'+id+'） '+rows(scopeRows(p,id),p.nearby)):[]),
    p.world && '世界频道 '+rows(p.channels,true),
  ].filter(Boolean).join('\n')).join('\n\n');
  const mode=plan.mesh?'开启多服互通，已选线路之间可按范围转发访客和文字。不会自动连接发现的地址。':'仅直连已选合作服。';
  const ignored=plan.ignored?.length?'本服忽略 '+plan.ignored.length+' 个来源。忽略无法阻止对端转发。':'';
  return '确认按以下范围开启互通？编号左侧为本服，右侧为对方。\n\n'+lines+
    '\n\n'+mode+ignored+'\n互见会共享昵称、基础角色和位置。允许发送的频道还会共享文字。'+
    '对端网络可能继续转发这些信息。RemoteLink v2 本身不加密，请先核实对方和传输线路。';
}
