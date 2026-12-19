import { api, h, notify, state } from '../../api.js';

export async function render({ header, body, ctx, buildTabs, current, reload }) {
  const heading = h('div', null, h('h1', 'wb-title', '广场布景'),
    h('p', 'wb-sub', '罗塔花园广场 · 全部公共频道'));
  header.replaceChildren(heading, buildTabs());
  const snapshot = await api('scenery.get', undefined, { snapshot: true });
  if (!current()) return;
  const writable = !!state.operations['scenery.set'];
  const original = snapshot.data.halloween;
  let enabled = original, pending = false;
  const error = h('p', { class: 'form-feedback', role: 'alert' });
  const feedback = h('span', { class: 'muted-note', role: 'status' });
  const change = h('button', {
    class: 'display-switch', role: 'switch', type: 'button', 'aria-label': '万圣节布景',
    onClick() {
      enabled = !enabled;
      error.textContent = '';
      update();
    },
  });
  const apply = h('button', { class: 'solid-btn sm', type: 'button', onClick: save }, '保存布景');
  const refresh = h('button', { class: 'ghost-btn sm', type: 'button', onClick() {
    if (!pending && ctx.confirmLeave()) discard();
  } }, '重新读取');

  function discard() {
    ctx.setDirty(false);
    return reload();
  }
  function update() {
    const dirty = enabled !== original;
    change.setAttribute('aria-checked', String(enabled));
    change.textContent = enabled ? '开启' : '关闭';
    change.disabled = pending || !writable;
    apply.disabled = pending || !dirty;
    refresh.disabled = pending;
    feedback.textContent = pending ? '正在保存…' : dirty
      ? '尚未保存，当前仍为' + (original ? '万圣节布景' : '日常布景')
      : '当前为' + (original ? '万圣节布景' : '日常布景') + (writable ? '' : ' · 只读');
    ctx.setDirty(dirty, { save, discard });
  }
  async function save() {
    if (pending || !writable || enabled === original) return;
    pending = true;
    error.textContent = '';
    update();
    try {
      await api('scenery.set', { halloween: enabled }, { tag: snapshot.tag });
      if (!current()) return;
      notify('广场布景已保存，玩家重启游戏后生效');
      await discard();
    } catch (err) {
      if (!current()) return;
      pending = false;
      error.textContent = err.message;
      update();
    }
  }
  header.replaceChildren(heading, buildTabs(writable ? [refresh, apply] : [refresh]));
  body.replaceChildren(h('section', 'panel',
    h('div', 'panel-head', h('div', null, h('h2', null, '万圣节布景'), feedback), change),
    h('div', 'panel-body',
      h('p', null, '切换喷泉南瓜、幽灵、海滩积木和节日通道。海上舞台、活动排期、玩家家园和手动摆放的家具保持原样。'),
      h('p', 'muted-note', '新版 PC 和安卓客户端下次启动时读取设置。旧版客户端沿用游戏自带的布景。'),
      error)));
  update();
}
