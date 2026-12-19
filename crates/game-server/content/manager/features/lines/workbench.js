import { h, state, readScope } from '../../api.js';
import { buckets, bytes, sum, health, loadSummary, when } from './metrics.js';
import { histogram, measurements } from './chart.js';

const btn=(label,f,style='ghost-btn sm')=>h('button',{type:'button',class:style,onClick:f},label);
const pill=(kind,text)=>h('span','line-state '+kind,text);
const receiptLabel={
  stored:'更新已确认', unchanged:'设置已是最新', conflict:'线路信息有变化，请核对后重试。',
  unavailable:'Sakura 暂未响应，未提交修改。', invalid:'操作参数不符，未提交修改。',
  expired:'请求已过期，请刷新后重试。', unknown:'写入结果待确认。请重新读取，避免重复修改。',
};
const metric=(name,value,hint)=>h('div','line-metric',h('span',null,name),h('strong',null,value),h('small',null,hint));

function accountStrip(report,at) {
  const {lines,account}=report, summary=loadSummary(lines);
  const latest = account?.sampled_at;
  const old = !latest || Math.abs(at-latest)>600;
  const daily=account?.daily ?? [];
  return h('section',{'aria-label':'线路及账号概览',class:'panel line-summary'},
    metric('游戏线路在线',summary.online+' / '+lines.length,summary.marked+' 条标记维护'+(summary.blocked?' · '+summary.blocked+' 条受限':'')),
    metric('账号今日已用',bytes(account?.used_today),old?'上次采集 '+when(latest):'全部业务合计'),
    metric('账号剩余流量',bytes(account?.remaining),when(latest)+' 更新'),
    h('div','line-days',h('div','line-pair',h('span',null,'账号近七日'),h('strong',null,bytes(sum(daily)))),
      histogram(daily,'账号近七日',true), measurements(daily)));
}

function row(line,selected,onSelect) {
  const text=line.note || line.name;
  return h('button',{type:'button',class:'line-row',dataset:{routeId:line.id},
    'aria-pressed':String(selected),onClick:()=>onSelect(line.id)},
    h('span','line-location',h('strong',null,line.label),h('small',null,text)),
    h('span','line-status',pill(...health(line)),line.maintenance&&pill('mark','维护')),
    h('span','line-amount',bytes(sum(buckets(line)))));
}

