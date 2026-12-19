import { h, state } from '../../api.js';

export const can = name => !!state.operations[name] && state.operations[name].availability !== 'stopped';
export const btn = (label, run, cls='ghost-btn sm') => h('button', { type:'button', class:cls, onClick:run }, label);
export const select = (name, choices) => h('select', { 'aria-label':name },
  ...Object.entries(choices).map(([value, text]) => h('option', { value }, text)));
const date = new Intl.DateTimeFormat('zh-CN', {
  timeZone:'Asia/Shanghai', year:'numeric', month:'2-digit', day:'2-digit', hour12:false,
  hour:'2-digit', minute:'2-digit', second:'2-digit',
});
export const time = seconds => seconds == null ? '长期' : date.format(Number(seconds) * 1000);

export function identity(player) {
  return h('div', 'duty-identity', h('strong', null, player.nickname || player.username || '未命名玩家'),
    h('span', 'mono', [player.uid && 'UID ' + player.uid, player.nickname && player.username].filter(Boolean).join(' · ')));
}

export function dialog(signal, title, ...content) {
  const close = btn('关闭', () => box.close());
  const box = h('dialog', { class:'duty-dialog', 'aria-label':title },
    h('header', 'panel-head', h('h2', null, title), close), ...content);
  const dispose = () => { box.close(); box.remove(); };
  signal.addEventListener('abort', dispose, { once:true });
  box.addEventListener('close', () => {
    signal.removeEventListener('abort', dispose);
    box.remove();
  }, { once:true });
  box.addEventListener('cancel', e => { if (box.inert) e.preventDefault(); });
  document.body.append(box);
  box.showModal();
  return box;
}

// Bookmarks are server cursors, never computed from a UID or an incident ID.
export function pager(reload) {
  const positions = [undefined];
  let next;
  const back = btn('上一页', () => { positions.pop(); reload(); });
  const more = btn('下一页', () => { positions.push(next); reload(); });
  const label = h('span', 'muted-note');
  const bar = h('div', { class:'duty-pager', hidden:true }, label, back, more);
  return {
    bar,
    get before() { return positions.at(-1); },
    reset() { positions.length = 1; bar.hidden = true; },
    update(cursor) {
      next = cursor;
      back.disabled = positions.length === 1;
      more.disabled = next == null;
      label.textContent = '第 ' + positions.length + ' 页';
      bar.hidden = back.disabled && more.disabled;
    },
  };
}
