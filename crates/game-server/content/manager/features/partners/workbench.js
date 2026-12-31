import { h, state, readScope, fmtTime, fmtNum } from '../../api.js';
import { enrollment, suggestedLabel, validPrefix, directoryChanges, directoryConfirmation } from './directory.js';
import { flows, limits, address, formatScope, validate, confirmation, serverName, ignoreIssue, maxIgnored,
  roomScene, mapsOf, mapName, maxPairs, scopeRows, previewPairs } from './model.js';

const button=(label,onClick,cls='ghost-btn sm',props={})=>
  h('button',{type:'button',class:cls,onClick,...props},label);
const field=(label,input)=>h('label','pair-field',h('span',null,label),input);
const note=s=>h('div','pair-note',s);
const row=(...nodes)=>h('div','pair-row',...nodes);
const stack=(...nodes)=>h('div','pair-stack',...nodes);
const labels={off:'已关闭',online:'已连接',connecting:'正在协商',retry:'等待重试',cooldown:'等待旧连接释放',blocked:'已隔离',closing:'正在断开'};
const problems={
  negotiation_timeout:'未收到版本协商应答。请对方核对 RemoteLink v2 的 UDP 监听端口和转发设置。',
  heartbeat_timeout:'已收到协商应答，但未收到首个有效心跳。请核对双方版本和回程线路。',
  timeout:'已连接后心跳中断。请检查对方在线状态和 UDP 转发。',
  alias_rotation:'访客临时编号需要更新，正在换用新会话。',
  transport:'UDP 通信中断，请检查线路。',worker:'连接进程已退出。',
  negotiation_conflict:'双方会话编号冲突。',negotiation_format:'无法读取版本协商应答。',
  negotiation_type:'协商应答类型未识别。',version_rejected:'合作服拒绝了本服提出的 v2 版本，请双方核对实际版本。',
  version_mismatch:'协商应答中的版本与本服 v2 不一致，请双方核对实际版本。',
  packet_format:'无法读取联机数据包。',kcp_segment:'传输分段校验失败。',kcp_sequence:'传输分片顺序不匹配。',
  compression:'联机消息解压失败。',envelope_format:'无法读取解压后的联机消息。',message_id:'首次直连心跳的消息编号格式不兼容。',
  outbound_frame:'本服发送内容校验失败，请检查线路映射。',worker_frame:'本服互通进程与主服之间的消息校验失败。',
  protocol:'旧版未区分具体协议错误。',identity:'对方身份或协商信息与预期不符。',
  topology:'线路通报的节点与互通设置不符。请核实对端网络和多服开关。',
  capacity:'数据量超出安全上限。',suppressed:'区服范围或配置已变更。'
};
const udpOps={open:'初始化',send:'发送',receive:'接收'};
const udpCauses={busy:'操作暂时无法完成',reset:'系统报告连接重置或被拒绝',unreachable:'系统报告目标不可达',oversize:'数据报超过接收缓冲区',other:'系统调用失败'};
function datagramNote(report){
  const issue=report?.issue;
  if(!issue)return '';
  const code=Number.isInteger(issue.os_code)?' · 系统码 '+issue.os_code:'';
  const result=issue.kept?'当时保留了会话':'当时已结束会话';
  return '最近一次 UDP 异常 · '+fmtTime(report.at)+' · '+(udpOps[issue.op]||'通信')+' · '+
    (udpCauses[issue.cause]||'系统调用失败')+code+' · '+result+' · 累计 '+fmtNum(report.events)+' 次';
}
const offline={
  missing:'未设置合作服地址清单。请由站长在游戏服务旁配置 partner-links.json。',
  invalid:'地址清单格式不正确。请站长检查服务器配置。',
  identity:'本服编号范围或集群模式不支持跨服访客，请站长核对。',
  storage:'无法读取已保存的互通设置。'
};
const pill=s=>h('span','pair-status '+s.state,s.state==='draft'?'未保存':labels[s.state]||'状态未知');
function select(value,options,set,attrs={}) {
  const el=h('select',{onChange:e=>set(e.target.value),...attrs},
    options.map(([k,label])=>h('option',{value:k},label)));
  el.value=String(value);
  return el;
}
function number(value,min,max,set,label) {
  return h('input',{type:'number',min,max,step:1,value,'aria-label':label,
    onInput:e=>set(e.target.value===''?null:e.target.valueAsNumber)});
}
function toggle(label,checked,onChange,disabled=false) {
  return h('label','pair-toggle',h('input',{type:'checkbox',checked,disabled,
    onChange:e=>onChange(e.target.checked)}),label);
}

