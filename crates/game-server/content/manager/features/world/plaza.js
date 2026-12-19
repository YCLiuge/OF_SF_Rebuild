import { api, h, beijingOffsetWindow, notify } from '../../api.js';

export async function render({ header, body, ctx, buildTabs, reload, current }) {
  header.replaceChildren(
    h('div', null, h('h1', 'wb-title', '舞台与祈愿树'), h('p', 'wb-sub', '配置罗塔广场海上舞台主题、街机与活动入口矩阵')),
    buildTabs()
  );
  body.replaceChildren(h('p', 'muted-note', '正在读取海上舞台目录与排期…'));
  let catalog, snapshot;
  try {
    [catalog, snapshot] = await Promise.all([
      api('plaza.catalog'),
      api('plaza.get', undefined, { snapshot: true }),
    ]);
  } catch (err) {
    body.replaceChildren(h('div', 'alert-banner danger', err.message));
    return;
  }

  let custom = Object.hasOwn(snapshot.data || {}, 'theme');
  const draft = structuredClone(snapshot.data || {});
  let dirty = false;

  const saveBtn = h('button', { type: 'button', class: 'solid-btn sm', disabled: true, onClick: save }, '保存舞台排期');
  const reloadBtn = h('button', { type: 'button', class: 'ghost-btn sm', onClick: () => { ctx.setDirty(false); reload(); } }, '重新读取');

  function mark() {
    dirty = true;
    saveBtn.disabled = false;
    ctx.setDirty(true, { save, discard: () => { ctx.setDirty(false); reload(); } });
  }

  async function save() {
    saveBtn.disabled = true;
    try {
      if (custom && (!draft.opens_at || !draft.closes_at)) {
        throw Error('自定义舞台须填写完整的开始与结束时间。');
      }
      await api('plaza.set', custom ? draft : {}, { tag: snapshot.tag });
      ctx.setDirty(false);
      notify('罗塔广场海上舞台配置已保存');
      await reload();
    } catch (err) {
      notify(err.message);
      saveBtn.disabled = !dirty;
    }
  }

  header.replaceChildren(
    h('div', null, h('h1', 'wb-title', '舞台与祈愿树'), h('p', 'wb-sub', '配置罗塔广场海上舞台主题、季节街机与活动入口矩阵（切换舞台后玩家重开客户端生效）')),
    buildTabs([reloadBtn, saveBtn])
  );

  const detailHost = h('div');
  const modeBar = h('div', 'panel',
    h('div', 'panel-head',
      h('div', null,
        h('h2', null, '罗塔广场舞台模式'),
        h('span', 'muted-note', '可沿用原表自动日历，或指定任意一期主题舞台与活动入口组合')
      ),
      h('div', 'seg-tabs',
        h('button', {
          type: 'button', class: 'seg-tab', 'aria-selected': String(!custom),
          onClick: () => { if (custom) { custom = false; mark(); renderPlazaBody(); } },
        }, '自动循环排期'),
        h('button', {
          type: 'button', class: 'seg-tab', 'aria-selected': String(custom),
          onClick: () => { if (!custom) { custom = true; mark(); renderPlazaBody(); } },
        }, '自定义海上舞台')
      )
    ),
    detailHost
  );

  function renderPlazaBody() {
    for (const b of modeBar.querySelectorAll('.panel-head .seg-tab')) {
      b.setAttribute('aria-selected', String((b.textContent.includes('自定义')) === custom));
    }
    if (!custom) {
      detailHost.replaceChildren(h('div', 'panel-body', h('p', 'muted-note', '按原表安排舞台，末期结束后回到第一期。')));
      return;
    }
    draft.theme ??= catalog.themes[0]?.id || 1;
    draft.arcade ??= 0;
    draft.activities ??= [];
    if (!draft.opens_at || !draft.closes_at) {
      const [s, e] = beijingOffsetWindow(14);
      draft.opens_at ||= s;
      draft.closes_at ||= e;
    }

    const themeSelect = h('select', { 'aria-label': '舞台外观主题' },
      ...catalog.themes.map(t => h('option', { value: String(t.id) }, `${t.name} (#${t.id})`))
    );
    themeSelect.value = String(draft.theme);
    themeSelect.onchange = () => { draft.theme = Number(themeSelect.value); mark(); };

    const arcadeSelect = h('select', { 'aria-label': '季节街机' },
      h('option', { value: '0' }, '关闭季节街机'),
      ...catalog.arcades.map(a => h('option', { value: String(a.id) }, `${a.name} (#${a.id})`))
    );
    arcadeSelect.value = String(draft.arcade || 0);
    arcadeSelect.onchange = () => { draft.arcade = Number(arcadeSelect.value); mark(); };

    const openInput = h('input', { type: 'datetime-local', class: 'mono', step: '1', required: true, value: draft.opens_at.replace(' ', 'T') });
    const closeInput = h('input', { type: 'datetime-local', class: 'mono', step: '1', required: true, value: draft.closes_at.replace(' ', 'T') });
    const toTs = v => (v ? v.replace('T', ' ') + (v.length === 16 ? ':00' : '') : '');
    openInput.oninput = () => { draft.opens_at = toTs(openInput.value); mark(); };
    closeInput.oninput = () => { draft.closes_at = toTs(closeInput.value); mark(); };

    const conflictBanner = h('div');
    const entranceSearch = h('input', { type: 'search', class: 'grow', placeholder: '搜索广场活动入口名称或编号…' });
    const selectedCount = h('span', 'tag accent mono');
    const matrix = h('div', 'entrance-matrix');
    const actById = new Map(catalog.activities.map(a => [a.id, a]));

    function checkConflicts() {
      selectedCount.textContent = `已勾选 ${draft.activities.length} 项`;
      const chosen = draft.activities.map(id => actById.get(id)).filter(Boolean);
      const warnings = [];
      if (chosen.filter(a => a.kind === 'battle_pass').length > 1) warnings.push('同一舞台排期只能选择 1 期通行证');
      if (chosen.filter(a => a.kind === 'photo_show').length > 1) warnings.push('同一舞台排期只能安排 1 场摄影比赛');
      if (chosen.filter(a => (a.name || '').includes('幽冥庭院')).length > 1) warnings.push('幽冥庭院首期与复刻共用剧情，请仅选其一');
      conflictBanner.replaceChildren(
        ...(warnings.length ? [h('div', 'alert-banner warn', '排期冲突提示：' + warnings.join('；') + '。')] : [])
      );
    }

    function drawMatrix() {
      const q = entranceSearch.value.trim().toLowerCase();
      const list = catalog.activities.filter(a => `${a.name} ${a.id} ${a.opens_at || ''}`.toLowerCase().includes(q));
      matrix.replaceChildren(
        ...(list.length
          ? list.map(a => {
              const cb = h('input', {
                type: 'checkbox', value: String(a.id),
                checked: draft.activities.includes(a.id),
              });
              cb.onchange = () => {
                draft.activities = cb.checked
                  ? [...new Set([...draft.activities, a.id])]
                  : draft.activities.filter(x => x !== a.id);
                checkConflicts();
                mark();
              };
              return h('label', 'entrance-item',
                cb,
                h('span', null,
                  h('strong', null, a.name),
                  h('small', 'mono muted-note', ` #${a.id}${a.opens_at ? ' · ' + a.opens_at.slice(0, 10) : ''}`)
                )
              );
            })
          : [h('p', 'muted-note', '未找到匹配的活动入口。')])
      );
      checkConflicts();
    }

    entranceSearch.oninput = drawMatrix;
    drawMatrix();

    detailHost.replaceChildren(
      h('div', 'panel-body',
        h('div', 'field-grid',
          h('label', 'field', h('span', null, '海上舞台外观主题'), themeSelect),
          h('label', 'field', h('span', null, '广场季节街机'), arcadeSelect),
          h('label', 'field', h('span', null, '开放开始（北京时间）*'), openInput),
          h('label', 'field', h('span', null, '开放结束（北京时间）*'), closeInput)
        ),
        h('div', 'preset-chips',
          h('span', 'muted-note', '快捷排期：'),
          ...[[7, '+7天'], [14, '+14天'], [30, '+30天'], [60, '+60天']].map(([d, label]) =>
            h('button', {
              type: 'button', class: 'ghost-btn xs',
              onClick: () => {
                const [s, e] = beijingOffsetWindow(d);
                draft.opens_at = s; draft.closes_at = e;
                openInput.value = s.replace(' ', 'T');
                closeInput.value = e.replace(' ', 'T');
                mark();
              },
            }, label)
          )
        ),
        h('div', { style: undefined },
          h('div', 'toolbar',
            h('span', 'field-label', '广场活动入口勾选'),
            selectedCount,
            entranceSearch,
            draft.activities.length > 0 && h('button', {
              type: 'button', class: 'ghost-btn xs',
              onClick: () => { draft.activities = []; drawMatrix(); mark(); },
            }, '清空已选')
          ),
          conflictBanner,
          matrix
        )
      )
    );
  }

  renderPlazaBody();
  body.replaceChildren(modeBar);
}
