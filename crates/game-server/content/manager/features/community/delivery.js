import { h, notify } from '../../api.js';

const MiB = 1024 * 1024;
const speed = bytes => Number((bytes / MiB).toFixed(2)) + ' MiB/s';

export function mountDelivery(host, ctx) {
  let draft, latest, timer, generation = 0, paused = true, saving = false;
  const badge = h('span', {class:'tag', role:'status'}, '读取中');
  const rate = h('input', {id:'delivery-speed', type:'number', min:0.25, max:1024, step:0.25, required:true});
  const parallel = h('input', {id:'delivery-slots', type:'number', min:1, max:12, step:1, required:true});
  const hint = h('small'), message = h('p', {class:'delivery-note', role:'status'});
  const save = h('button', {class:'solid-btn', type:'submit', disabled:true}, '应用设置');
  const reset = h('button', {class:'ghost-btn', type:'button', onClick:()=>refresh(true)}, '重读设置');
  const metrics = ['生效上限','实际发送速度','下载占用'].map(title =>
    h('div', null, h('span', null, title), h('strong', null, '—')));
  const presets = [4,16,32,64,128].map(n=>h('button', {type:'button', class:'ghost-btn sm',
    onClick:()=>{rate.value=n; update();}},String(n)));
  const form = h('form', null,
    h('div','panel-body delivery-body',
      h('div','delivery-metrics',metrics),
      h('div','field-grid',
        h('label','field',h('span',null,'总下载上限（MiB/s）'), rate, hint),
        h('label','field',h('span',null,'并发下载数'), parallel,
          h('small',null,'1 至 12。调低后，正在传输的分片会正常完成。'))),
      h('div','preset-chips',h('span',null,'常用上限'),presets),
      message),
    h('div','panel-foot',h('span',null,'安卓与 PC 共用额度，Mod 下载单独计速。'),
      h('div','row-actions',reset,save)));
  form.hidden=true;
  const error=h('div','panel-body', '正在读取内容服务设置…');
  host.replaceChildren(h('div','panel-head', h('h2',null,'游戏文件下载'),badge), error,form);

  function dirty() {
    return draft && (rate.valueAsNumber * MiB !== draft.bytes_per_second || parallel.valueAsNumber !== draft.parallel);
  }
  function update() {
    const conflict = draft && latest && draft.revision !== latest.revision;
    const value=rate.valueAsNumber;
    hint.textContent = rate.validity.valid ? '约 '+Number((value*8.388608).toFixed(1))+' Mbps，总上行请为游戏留出余量。' : '请输入 0.25 至 1024，步长 0.25。';
    for (const btn of presets) btn.setAttribute('aria-pressed',String(value===Number(btn.textContent)));
    save.disabled = saving || conflict || !dirty() || !rate.validity.valid || !parallel.validity.valid;
    reset.disabled = saving;
    message.hidden = !conflict && !dirty();
    message.textContent = conflict ? '服务器设置已变化。请重读设置后再编辑。' : '尚未保存。应用后，正在下载的玩家也会使用新限速。';
  }
  function draw(data,force) {
    if (!data.enabled) {
      form.hidden=true;
      error.hidden=false;
      error.textContent='本区服尚未配置游戏分发控制目录。';
      badge.textContent='未配置';
      return;
    }
    error.hidden=true;
    form.hidden=false;
    latest=data.desired;
    if (force || !dirty()) {
      draft=latest;
      rate.value=draft.bytes_per_second/MiB;
      parallel.value=draft.parallel;
    }
    const s=data.fresh ? data.status : null;
    badge.textContent=data.confirmed ? '已生效' : !s ? '未收到近期回执' : s.read_error ? '内容服务读取失败' : '已保存，等待生效';
    badge.className=data.confirmed ? 'tag ok' : 'tag warn';
    const values=s ? [speed(s.applied.bytes_per_second), speed(s.throughput), s.active+' / '+s.applied.parallel] : ['—','—','—'];
    metrics.forEach((cell,i)=>{cell.lastChild.textContent=values[i];});
    update();
  }
  function schedule(ms) {
    clearTimeout(timer);
    if (!paused && !ctx.signal.aborted) timer=setTimeout(()=>refresh(),ms);
  }
  async function refresh(force=false) {
    if (paused || saving || ctx.signal.aborted || document.hidden) return;
    const id=++generation;
    clearTimeout(timer);
    try {
      const data=await ctx.api('delivery.manage',{action:'status'},{signal:ctx.signal});
      if (id!==generation || ctx.signal.aborted) return;
      draw(data,force);
      if (data.enabled) schedule(data.confirmed ? 4000 : 2000);
    } catch (err) {
      if (id!==generation || ctx.signal.aborted) return;
      badge.textContent='读取失败';
      badge.className='tag danger';
      metrics.forEach(cell=>{cell.lastChild.textContent='—';});
      error.hidden=false;
      error.textContent=err.message;
      schedule(6000);
    }
  }
  form.oninput=update;
  form.onsubmit=async event=>{
    event.preventDefault();
    if (save.disabled || !draft) return;
    ++generation;
    clearTimeout(timer);
    saving=true;
    form.inert=true;
    update();
    try {
      const value=await ctx.api('delivery.manage',{action:'set', expected_revision:draft.revision,
        bytes_per_second:rate.valueAsNumber*MiB, parallel:parallel.valueAsNumber});
      if (!ctx.signal.aborted) draw(value,true);
    } catch (err) {
      if (!ctx.signal.aborted) notify(err.message,5000,'danger');
    } finally {
      saving=false;
      form.inert=false;
      update();
      schedule(1100);
    }
  };
  function pause() {paused=true; ++generation; clearTimeout(timer);}
  document.addEventListener('visibilitychange',()=>{if (!document.hidden) refresh();},{signal:ctx.signal});
  ctx.signal.addEventListener('abort',pause,{once:true});
  return {pause,resume(){paused=false;return refresh();}};
}
