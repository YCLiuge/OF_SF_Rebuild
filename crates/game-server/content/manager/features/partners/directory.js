// A v2 SERVERS packet contains addresses, while heartbeats contain names.
// There is no ordering relationship between the two. Never infer one.
import { address, serverName } from './model.js';

export function parseEndpoint(text){
  const match=/^(?:udp:\/\/)?(\d{1,3}(?:\.\d{1,3}){3})\s*[:：]\s*(\d{1,5})(?:\s*\/\s*UDP)?$/i.exec(text.trim());
  if(!match)return null;
  const octets=match[1].split('.').map(Number),port=Number(match[2]);
  if(octets.join('.')!==match[1] || octets.some(n=>n>255) || port<1024 || port>65535)return null;
  const [a,b,c]=octets;
  if([0,10,127].includes(a)||a>=224||
    a===100&&b>=64&&b<=127 || a===169&&b===254 || a===172&&b>=16&&b<=31 ||
    a===192&&(b===168||b===0&&[0,2].includes(c)||b===31&&c===196||b===52&&c===193||b===88&&c===99||b===175&&c===48)||
    a===198&&([18,19].includes(b)||b===51&&c===100)||a===203&&b===0&&c===113)return null;
  return {ip:match[1],port};
}
export const locationId=a=>'web_'+a.ip.split('.').map(n=>Number(n).toString(16).padStart(2,'0')).join('')+'_'+a.port;
export const validPrefix=s=>!!s&&s===serverName(s)&&new TextEncoder().encode(s).length<=64;
export function suggestedLabel(name,partners){
  const clean=[...name.replace(/[^\p{L}\p{N} ._·-]/gu,'')].slice(0,12).join('').trim()||'合作服';
  const used=s=>partners.some(p=>p.label.toLowerCase()===s.toLowerCase());
  if(name&&!used(clean))return clean;
  let i=partners.length+1;
  while(used('合作服'+i))i++;
  return '合作服'+i;
}
export function enrollment({label,text,prefix='',enabled=false},report,registry,partners){
  const addr=parseEndpoint(text);
  if(!addr)return {error:'请输入公网 IPv4 和 1024 至 65535 的 UDP 端口，用冒号分隔。'};
  if(partners.length>=report.max_partners)return {error:'合作服名额已满，请先移除不再使用的手动登记项。'};
  if(!label||label!==label.trim()||[...label].length>12||!/^[\p{L}\p{N} ._·-]+$/u.test(label))
    return {error:'简称应为 1 至 12 个字，可用中英文、数字、空格、点、短横线和下划线。'};
  if(prefix&&!validPrefix(prefix))return {error:'请填对方稳定服名，去掉 & 及后缀，最多 64 字节。'};
  const id=locationId(addr);
  const conflict=registry.findIndex(e=>e.id===id||e.addresses.some(a=>address(a)===address(addr))||prefix&&e.prefix===prefix);
  if(conflict>=0)return {error:'该入口或服名已登记为「'+partners[conflict].label+'」，请直接选择该服。'};
  if(report.registry.some(e=>e.id===id))return {error:'此地址正在移除，请先保存或撤销更改。'};
  if(partners.some(p=>p.label.toLowerCase()===label.toLowerCase()))return {error:'简称已使用，请换一个方便区分的名称。'};
  const pair=([min])=>[{local:Math.max(1,min),peer:1,dir:'both'}];
  const entry={id,label,prefix,protocol:'link_v2',addresses:[addr],note:''};
  const settings={id,label,protocol:'link_v2',address:addr,enabled,presence:true,nearby:true,world:true,
    rooms:pair(report.scene),channels:pair(report.world),
    limits:{interval_ms:500,burst:3,repeat:2,channel_rate:8,peer_rate:30,visitors:32,movement:5}};
  return {entry,settings};
}
export function directoryChanges(original,registry){
  const add=registry.filter(e=>!original.some(prev=>prev.id===e.id)).map(e=>({address:e.addresses[0],prefix:e.prefix}));
  const remove=original.filter(e=>!registry.some(next=>next.id===e.id)).map(e=>e.id);
  return add.length||remove.length?{add,remove}:undefined;
}
export function directoryConfirmation(changes,plan,report){
  if(!changes)return '';
  const add=changes.add.map(e=>'登记 '+plan.partners.find(p=>p.id===locationId(e.address)).label+' · '+address(e.address)+
    (e.prefix?' · 核对服名 '+e.prefix:' · 未指定服名'));
  const remove=changes.remove.map(id=>'移除 '+report.plan.partners.find(p=>p.id===id).label);
  return [...add,...remove,'请核实每个公网 UDP 地址。未选用的入口不会建立连接。',''].join('\n')+'\n';
}