export async function renderLines(host,ctx) {
  const canEdit=!!state.operations['sakura.manage'];
  const reads=readScope(ctx.signal);
  let data,selected,draft,days=false,pending,busy=false,timer,error=false;
  const refreshButton=btn('刷新',()=>refresh(),'ghost-btn');
  const status=h('span','line-sync');
  const alert=h('div',{class:'alert-banner',role:'status',hidden:true});
  const feedback=h('div',{role:'status',class:'line-feedback',hidden:true});
  const content=h('div','lines-content',h('p','muted-note','正在读取线路…'));
  host.replaceChildren(h('div','wb-header',
    h('div',null,h('h1','wb-title','游戏线路与流量'),h('p','muted-note','Sakura FRP · 北京时间')),
    h('div','line-head-actions',status,refreshButton)),alert,feedback,content);
  ctx.signal.addEventListener('abort',()=>clearTimeout(timer),{once:true});

  function message(text,problem=false) {
    feedback.hidden=!text;
    feedback.classList.toggle('problem',problem);
    feedback.textContent=text || '';
  }
  function choose(id) {
    if (selected===id) return;
    if (draft && !ctx.confirmLeave()) return;
    selected=id;
    draft=null;
    if(!pending) message('');
    draw();
    const selectedRow=content.querySelector('[aria-pressed=true].line-row');
    selectedRow?.focus({preventScroll:true});
    if (matchMedia('(max-width: 940px)').matches)
      content.querySelector('.line-detail')?.scrollIntoView({block:'nearest'});
  }
  function editable() {
    return canEdit && !busy && !pending && !data.pending && data.fresh && !error;
  }
  function editControls(line) {
    const changed=draft && draft.revision!==line.revision;
    const note=h('input',{type:'text',value:draft?.text ?? line.note,placeholder:'填写线路用途或地区',
      maxLength:64, readOnly:busy||!!pending, id:'line-note', autocomplete:'off'});
    const submit=h('button',{class:'solid-btn sm',type:'submit'},'保存备注');
    const discard=btn('还原',()=>{draft=null;ctx.setDirty(false);draw();});
    const form=h('form','line-edit',h('label',{for:'line-note'},'Sakura 线路备注'),
      h('div','line-commands',note,discard,submit));
    const marker=btn(line.maintenance?'结束维护标记':'标记维护',()=>save(line,{action:'maintenance',maintenance:!line.maintenance}));
    function sync() {
      const dirty=note.value!==line.note;
      draft=dirty?{text:note.value,revision:draft?.revision??line.revision}:null;
      ctx.setDirty(dirty,{discard:()=>discard.click(),save:()=>submit.click()});
      submit.disabled=!editable() || !dirty || !!changed;
      discard.hidden=!dirty;
      discard.disabled=busy||!!pending;
      marker.disabled=!editable() || dirty;
    }
    sync();
    note.addEventListener('input',sync);
    form.addEventListener('submit',e=>{
      e.preventDefault();
      if(!submit.disabled) save(line,{action:'note',note:note.value});
    });
    if(changed) form.append(h('p','line-conflict','当前备注已更新为「'+(line.note||'空')+'」。请还原后重新编辑。'));
    return h('div','line-controls',form,
      h('div','line-pair',h('div',null,h('b',null,'维护标记'),h('p','muted-note','仅供值班交接，线路继续转发。')),marker));
  }

  function detail(line) {
    const points=buckets(line,days);
    const selectPeriod=(isDays,label)=>h('button',{type:'button',class:'seg-tab','aria-pressed':String(days===isDays),
      onClick:()=>{days=isDays;draw();content.querySelector('.line-period [aria-pressed=true]')?.focus();}},label);
    return h('section','panel line-detail',
      h('div','panel-head',h('h2',null,line.label),h('div','line-status',pill(...health(line)),line.maintenance&&pill('mark','维护'))),
      h('div','panel-body',
        h('div','line-facts',h('span',null,line.name),h('span',null,'节点 '+line.node),h('span',null,'公网端口 '+line.port)),
        h('div','line-pair',h('div','line-metric',h('span',null,'已上报用量'),h('strong',null,bytes(sum(points)))),
          h('div',{class:'seg-tabs line-period',role:'group','aria-label':'统计范围'},selectPeriod(false,'24 小时'),selectPeriod(true,'7 天'))),
        histogram(points,'线路流量'),h('p','muted-note',
          (line.traffic_at?'采集于 '+when(line.traffic_at):'等待首次采集')+
          (data.at-line.traffic_at>600&&line.traffic_at?' · 数据已过期':'')+' · 灰色短线表示没有记录。'),
        measurements(points)),
      canEdit ? editControls(line) : h('div','panel-foot',h('span',null,'备注　'+(line.note||'未填写')),pill('readonly','只读')));
  }

  function draw() {
    if(!data?.enabled) {
      if (data) content.replaceChildren(h('section','panel panel-body',
        h('h2',null,'此区服尚未接入 Sakura FRP'),h('p','muted-note','请由站长配置线路服务和授权的游戏入口。')));
      return;
    }
    const report=data.report;
    const lines=report.lines;
    const current=lines.find(l=>l.id===selected);
    if (!current && !draft) selected=(lines.find(l=>!l.online||l.restricted) || lines[0])?.id;
    const chosen=lines.find(l=>l.id===selected);
    const warnings=[];
    status.textContent=report.sampled_at?'线路更新于 '+when(report.sampled_at):'尚未采集';
    if (!data.fresh || error) warnings.push('线路数据未同步，暂时只读。');
    if (report.excluded) warnings.push(report.excluded+' 条已配置入口与当前信息不符，已隐藏。');
    if (data.pending && !pending) warnings.push('有一项线路操作正在确认。');
    alert.hidden=!warnings.length;
    alert.textContent=warnings.join(' ');
    const list=h('section','panel line-list',
      h('div','panel-head',h('h2',null,'玩家入口'),h('span','muted-note','最近 24 小时')),
      h('div','line-rows',lines.map(l=>row(l,l.id===selected,choose))),
      h('div','panel-foot',h('p','muted-note','在线表示隧道已连接。账号总量包含其他业务。')));
    const focused=document.activeElement;
    const focusRow=focused?.dataset?.routeId;
    const cursor=focused?.id==='line-note'?[focused.selectionStart,focused.selectionEnd]:null;
    const missing=h('section','panel panel-body',h('h2',null,'当前没有可用的线路记录'),
      draft && btn('放弃未保存的备注',()=>{draft=null;ctx.setDirty(false);draw();}));
    content.replaceChildren(accountStrip(report,data.at),h('div','line-split',list,chosen?detail(chosen):missing));
    if(cursor){
      const input=content.querySelector('#line-note');
      input?.focus({preventScroll:true}); input?.setSelectionRange(...cursor);
    }
    if(focusRow) content.querySelector('[data-route-id="'+focusRow+'"]')?.focus({preventScroll:true});
  }

  async function save(line,edit) {
    if (!editable()) return;
    busy=true;
    message('正在提交…');
    draw();
    try {
      const result=await ctx.api('sakura.manage',{id:line.id,expected_revision:line.revision,...edit});
      if(ctx.signal.aborted) return;
      pending={id:result.request,until:Date.now()+70000,route:line.id,label:line.label};
      message('正在等待线路服务确认…');
    } catch (e) {
      if(!ctx.signal.aborted) message(e.message,true);
    } finally {
      busy=false;
      if(!ctx.signal.aborted) await refresh();
    }
  }
  function schedule() {
    clearTimeout(timer);
    if(ctx.signal.aborted) return;
    timer=setTimeout(()=>{
      if(document.hidden && !pending) schedule();
      else refresh();
    },pending || data?.pending ? 1800 : 45000);
  }
  async function refresh() {
    clearTimeout(timer);
    const signal=reads.next();
    refreshButton.disabled=true;
    try {
      const next=await ctx.api('sakura.lines',undefined,{signal});
      if(signal.aborted) return;
      data=next;
      error=false;
      if(pending){
        const ack=[next.report?.receipt,...(next.report?.recent || [])].find(r=>r?.request===pending.id);
        if(ack && ack.outcome!=='sending') {
          const ok=['stored','unchanged'].includes(ack.outcome);
          if(ok && selected===pending.route){draft=null;ctx.setDirty(false);}
          message(pending.label+' · '+(receiptLabel[ack.outcome]||'请重新读取'),!ok);
          pending=null;
        }
      }
      if(!data.enabled) {alert.hidden=true;status.textContent='';}
    } catch (e) {
      if (signal.aborted) return;
      error=true;
      if (!data) content.replaceChildren(h('p','alert-banner danger',e.message));
    } finally {
      if(!signal.aborted){
        if(pending && Date.now()>pending.until){pending=null;message(receiptLabel.unknown,true);}
        refreshButton.disabled=false;
        draw();schedule();
      }
    }
  }
  await refresh();
}
