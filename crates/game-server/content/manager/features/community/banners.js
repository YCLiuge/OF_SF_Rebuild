import { h, fmtTime, notify, state } from '../../api.js';

const labels = { pending:'待发送', sending:'发送中', sent:'已发送', cancelled:'已撤销' };
const operationId = () => Array.from(crypto.getRandomValues(new Uint8Array(16)), b => b.toString(16).padStart(2, '0')).join('');

export function mountBanners(host, ctx) {
  const can = name => Boolean(state.operations[name]);
  const history = h('div', 'panel-body');
  let timer, generation = 0, before, retry, warningId, paused = true;
  let request;
  function pause() {
    paused = true;
    clearTimeout(timer);
    request?.abort();
    generation++;
  }
  function resume() {
    paused = false;
    return refresh();
  }
  async function refresh() {
    if (paused || document.hidden || !can('banner.list') || ctx.signal.aborted) return;
    request?.abort();
    request = new AbortController();
    const signal = AbortSignal.any([ctx.signal, request.signal]);
    const current = ++generation;
    clearTimeout(timer);
    try {
      const page = await ctx.api('banner.list', { limit: 6, before }, {signal});
      if (current !== generation || ctx.signal.aborted) return;
      const rows = page.banners.map(row => {
        const at = row.scheduled_for || row.submitted;
        const cancel = h('button', { type:'button', class:'ghost-btn sm', onClick:async () => {
          if (!confirm('撤销这条待发送的横幅？')) return;
          cancel.disabled = true;
          try { await ctx.api('banner.cancel', { id:row.id }); }
          catch (err) { notify(err.message); }
          await refresh();
        } }, '撤销');
        return h('div', 'world-row', h('div', 'world-row-main',
          h('div', 'world-row-title', h('span', 'tag', labels[row.state]), h('strong', null, row.message)),
          h('small', 'muted-note', `${fmtTime(at)} · ${row.actor}${row.state === 'sent' ? ` · ${row.recipients} 个连接已入队，${row.rejected} 个入队失败` : ''}`)),
          row.state === 'pending' && can('banner.cancel') && cancel);
      });
      history.replaceChildren(h('h3', null, '发送记录'), rows.length ? h('div', 'world-rows', ...rows) : h('p','muted-note','暂无横幅记录。'),
        h('div', 'row-actions', h('button', { type:'button', class:'ghost-btn sm', onClick:() => { before = undefined; refresh(); } }, before ? '返回最新' : '刷新记录'),
          page.has_more && h('button', { type:'button', class:'ghost-btn sm', onClick:() => { before = page.banners.at(-1).id; refresh(); } }, '更早记录')));
      const pending = page.banners.filter(x => ['pending','sending'].includes(x.state));
      if (pending.length && !document.hidden) {
        const next = Math.min(...pending.map(x => (x.scheduled_for || 0) * 1000));
        timer = setTimeout(refresh, Math.max(1200, Math.min(30000, next - Date.now() + 500)));
      }
    } catch (err) {
      if (current !== generation || ctx.signal.aborted) return;
      history.replaceChildren(h('p', 'alert-banner danger', err.message), h('button', { type:'button', class:'ghost-btn sm',onClick:refresh }, '重试'));
    }
  }
  if (can('banner.list')) {
    const visibility = () => {
      clearTimeout(timer);
      if (!document.hidden) refresh();
    };
    document.addEventListener('visibilitychange', visibility);
    ctx.onDispose(() => {
      pause();
      document.removeEventListener('visibilitychange', visibility);
    });
  }
  const message = h('input', { type:'text', maxlength:240, required:true, placeholder:'输入玩家在游戏内看到的横幅文字' });
  const mode = h('select', null, h('option',{value:'now'},'立即发送'),h('option',{value:'later'},'定时发送'));
  const date = h('input', {type:'datetime-local', step:60});
  const dateLabel = h('label','field', h('span',null,'发送时间（北京时间）'),date);
  dateLabel.hidden = true;
  mode.onchange = () => { dateLabel.hidden = mode.value !== 'later'; date.required = !dateLabel.hidden; };
  const submit = h('button',{type:'submit',class:'solid-btn sm'},'提交横幅');
  const form = h('form','panel-body',h('div','field-grid',h('label','field span-2',h('span',null,'横幅文字'),message),
    h('label','field',h('span',null,'发送方式'),mode),dateLabel),h('div','row-actions',submit));
  form.onsubmit = async e => {
    e.preventDefault();
    if (submit.disabled) return;
    const payload = {message:message.value.trim()};
    if (!payload.message) { message.focus(); return; }
    if (mode.value === 'later') payload.scheduled_for = Math.floor(Date.parse(`${date.value}+08:00`) / 1000);
    const signature = JSON.stringify(payload);
    if (!retry || retry.signature !== signature) retry = {signature, id:operationId()};
    form.inert = submit.disabled = true;
    try {
      await ctx.api('banner.publish',{...payload,operation_id:retry.id});
      if (ctx.signal.aborted) return;
      notify(mode.value === 'later' ? '已安排定时横幅' : '横幅已提交发送');
      retry = undefined; message.value = ''; before = undefined; await refresh();
    } catch (err) { notify(err.message); }
    finally { form.inert = submit.disabled = false; }
  };
  const warning = h('button', {type:'button',class:'ghost-btn sm',onClick:async () => {
    if (!confirm('向在线玩家发送两分钟更新预告？这一步只发预告。')) return;
    warningId ||= operationId(); warning.disabled = true;
    try {
      const result = await ctx.api('update-warning',{operation_id:warningId});
      notify(`已发布更新预告，当前 ${result.recipients} 个连接，剩余 ${result.remaining_seconds} 秒`);
      warningId = undefined;
    } catch (err) { notify(err.message); }
    finally { warning.disabled = false; }
  }},'发送两分钟更新预告');
  host.replaceChildren(h('div','panel-head',h('h2',null,'游戏内横幅'),can('update-warning') && warning),
    ...(can('banner.publish') ? [form] : []), ...(can('banner.list') ? [history] : []));
  return { pause, resume };
}
