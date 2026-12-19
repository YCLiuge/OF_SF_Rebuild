import { api, h, notify, state } from '../../api.js';

export async function render({ header, body, ctx, buildTabs, reload, current }) {
  const heading = h('div', null, h('h1', 'wb-title', '广场烟花'),
    h('p', 'wb-sub', '罗塔花园广场 · 公共频道 · 北京时间（UTC+8）'));
  header.replaceChildren(heading, buildTabs());
  const snapshot = await api('fireworks.get', undefined, { snapshot: true });
  if (!current()) return;
  const config = snapshot.data || {};
  const writable = !!state.operations['fireworks.set'];
  const mode = h('select', { disabled: !writable }, h('option', { value: 'auto' }, '跟随樱花活动'),
    h('option', { value: 'daily' }, '每日定时'), h('option', { value: 'disabled' }, '关闭'));
  mode.value = config.mode || 'auto';
  const rows = [], schedule = h('div', 'show-schedule');
  const error = h('p', { class: 'form-feedback', role: 'alert' });
  const tbody = h('div', 'show-slots');
  const summary = h('p', 'muted-note');
  const saveBtn = h('button', { type: 'submit', class: 'solid-btn sm', form: 'firework-form', disabled: true }, '保存烟花设置');
  const reloadBtn = h('button', {
    type: 'button', class: 'ghost-btn sm', onClick: () => {
      if (ctx.confirmLeave()) discard();
    }
  }, '重新读取');
  const form = h('form', { id: 'firework-form', class: 'panel panel-body' });
  const addBtn = h('button', {
    type: 'button', class: 'ghost-btn sm', onClick: () => {
      const last = rows.at(-1)?.start.value;
      const [hour, minute] = (last || '19:00').split(':');
      const time = String((Number(hour) + 1) % 24).padStart(2, '0') + ':' + minute;
      add({ start: time, minutes: 10 }).focus();
      mark();
    }
  }, '添加时段');
  function add(slot) {
    const start = h('input', { type: 'time', step: 60, required: true, value: slot.start });
    const length = h('input', { type: 'number', min: 1, max: 10, step: 1, required: true, value: slot.minutes });
    const end = h('output', null);
    const item = { start, length, end };
    const remove = h('button', {
      type: 'button', class: 'ghost-btn sm', onClick: () => {
        const index = rows.indexOf(item);
        rows.splice(index, 1); row.remove(); mark();
        (rows[index]?.start || rows.at(-1)?.start || addBtn).focus();
      }
    }, '移除');
    const row = h('div', 'show-slot',
      h('label', 'field', h('span', null, '开始时间'), start),
      h('label', 'field', h('span', null, '时长（分钟）'), length),
      h('label', 'field', h('span', null, '结束时间'), end), ...(writable ? [remove] : []));
    start.readOnly = length.readOnly = !writable;
    rows.push(item); tbody.append(row); return start;
  }
  function draw() {
    const daily = mode.value === 'daily';
    schedule.hidden = !daily;
    summary.hidden = daily;
    summary.textContent = mode.value === 'auto' ? '樱花活动期间，每日 20:00–20:10。' : '烟花放映已关闭。';
    for (const { start, length, end } of rows) {
      start.disabled = length.disabled = !daily;
      const [hour, minute] = start.value.split(':').map(Number);
      const until = hour * 60 + minute + length.valueAsNumber;
      end.textContent = Number.isFinite(until) && length.validity.valid
        ? (until >= 1440 ? '次日 ' : '') + String(Math.floor(until / 60) % 24).padStart(2, '0') + ':' + String(until % 60).padStart(2, '0')
        : '—';
    }
  }
  function discard() { ctx.setDirty(false); reload(); }
  function mark() { error.textContent = ''; draw(); saveBtn.disabled = false; ctx.setDirty(true, { save, discard }); }
  let saving = false;
  async function save() {
    if (saving || !form.reportValidity()) return;
    const windows = rows.map(({ start, length }) => ({ start: start.value, minutes: length.valueAsNumber }));
    if (mode.value === 'daily' && !windows.length) {
      error.textContent = '请添加放映时段，或将放映安排设为关闭。'; addBtn.focus(); return;
    }
    const value = mode.value === 'auto' ? {} : { mode: mode.value };
    if (mode.value === 'daily') Object.assign(value, windows.length === 1 ? windows[0] : { windows });
    saving = true; saveBtn.disabled = true;
    form.inert = true;
    try {
      await api('fireworks.set', value, { tag: snapshot.tag });
      ctx.setDirty(false); notify('广场烟花设置已保存');
      if (current()) await reload();
    } catch (err) { error.textContent = err.message; saveBtn.disabled = false; }
    finally { saving = false; form.inert = false; }
  }
  for (const slot of config.windows || [{ start: config.start || '20:00', minutes: config.minutes ?? 10 }]) add(slot);
  form.addEventListener('input', mark);
  mode.onchange = mark;
  form.onsubmit = e => { e.preventDefault(); save(); };
  schedule.append(tbody, ...(writable ? [addBtn] : []));
  form.append(h('div', 'field-grid', h('label', 'field', h('span', null, '放映安排'), mode)), summary, schedule, error);
  draw();
  header.replaceChildren(heading, buildTabs(writable ? [reloadBtn, saveBtn] : [reloadBtn]));
  body.replaceChildren(form);
}