export async function renderPartners(host,ctx){
  const canEdit=!!state.operations['partners.manage'],reads=readScope(ctx.signal);
  let report,activePlan,draft,registry,selected=0,dirty=false,busy=false,stale=false,timer,expanded=false;
  const canRegister=()=>canEdit&&report?.can_register===true;
  const liveIndex=i=>report.plan.partners.findIndex(old=>old.id===draft.partners[i].id);
  const statusFor=i=>report.status[liveIndex(i)]??{state:'draft',local:0,visitors:0,sent:0,received:0,filtered:0,pressure:0};
  const selectedMaps=new Map();
  let batchOpen=false;
  const sync=h('span','pair-note');
  const notice=h('div',{role:'status',class:'pair-message',hidden:true});
  const live=h('div','pair-live');
  const network=h('section',{class:'panel pair-network',hidden:true});
  const nodes=h('section','pair-nodes');
  const issue=h('div',{class:'pair-warning',role:'alert',hidden:true});
  const entry=h('input',{type:'text',autocomplete:'off','aria-label':'要忽略的稳定服名',
    placeholder:'输入服名，不含 & 后缀或地址',
    onInput:()=>{issue.hidden=true;update();},
    onKeydown:e=>{if(e.key==='Enter'&&!e.isComposing){e.preventDefault();addName();}}});
  const body=h('div','pair-work',note('正在读取合作服设置…'));
  const refresh=button('刷新',()=>load(true),'ghost-btn');
  const disconnect=button('立即断开全部',()=>submit(true),'danger-btn',{hidden:true});
  const reset=button('撤销更改',()=>discard(),'ghost-btn');
  const save=button('保存设置',()=>submit(false),'solid-btn');
  const formState=h('span','pair-note');
  const footer=h('div','pair-actions',formState,row(reset,save));
  host.replaceChildren(h('div','wb-header',
    h('div',null,h('h1','wb-title','跨服互通'),note('公开地图互见与文字聊天 · 只直连已选的批准地址')),
    row(sync,refresh,canEdit&&disconnect)),notice,h('div','pair-page',live,network,body,canEdit&&footer));
  footer.hidden=true;
  ctx.signal.addEventListener('abort',()=>clearTimeout(timer),{once:true});

  function tell(text='',problem=false){
    notice.textContent=text;notice.hidden=!text;notice.classList.toggle('problem',problem);
  }
  function update(){
    dirty=!!draft && (!!entry.value || JSON.stringify(report.plan)!==JSON.stringify(draft));
    const retry=draft?.enabled&&draft.partners.some((p,i)=>p.enabled&&statusFor(i).state==='blocked');
    save.disabled=busy||stale||(!dirty&&!retry);
    reset.disabled=busy||(!dirty&&!stale);
    reset.textContent=stale?'读取最新配置':'撤销更改';
    save.textContent=busy?'正在保存…':retry?'保存并重连':'保存设置';
    formState.textContent=stale?'服务器配置已更新，请先重新读取。':dirty?'有未保存的更改':report.changed_at?
      [report.changed_by,fmtTime(report.changed_at),'版本 '+report.revision].join(' · '):'当前使用默认设置';
    ctx.setDirty(dirty,{save:()=>save.click(),discard:()=>reset.click()});
  }
  async function discard(){
    if(busy)return;
    if(stale) {
      if(!dirty||window.confirm('放弃本页更改并读取最新配置？'))await load(true,true);
      return;
    }
    entry.value='';issue.hidden=true;restoreDraft(report);tell();draw();
  }
  function restoreDraft(next){
    const id=draft?.partners[selected]?.id;
    registry=next.registry?.slice();
    draft=structuredClone(next.plan);
    selected=Math.max(0,draft?.partners.findIndex(p=>p.id===id)??0);
    selectedMaps.clear();
  }
  function change(set,{redraw=false}={}){
    if(!canEdit||busy)return;
    set();if(!stale)tell();
    if(redraw)draw();else update();
  }
  function changeFlag(obj,key){return value=>change(()=>{obj[key]=value},{redraw:true});}
  function addName(name=entry.value,manual=true){
    if(!canEdit||busy)return;
    const error=ignoreIssue([...draft.ignored,name]);
    if(error){
      issue.textContent=error;issue.hidden=false;
      entry.focus();return;
    }
    change(()=>{
      draft.ignored.push(name);
      if(manual)entry.value='';
      issue.hidden=true;
    },{redraw:true});
    if(manual)entry.focus();
  }
  function drawNetwork(){
    const names=draft.ignored;
    network.hidden=false;
    entry.disabled=busy;
    network.replaceChildren(
      h('div','pair-between',h('h2',null,'多服与忽略名单'),
        toggle('多服互通',draft.mesh,changeFlag(draft,'mesh'),!canEdit||busy)),
      note('开启后，本服沿已选线路发现其他服务器。线路之间按互见范围和聊天方向转发访客与文字，不会自动连接其他地址。'),
      note('关闭多服后只允许直连，发现其他节点会隔离该线路。对端网络仍可能继续转发已收到的信息。'),
      h('div','pair-ignore',
        h('div','pair-between',h('h3',null,'本服忽略名单'),h('span','pair-note',names.length+' / '+maxIgnored)),
        note('按完整服名匹配，不区分大小写，重启后仍生效。只过滤本服收到的该来源访客和文字，不断开线路，也无法阻止对端接收或转发。'),
        canEdit&&h('div','pair-ignore-entry',entry,button('添加忽略',()=>addName(),'ghost-btn',{disabled:busy})),
        issue,
        names.length?h('div','pair-ignore-list',names.map((name,i)=>
          h('div','pair-ignore-name',h('bdi',null,serverName(name)||'已隐藏的服名'),
            canEdit&&button('移除',()=>change(()=>{names.splice(i,1);issue.hidden=true;},{redraw:true}),
              'ghost-btn sm',{disabled:busy,'aria-label':'移除第 '+(i+1)+' 个忽略服名'})))):note('暂未忽略任何服名。')));
  }
  function register(nodeName=''){
    if(!canRegister()||busy||stale||batchOpen||registry.length>=report.max_partners)return;
    const label=h('input',{class:'pair-new-label',value:suggestedLabel(nodeName,draft.partners),
      autocomplete:'off',onInput:preview});
    const dest=h('input',{class:'pair-new-address',type:'text',placeholder:'粘贴 IPv4:端口',autocomplete:'off',
      maxlength:64,spellcheck:'false',onInput:preview,autofocus:true});
    const prefix=h('input',{class:'pair-new-prefix',value:nodeName,readOnly:!!nodeName,
      placeholder:'可选，填对方服名，不含 & 后缀',autocomplete:'off',onInput:preview});
    const options=new Map();
    for(const [index,st] of report.status.entries()){
      for(const a of st.suggestions??[]){
        const key=address(a);
        if(registry.some(e=>e.addresses.some(k=>address(k)===key)))continue;
        if(!options.has(key))options.set(key,key+' · 来自 '+report.plan.partners[index].label);
      }
    }
    const choose=select('',[['','手动填写或选择候选入口'],...options],value=>{
      dest.value=value;preview();dest.focus();
    },{class:'pair-new-suggestions'});
    const summary=h('div',{role:'status',class:'pair-note'});
    const apply=button('加入草稿',commit,'solid-btn');
    const enabled=toggle('选用此服',false,preview);
    const check=enabled.querySelector('input');
    const title=nodeName?'将节点添加为合作服':'添加合作服';
    const box=h('dialog',{class:'panel pair-batch pair-register','aria-label':title},
      h('div','panel-head',h('h2',null,title),note('RemoteLink v2 · UDP')),
      h('div','panel-body',
        field('公网入口',dest),
        options.size>0&&field('其他服通报的地址 · 未核实',choose),
        note(options.size?'协议没有提供服名和地址的对应关系。请向服主核对地址，列表不会自动选取或发起连接。':
          '请向服主确认公网 UDP 地址，支持直接粘贴 IP 和端口。'),
        h('div','pair-fields',field('访客名前缀',label),field('连接时核对的服名',prefix)),
        nodeName&&note('已锁定所选节点的稳定服名。对端服名不符时，线路会停止协商。'),
        h('div','pair-new-defaults',enabled,
          note('预填罗塔花园广场 '+Math.max(1,report.scene[0])+' 线、附近双向文字和世界 '+Math.max(1,report.world[0])+' 频道，对方均为 1。可在草稿中修改。')),
        summary),
      h('div','panel-foot',note('点击「保存设置」后生效。'),row(button('取消',()=>box.close(),'ghost-btn'),apply)));
    function preview(){
      const result=enrollment({label:label.value,text:dest.value,prefix:prefix.value,enabled:check.checked},
        report,registry,draft.partners);
      const bad=!!result.error;
      apply.disabled=bad||stale;
      if(choose.value!==dest.value.trim())choose.value='';
      summary.className=stale||bad&&dest.value?'pair-warning':'pair-note';
      summary.textContent=stale?'配置已变化，请取消并刷新。':!dest.value?'等待填写公网入口。':result.error||
        (!check.checked?'仅登记，保存后保持关闭。':draft.enabled?'保存后将连接并按所选范围共享公开信息。':'互通总开关已关闭，保存后暂不连接。');
      return result;
    }
    function commit(){
      const result=preview();
      if(result.error||busy||stale||ctx.signal.aborted)return;
      box.close();
      change(()=>{
        registry.push(result.entry);draft.partners.push(result.settings);
        selected=registry.length-1;expanded=false;
      },{redraw:true});
      tell('已加入草稿。核对范围后请保存设置。');
      body.querySelector('.pair-editor')?.scrollIntoView({block:'nearest'});
    }
    const close=()=>box.close();
    box.addEventListener('close',()=>{ctx.signal.removeEventListener('abort',close);batchOpen=false;box.remove();},{once:true});
    ctx.signal.addEventListener('abort',close,{once:true});
    batchOpen=true;preview();document.body.append(box);box.showModal();
  }
  function removePartner(){
    if(!canRegister()||busy||stale||selected<report.base_count)return;
    const old=report.plan.partners[liveIndex(selected)];
    if(old?.enabled)return;
    change(()=>{
      selectedMaps.delete(registry[selected].id);registry.splice(selected,1);draft.partners.splice(selected,1);
      selected=Math.min(selected,draft.partners.length-1);expanded=false;
    },{redraw:true});
    tell(old?'已从草稿移除。保存前可以撤销。':'已取消本次添加。');
  }
  function drawNodes(st){
    const list=st.nodes??[], names=new Set(draft.ignored.map(n=>n.toLowerCase()));
    const last=nodes.querySelector('.pair-node-list')?.scrollTop||0;
    nodes.replaceChildren(
      h('div','pair-between',h('h3',null,'本线路节点 · '+list.length),
        h('span','pair-note','转发访客 '+fmtNum(st.relayed??0)+' 人 · 已转发文字 '+fmtNum(st.relay_chat??0)+' 条')),
      ...(st.standby?[h('div','pair-warning','去重待命中。线路有重叠或尚未确认来源，暂不重复传输。')]:[]),
      list.length?h('div','pair-node-list',list.map(node=>{
        const name=serverName(node.origin);
        const listed=names.has(name.toLowerCase());
        const existing=node.hops===1||registry.some(e=>e.prefix===name||
          report.status[report.registry.findIndex(r=>r.id===e.id)]?.nodes?.some(v=>v.hops===1&&serverName(v.origin)===name));
        return h('div','pair-node',stack(h('bdi',null,name||'已隐藏的服名'),
          note([fmtNum(node.hops)+' 跳',node.confirmed?'已确认':'待确认',node.ignored&&'已忽略'].filter(Boolean).join(' · '))),
          note('访客 '+fmtNum(node.visitors)+' 人 · 已丢弃 '+fmtNum(node.dropped)+' 条'),
          canEdit&&!!name&&h('div','pair-node-actions',
            button(listed?'已在名单':node.ignored?'撤销移除':'忽略',()=>addName(name,false),'ghost-btn sm',
              {disabled:busy||listed||names.size>=maxIgnored}),
            canRegister()&&(existing?note('已登记'):validPrefix(name)?
              button('添加为合作服',()=>register(name),'ghost-btn sm pair-promote',
                {disabled:busy||stale||listed||registry.length>=report.max_partners,
                 title:listed?'请先从忽略名单移除':node.confirmed?'核对公网入口后添加':'节点待确认，请先向服主核实'}):note('请手动核实入口'))));
      })):note(!activePlan.enabled?'互通已关闭。':activePlan.mesh?'尚未收到本线路的节点信息。':'多服互通未启用。'));
    if(list.length)nodes.querySelector('.pair-node-list').scrollTop=last;
  }
  const directions=world=>Object.entries(flows).filter(([id])=>!world||id!=='visible');
  function batch(p,scene,remove){
    if(!canEdit||busy||batchOpen)return;
    const world=scene===null, noun=world?'频道':'线路', [min,max]=world?report.world:report.scene;
    const current=scopeRows(p,scene), all=world?p.channels:p.rooms;
    const title=(remove?'批量移除':'批量添加')+noun;
    const place=world?'世界频道':mapName(report,scene)+'（'+scene+'）';
    const visible=!world&&!p.nearby;
    const local=h('input',{class:'pair-batch-local',type:'text',autocomplete:'off',autofocus:true,
      placeholder:'例如 2-4,7,9',value:remove?current.map(r=>r.local).join(','):'',onInput:preview});
    const peer=h('input',{class:'pair-batch-peer',type:'text',autocomplete:'off',
      placeholder:'留空使用相同编号',onInput:preview});
    const dir=select(visible?'visible':'both',directions(world),preview,{class:'pair-batch-dir',disabled:visible});
    const summary=h('div',{class:'pair-note',role:'status'});
    const list=h('div','pair-batch-preview');
    const apply=button(remove?'从草稿移除':'加入草稿',commit,remove?'danger-btn':'solid-btn');
    const box=h('dialog',{class:'panel pair-batch','aria-label':title},
      h('div','panel-head',h('h2',null,title),h('span','pair-note',p.label+' · '+place)),
      h('div','panel-body',
        note(remove?'已填入当前范围的全部本服编号。只移除其中一部分时，请保留要移除的编号。':
          '用逗号分隔编号，连续范围可写成 2-4。两侧按输入顺序配对，已有映射会保留。'),
        h('div','pair-fields',field('本服'+noun+'（'+min+' 至 '+max+'）',local),
          !remove&&field('对方'+noun+'（1 至 '+(world?9999:99999)+'）',peer),
          !remove&&field('文字方向',dir)),
        !remove&&visible&&note('附近文字已关闭，新增线路仅互见。'),
        summary,list),
      h('div','panel-foot',note('保存设置后生效。'),row(button('取消',()=>box.close(),'ghost-btn'),apply)));
    function preview(){
      const result=previewPairs(p,report,scene,{local:local.value,peer:peer.value,dir:dir.value,remove});
      apply.disabled=!!result.error;
      list.replaceChildren();
      summary.className=result.error&&local.value?'pair-warning':'pair-note';
      if(result.error){summary.textContent=result.error;return;}
      const count=result.rows.length;
      summary.textContent=(remove?'将移除 ':'将添加 ')+count+' 对 · '+(world?'世界频道':'所有地图合计')+
        ' '+(all.length+(remove?-count:count))+' / '+maxPairs(report);
      list.append(...result.rows.map(r=>h('div',null,
        h('strong',null,r.local+' → '+r.peer),h('span','pair-note',flows[visible?'visible':r.dir]))));
      return result.rows;
    }
    function commit(){
      const rows=preview();
      if(!rows||busy||ctx.signal.aborted)return;
      box.close();
      change(()=>{
        if(remove){
          const drop=new Set(rows);
          p[world?'channels':'rooms']=all.filter(r=>!drop.has(r));
        }else all.push(...rows);
      },{redraw:true});
    }
    const close=()=>box.close();
    box.addEventListener('close',()=>{
      ctx.signal.removeEventListener('abort',close);
      batchOpen=false;box.remove();
    },{once:true});
    ctx.signal.addEventListener('abort',close,{once:true});
    batchOpen=true;preview();document.body.append(box);box.showModal();
  }
  function mapping(p,world){
    const active=world?p.world:p.presence, all=world?p.channels:p.rooms;
    const noun=world?'频道':'线路', [min,max]=world?report.world:report.scene;
    const title=world?'世界频道':'公开地图', limit=maxPairs(report);
    const visible=!world&&!p.nearby;
    const maps=mapsOf(report), used=world?[null]:[...new Set(p.rooms.map(roomScene))];
    const scene=world?null:maps.find(m=>m.id===selectedMaps.get(p.id))?.id??used[0]??maps[0]?.id;
    if(!world&&scene!==undefined)selectedMaps.set(p.id,scene);
    const rows=scopeRows(p,scene);
    function add(){
      let left=min,right=1;
      while(rows.some(r=>r.local===left))left++;
      while(rows.some(r=>r.peer===right))right++;
      if(left>max){tell('本服已没有可用的'+noun+'。',true);return}
      if(all.length>=limit)return;
      change(()=>all.push({...(!world&&{scene}),local:left,peer:right,dir:visible?'visible':'both'}),{redraw:true});
    }
    const flags=world?toggle('世界文字',p.world,changeFlag(p,'world')):row(
      toggle('角色互见',p.presence,value=>change(()=>{
        p.presence=value;if(!value)p.nearby=false;
      },{redraw:true})),
      toggle('附近文字',p.nearby,changeFlag(p,'nearby'),!p.presence));
    function table(id){
      const shown=scopeRows(p,id);
      const name=world?title:mapName(report,id);
      return h('div','pair-maps',
        !canEdit&&!world&&h('strong',null,name+'（'+id+'）'),
        !shown.length&&note(world?'尚未添加世界频道。':'尚未添加'+name+'的线路。'),
        !!shown.length&&h('div','pair-map pair-note',h('span',null,'本服'+noun),h('span',null,'合作服'+noun),h('span',null,'文字方向')),
        shown.map((r,i)=>{
          const label=name+' 第 '+(i+1)+' 行';
          return h('div','pair-map',
            number(r.local,min,max,n=>change(()=>r.local=n),label+'本服'+noun),
            number(r.peer,1,world?9999:99999,n=>change(()=>r.peer=n),label+'合作服'+noun),
            select(visible?'visible':r.dir,directions(world),
              d=>change(()=>r.dir=d,{redraw:true}),{'aria-label':label+'文字方向',disabled:visible}),
            canEdit?button('移除',()=>change(()=>all.splice(all.indexOf(r),1),{redraw:true}),'ghost-btn sm',{'aria-label':label+'移除'}):null);
        }));
    }
    return h('section',{class:'pair-scope',dataset:{scope:world?'channels':'rooms'}},
      h('div','pair-between',h('h3',null,title),flags),
      active&&note(world?'世界频道独立于地图。只分享所选频道的文字。':'双方使用同一张地图，线路编号可不同。角色双向互见，方向只影响附近文字。'),
      active&&h('div','pair-between',
        !world&&canEdit&&field('查看或添加线路的地图',select(scene,
          maps.map(m=>[m.id,m.label+'（'+m.id+'） · '+scopeRows(p,m.id).length+' 条']),
          value=>{selectedMaps.set(p.id,Number(value));draw();},{class:'pair-scene'})),
        note((world?'世界频道':'所有地图合计')+' '+all.length+' / '+limit+' 对')),
      active&&(canEdit?[table(scene)]:used.map(table)),
      active&&canEdit&&row(
        button('＋ 添加'+noun,add,'ghost-btn sm',{disabled:scene===undefined||all.length>=limit}),
        button('批量添加'+noun,()=>batch(p,scene,false),'ghost-btn sm pair-batch-add',{disabled:scene===undefined||all.length>=limit}),
        button('批量移除',()=>batch(p,scene,true),'ghost-btn sm pair-batch-remove',{disabled:!rows.length})));
  }

  function metrics(){
    if(!report?.available)return;
    const st=statusFor(selected);
    const describe=code=>problems[code]||'连接中断。';
    const warnings=st.fault?describe(st.fault):'';
    const last=st.last_failure;
    const when=last&&fmtTime(last.at)+' · '+(last.was_online?'连接后':'首个有效心跳前');
    const collision=st.fault==='negotiation_conflict';
    const next=st.retry_at?' 预计 '+fmtTime(st.retry_at)+(collision?' 换新会话重试。':' 重试。'):
      st.state==='blocked'?(collision?' 已到重试上限，核实后可保存并重连。':' 核实后可保存并重连。'):'';
    const field=(label,value)=>h('div',null,h('small',null,label),h('strong',null,value));
    const on=report.status.filter(s=>s.state==='online').length;
    const master=activePlan.enabled;
    live.replaceChildren(h('section','panel pair-summary',
      h('div','pair-between',stack(row(h('strong',null,master?'互通已开启':'互通已关闭'),h('span','pair-note',on+' / '+report.status.length+' 已连接')),
        note(master?(activePlan.mesh?'多服互通中。':'仅直连已选合作服。')+'重启主服后需重新开启。':'总开关关闭时不会连接合作服或发送玩家数据。')),
        toggle('互通总开关',draft.enabled,changeFlag(draft,'enabled'),!canEdit||busy)),
      h('div','pair-stats',field(activePlan.partners[liveIndex(selected)]?.label??draft.partners[selected].label,pill(st)),
        field('本服角色 / 访客',st.local+' / '+st.visitors),field('已发 / 已收',fmtNum(st.sent)+' / '+fmtNum(st.received)),
        field('范围或规则过滤',fmtNum(st.filtered)),field('拥堵跳过',fmtNum(st.pressure))),
      !!warnings&&h('div','pair-warning',last?when+' · ':'',warnings,next),
      st.id_drops?.some(n=>n>0)&&note('本次连接已丢弃编号异常的消息 · 直连来源 '+fmtNum(st.id_drops[0])+' · 转发来源 '+fmtNum(st.id_drops[1])+'。计入规则过滤，不影响其他消息。'),
      !!st.last_udp&&note(datagramNote(st.last_udp)),
      st.state==='online'&&!!last&&note('上次中断 · '+when+' · '+describe(last.fault)+' 现已恢复。')));
    drawNodes(st);
    disconnect.hidden=!canEdit||!(master||report.status.some(s=>s.state!=='off'));
    disconnect.disabled=busy;
    body.querySelectorAll('[data-partner-index]').forEach(el=>{
      el.querySelector('.pair-status')?.replaceWith(pill(statusFor(Number(el.dataset.partnerIndex))));
    });
  }

  function draw(){
    if(!report.available){
      live.replaceChildren();network.hidden=true;disconnect.hidden=true;footer.hidden=true;
      body.replaceChildren(h('section','panel panel-body',h('h2',null,'互通已关闭'),note(offline[report.reason]||'插件尚未就绪。')));
      return;
    }
    footer.hidden=!canEdit;drawNetwork();
    const p=draft.partners[selected],e=registry[selected],old=report.plan.partners[liveIndex(selected)];
    const removable=canRegister()&&selected>=report.base_count;
    const rail=h('section','panel pair-rail',h('div','panel-head',h('h2',null,'合作服'),h('span','pair-note',draft.partners.length+' / '+report.max_partners)),
      canRegister()&&h('div','pair-add-row',
        button('＋ 添加合作服',()=>register(),'ghost-btn pair-add',{disabled:busy||stale||registry.length>=report.max_partners}),
        registry.length>=report.max_partners&&note('名额已满。请先移除不再使用的管理台登记项。')),
      draft.partners.map((item,i)=>button(
        [h('div','pair-between',h('strong',null,item.label||'未命名'),pill(statusFor(i))),
          h('code',null,address(item.address)),h('span','pair-note',item.enabled?'已选用 · '+formatScope(item,report):'未选用')],
        ()=>{selected=i;expanded=false;nodes.replaceChildren();draw();body.querySelector('[aria-pressed=true]')?.focus({preventScroll:true});},
        'pair-choice',{'aria-pressed':String(selected===i),dataset:{partnerIndex:String(i)}})),
      h('div','pair-help',h('strong',null,'本服优先'),note('好友私聊、表情、道具、技能和 Mod 数据留在本服。访客显示基础外观。'),
        note('RemoteLink v2 本身不加密。请先核实合作服和传输线路。')));
    const protocol=select(p.protocol,[['pending_tcp','待核实 · 暂不连接'],['link_v2','RemoteLink v2 · UDP/KCP']],
      value=>change(()=>{p.protocol=value;if(value!=='link_v2')p.enabled=false},{redraw:true}));
    const choices=e.addresses.map(a=>[address(a),address(a)]);
    const details=h('details',{class:'pair-limits',open:expanded,onToggle:event=>{
      if(event.target.isConnected)expanded=event.target.open;
    }},h('summary',null,'流量与防刷限制'),note('两种方向分别计数。跨服流量超过限额时优先保留本服消息。'),
      h('div','pair-fields',limits.map(([key,label,min,max])=>field(label,number(p.limits[key],min,max,
        v=>change(()=>p.limits[key]=v),label)))));
    const editor=h('fieldset',{class:'panel pair-editor',disabled:!canEdit||busy},
      h('div','panel-head pair-between',h('h2',null,'连接设置'),toggle('选用此服',p.enabled,changeFlag(p,'enabled'),p.protocol!=='link_v2')),
      h('div','pair-endpoint',
        h('div','pair-fields',
          field('访客名前缀',h('input',{value:p.label,maxlength:12,required:true,onInput:v=>change(()=>p.label=v.target.value),
            onChange:()=>{body.querySelector('[aria-pressed=true] strong').textContent=p.label||'未命名';}})),
          field('批准地址',select(address(p.address),choices,value=>change(()=>p.address=structuredClone(e.addresses.find(a=>address(a)===value))),{disabled:choices.length===1})),
          field('连接协议',protocol)),
        !!e.note&&h('div',e.protocol==='pending_tcp'?'pair-warning':'pair-note',e.note),
        !!e.prefix&&note('连接时核对服名 · '+e.prefix),
        removable&&h('div','pair-between',note(old?.enabled?'移除前请先取消选用并保存。':'由管理台登记'),
          button(old?'移除合作服':'取消添加',removePartner,'ghost-btn sm pair-remove',{disabled:stale||!!old?.enabled}))),
      nodes,mapping(p,false),mapping(p,true),details);
    body.replaceChildren(rail,editor);
    metrics();update();
  }
  function receive(next,force){
    if(next.available){
      next.plan.mesh??=false;next.plan.ignored??=[];
      if(force||!report||(!dirty&&!batchOpen)||next.revision===report.revision)activePlan=next.plan;
    }
    if(force||!report||(!dirty&&!batchOpen)){
      const rebuild=force||!report||next.revision!==report.revision||next.available!==report.available;
      report=next;stale=false;
      if(rebuild) {
        // Keep the draft objects captured by input handlers until the form is rebuilt.
        entry.value='';issue.hidden=true;restoreDraft(next);
        if(report.review)tell('批准清单或区服范围有变化。已关闭互通并恢复默认范围，请核对后保存。',true);
        else if(!canEdit)tell('当前为只读。修改设置需要站长授予跨服管理权限。');
        draw();return;
      }
    }else if(!next.available||next.revision!==report.revision){
      stale=true;tell('服务器配置已改变，本页草稿仍保留。请先读取最新配置再修改。',true);
      update();return;
    }else report.status=next.status;
    if(report.available){metrics();update();}
  }
  function schedule(){
    clearTimeout(timer);
    if(!ctx.signal.aborted)timer=setTimeout(()=>document.hidden?schedule():load(false),report?.plan?.enabled||report?.status?.some(s=>s.state!=='off')?5000:30000);
  }
  async function load(manual=false,force=false){
    if(busy)return;
    const signal=reads.next();refresh.disabled=true;
    try{
      const result=await ctx.api('partners.view',undefined,{signal});
      if(signal.aborted)return;
      if(manual&&!stale||force)tell();
      receive(result,force);sync.textContent=fmtTime(Date.now()).slice(-8)+' 更新';
    }catch(e){
      if(!signal.aborted){tell(e.message,true);sync.textContent='读取失败';if(!report)body.replaceChildren();}
    }finally{
      if(!signal.aborted){refresh.disabled=false;schedule();}
    }
  }
  async function submit(stop){
    if(!canEdit||busy||(!stop&&save.disabled))return;
    if(!stop){
      if(entry.value){
        issue.textContent='请先点击「添加忽略」或清空服名输入框。';issue.hidden=false;entry.focus();return;
      }
      const error=validate(draft,report);
      if(error){
        selected=error.index??selected;
        if(error.scene!==undefined)selectedMaps.set(draft.partners[selected].id,error.scene);
        expanded=true;draw();tell(error.message,true);notice.scrollIntoView({block:'nearest'});return;
      }
    }
    const directory=stop?undefined:directoryChanges(report.registry,registry);
    const prompt=stop?'立即断开所有合作服并取消选用？未保存的更改将丢弃。本服玩家不会下线。':
      directoryConfirmation(directory,draft,report)+confirmation(draft,report);
    if((stop||directory||draft.enabled||report.plan.enabled)&&!window.confirm(prompt))return;
    const payload=stop?{action:'disconnect'}:{action:'save',plan:draft,revision:report.revision,confirm:!!directory||draft.enabled,directory};
    clearTimeout(timer);reads.cancel();busy=true;refresh.disabled=true;draw();tell('正在应用设置…');
    try{
      const result=await ctx.api('partners.manage',payload,{timeoutMs:12000});
      if(ctx.signal.aborted)return;
      receive(result,true);
      tell(stop?'已关闭互通。正在清除访客。':result.plan.enabled?'已应用。连接状态以服务器协商结果为准。':'范围已保存。互通保持关闭。');
    }catch(e){
      if(!ctx.signal.aborted)tell(e.message+' 请刷新核对实际状态。',true);
    }finally{
      if(!ctx.signal.aborted){busy=false;refresh.disabled=false;draw();schedule();}
    }
  }
  await load();
}
