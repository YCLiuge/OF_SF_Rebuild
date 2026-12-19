import { api, h, notify } from '../../api.js';
import { editorFor } from './editor.js';

export async function renderEventsStudio(host, ctx) {
  host.replaceChildren(h('div', 'wb-header', h('div', null, h('h1', 'wb-title', '活动排期工作台'), h('p', 'wb-sub', '正在加载活动目录与奖励表…'))));
  let catalog, snapshot;
  try {
    [catalog, snapshot] = await Promise.all([
      api('events.catalog'),
      api('events.get', undefined, { snapshot: true }),
    ]);
  } catch (err) {
    host.replaceChildren(h('div', 'alert-banner danger', err.message));
    return;
  }

  let dirty = false;
  const saveBtn = h('button', { type: 'button', class: 'solid-btn sm', disabled: true, onClick: save }, '保存活动排期');
  const resetAllBtn = h('button', {
    type: 'button', class: 'ghost-btn sm',
    onClick: () => {
      if (!window.confirm('清空所有自定义活动覆盖，全部恢复为游戏原表排期？（点击保存后生效）')) return;
      mode.value = 'calendar';
      studio.clearAll();
      changed();
    },
  }, '全部恢复原表');
  const reloadBtn = h('button', { type: 'button', class: 'ghost-btn sm', onClick: () => { ctx.setDirty(false); renderEventsStudio(host, ctx); } }, '重新读取');

  function changed() {
    dirty = true;
    saveBtn.disabled = false;
    ctx.setDirty(true, { save, discard: () => { ctx.setDirty(false); renderEventsStudio(host, ctx); } });
  }
  const mode = h('select', { 'aria-label': '活动开放方式', onChange: changed },
    h('option', { value: 'calendar' }, '原表与自定义排期'),
    h('option', { value: 'permanent' }, '活动、扭蛋与招募常驻'));
  mode.value = snapshot.data.mode || 'calendar';
  const studio = editorFor('events', catalog, snapshot.data, changed);

  async function save() {
    saveBtn.disabled = true;
    try {
      await api('events.set', { ...studio.values(), mode: mode.value }, { tag: snapshot.tag });
      ctx.setDirty(false);
      notify('活动排期配置已保存生效');
      await renderEventsStudio(host, ctx);
    } catch (err) {
      notify(err.message);
      saveBtn.disabled = !dirty;
    }
  }

  host.replaceChildren(
    h('div', 'wb-header',
      h('div', null,
        h('h1', 'wb-title', '活动排期工作台'),
        h('p', 'wb-sub', '统一管理签到、通行证、扭蛋、烟花大会等全部原生活动开关、自定义时段与奖励预览')
      ),
      h('div', 'wb-actions', mode, resetAllBtn, reloadBtn, saveBtn)
    ),
    h('p', 'wb-sub', '常驻模式开放本版本的活动、扭蛋和招募。通行证卡、投稿和共用场景每次使用一个活动档期。切回原表可恢复已保存的排期。'),
    studio.host
  );
}
