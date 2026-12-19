import { api, h, notify } from '../../api.js';
import { editorFor } from '../calendar/editor.js';

export async function render({ header, body, ctx, buildTabs, reload, current }) {
  header.replaceChildren(
    h('div', null, h('h1', 'wb-title', '舞台与祈愿树'), h('p', 'wb-sub', '正在加载 63 期祈愿树目录…')),
    buildTabs()
  );
  body.replaceChildren(h('p', 'muted-note', '正在读取祈愿树配置…'));
  let catalog, snapshot;
  try {
    [catalog, snapshot] = await Promise.all([
      api('blessings.catalog'),
      api('blessings.get', undefined, { snapshot: true }),
    ]);
  } catch (err) {
    body.replaceChildren(h('div', 'alert-banner danger', err.message));
    return;
  }

  let dirty = false;
  const saveBtn = h('button', { type: 'button', class: 'solid-btn sm', disabled: true, onClick: save }, '保存祈愿树排期');
  const clearBtn = h('button', {
    type: 'button', class: 'ghost-btn sm',
    onClick: () => { if (window.confirm('恢复全部祈愿树为原表排期？（点击保存后生效）')) studio.clearAll(); },
  }, '全部恢复原表');
  const reloadBtn = h('button', { type: 'button', class: 'ghost-btn sm', onClick: () => { ctx.setDirty(false); reload(); } }, '重新读取');

  const studio = editorFor('blessings', catalog, snapshot.data, () => {
    dirty = true;
    saveBtn.disabled = false;
    ctx.setDirty(true, { save, discard: () => { ctx.setDirty(false); reload(); } });
  });

  async function save() {
    saveBtn.disabled = true;
    try {
      await api('blessings.set', studio.values(), { tag: snapshot.tag });
      ctx.setDirty(false);
      notify('祈愿树排期已保存生效');
      await reload();
    } catch (err) {
      notify(err.message);
      saveBtn.disabled = !dirty;
    }
  }

  header.replaceChildren(
    h('div', null, h('h1', 'wb-title', '舞台与祈愿树'), h('p', 'wb-sub', '独立复开或关闭全部 63 期祈愿树（911 个兑换节点），支持原表兑换奖励预览')),
    buildTabs([clearBtn, reloadBtn, saveBtn])
  );
  body.replaceChildren(studio.host);
}
