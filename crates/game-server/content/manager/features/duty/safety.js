import { h, notify, svgIcon } from '../../api.js';
import { btn, can, dialog } from './common.js';
import { chatFieldsFor, ruleField } from './safety-fields.js';

export async function renderSafety(body, ctx) {
  if (!can('safety.get') || ctx.signal.aborted) return;
  const editable = can('safety.set');
  const note = h('p', { class:'alert-banner danger', role:'alert', hidden:true });
  const panel = h('div', 'safety-panel');
  const reload = btn('重新读取', () => { if (ctx.confirmLeave()) load(); });
  const version = h('span', 'tag');
  const tools = h('div', 'row-actions', version, reload);
  const heading = h('div', 'duty-heading', h('h2', null, '检测阈值'), tools);
  body.replaceChildren(heading, note, panel);

  function display(data) {
    if (!Number.isSafeInteger(data.revision) || !data.rules?.length || !data.chat)
      throw Error('无法核对当前配置，请重新读取。');
    const rows = data.rules.map(rule => ruleField(rule,editable));
    const chat = chatFieldsFor(data.chat,editable);
    const form = h('form', { class:'safety-form', novalidate:true });
    const restore = btn('恢复推荐值', () => {
      for (const field of [...rows, ...chat]) field.restore();
      const { diff } = sync();
      notify(diff.length ? '推荐值已填入，保存后生效。' : '当前配置已是推荐值。', 2800);
    });
    const save = h('button', { type:'submit', class:'solid-btn sm' }, '预览修改');
    const status = h('small', { class:'muted-note', role:'status' });
    const actions = h('div', 'row-actions', status, restore, save);
    let conflicted = false;

    function sync() {
      const rules = rows.map(field => field.read()), settings = chat.map(field => field.read());
      const all = [...rules,...settings];
      const diff = all.map(f => f.diff).filter(Boolean);
      const errors = all.filter(f => f.invalid);
      save.disabled = !diff.length || conflicted;
      status.textContent = conflicted ? '需重新读取' : errors.length ? errors.length + ' 项待修正'
        : diff.length ? diff.length + ' 项有修改' : '已与区服同步';
      if (editable) ctx.setDirty(!!diff.length, { save:preview, discard:() => display(data) });
      return {
        invalid:errors[0]?.invalid, diff,
        payload:{ revision:data.revision, rules:rules.map(f => f.payload), chat:Object.fromEntries(settings.map(f => f.payload)) },
      };
    }

    function preview() {
      if (ctx.signal.aborted || !form.isConnected || !editable) return;
      if (conflicted) { reload.focus(); notify('版本已变化，请重新读取后再编辑。'); return; }
      const { invalid, diff, payload } = sync();
      if (invalid) {
        invalid.focus();
        notify('请先修正标出的输入值。', 3500, 'warn');
        return;
      }
      if (!diff.length) return;
      const submit = btn('确认保存', commit, 'solid-btn');
      const feedback = h('p', { role:'alert', class:'alert-banner danger', hidden:true });
      const changes = h('div', 'safety-diff', ...diff.map(([name, before, after]) =>
        h('div', null, h('strong', null, name), h('span', 'muted-note', before),
          h('span', 'safety-next', '改为 ' + after))));
      const box = dialog(ctx.signal, '确认检测设置',
        h('div', 'panel-body duty-stack',
          h('p', null, '本次修改 ' + diff.length + ' 项，保存后适用于当前区服。'), changes, feedback),
        h('div', 'panel-foot', btn('继续编辑', () => box.close()), submit));
      async function commit() {
        if (box.inert || ctx.signal.aborted) return;
        box.inert = true;
        try {
          const result = await ctx.api('safety.set',payload);
          if (ctx.signal.aborted) return;
          display(result);
          box.close();
          notify('检测阈值与聊天限速已保存。', 3000, 'ok');
        } catch (error) {
          if (ctx.signal.aborted) return;
          const message = error.message;
          if ([409,412].includes(error.status) || error.code === 'config_changed') {
            conflicted = true;
            note.textContent = '其他管理员已更新配置。草稿仍保留，请核对后重新读取最新版本。';
            note.hidden = false;
            box.close();
            sync();
            reload.focus();
          } else {
            feedback.hidden = false;
            feedback.textContent = message;
            feedback.scrollIntoView({block:'nearest'});
          }
        } finally { box.inert = false; }
      }
    }

    const intro = h('div', 'safety-intro',
      svgIcon(['M8 2 3 4v4c0 3 2 5 5 6 3-1 5-3 5-6V4z','M8 5v3M8 10v.3'], 19),
      h('div', null, h('strong', null, '单个统计窗口超限只告警'),
        h('p', null, '只计算发起者发送的请求，不计特效帧数。连续 ' + data.consecutive +
          ' 个窗口达到断线次数，才会断开对应连接。登录只拦截新请求，意外掉线不计入登出。')));
    const limits = h('section', 'safety-section',
      h('div', 'duty-heading', h('h3', null, '请求频率'), h('small','muted-note','按各自窗口内的次数计算')),
      h('div','safety-columns', ...['检测项目','处理方式','告警次数','断线次数','推荐值'].map(t => h('span',null,t))),
      ...rows.map(field => field.node),
      h('details', 'safety-notes', h('summary', null, '查看各类请求的统计范围'),
        h('ul', null,
          h('li', null, '技能只计当前操控角色的释放指令，队友、按住、松开和动画帧都不计。'),
          h('li', null, '每个窗口至少有 10 次独立请求才会计入断线判定。登出和重复发言只告警。'),
          h('li', null, '烟花只统计玩家发起的烟花动作，自动排期播放不计入。'),
          h('li', null, '聊天频率统计原生聊天的发送尝试，包括被拒绝的请求。'),
          h('li', null, 'Mod 统计角色绑定后的消息和表情，家园和船只同步除外。'))));
    const messages = h('section', 'safety-section',
      h('h3', null, '聊天限速'), h('p','muted-note',
        '各频道分别限制发言间隔。重复消息限制只用于世界、附近及受管表情中继，重复发言告警只统计被拒绝的次数。'),
      h('div', 'safety-chat', ...chat.map(field => field.node)));
    version.textContent = (editable ? '版本 ' : '只读 · 版本 ') + data.revision;
    note.hidden = true;
    form.append(intro, messages, limits);
    if (editable) {
      form.append(h('div', 'safety-controls', h('span','muted-note','恢复推荐值只会填入草稿。'), actions));
      form.addEventListener('input',sync);
      form.addEventListener('change',sync);
    }
    form.onsubmit = e => { e.preventDefault(); preview(); };
    panel.replaceChildren(form);
    sync();
  }

  async function load() {
    if (ctx.signal.aborted || reload.disabled) return;
    reload.disabled = true;
    panel.inert = true;
    note.hidden = true;
    try {
      const next = await ctx.api('safety.get', {});
      if (!ctx.signal.aborted) display(next);
    } catch (error) {
      if (ctx.signal.aborted) return;
      note.hidden = false;
      note.textContent = error.message;
      panel.replaceChildren();
      version.textContent = '读取失败';
    } finally {
      panel.inert = false;
      reload.disabled = false;
    }
  }
  await load();
}
