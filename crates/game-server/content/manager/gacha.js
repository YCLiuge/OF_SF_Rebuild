import { api, h, notify } from './api.js';

const PER_PAGE = 18;
const STATUS_LABELS = { on: '已开启', off: '已停用', unset: '未配置' };
const pct = pts => Number((pts / 100).toFixed(2));

export async function renderGachaStudio(host, ctx) {
  host.replaceChildren(
    h('div', 'wb-header', h('div', null, h('h1', 'wb-title', '招募卡池工作台'), h('p', 'wb-sub', '正在加载 113 期卡池目录与概率配置…')))
  );

  let catalog, snapshot;
  try {
    [catalog, snapshot] = await Promise.all([
      api('gacha.catalog'),
      api('gacha.get', undefined, { snapshot: true }),
    ]);
  } catch (err) {
    host.replaceChildren(h('div', 'alert-banner danger', '读取卡池失败：' + err.message));
    return;
  }

  const banners = catalog.banners || [];
  const byId = new Map(banners.map(b => [b.id, b]));
  let baseTag = snapshot.tag;
  let draft = new Map((snapshot.data.pools || []).map(p => [p.id, structuredClone(p)]));
  let dirty = false;
  let selected = banners[0]?.id;
  let page = 0;

  const searchInput = h('input', { type: 'search', class: 'grow', placeholder: '搜索卡池名、UP 探索员、映像或编号…', 'aria-label': '搜索卡池' });
  const kinds = [...new Set(banners.map(b => b.kind).filter(Boolean))];
  const kindSelect = h('select', { 'aria-label': '招募类型' },
    h('option', { value: '' }, '全部类型'),
    ...kinds.map(k => h('option', { value: k }, k))
  );
  const stateSelect = h('select', { 'aria-label': '卡池状态' },
    h('option', { value: '' }, '全部状态'),
    h('option', { value: 'on' }, '已开启'),
    h('option', { value: 'off' }, '已停用'),
    h('option', { value: 'unset' }, '未加入配置')
  );

  const countLabel = h('span', 'muted-note mono');
  const gallery = h('div', 'gacha-gallery');
  const pager = h('div', 'panel-foot');
  const inspector = h('aside', 'panel gacha-inspector');

  const saveBtn = h('button', { type: 'button', class: 'solid-btn sm', disabled: true, onClick: saveAll }, '保存全部修改');
  const reloadBtn = h('button', { type: 'button', class: 'ghost-btn sm', onClick: () => renderGachaStudio(host, ctx) }, '重新读取');

  function poolState(id) {
    if (!draft.has(id)) return 'unset';
    return draft.get(id).enabled ? 'on' : 'off';
  }

  function markDirty(flag = true) {
    dirty = flag;
    saveBtn.disabled = !dirty;
    ctx.setDirty(dirty, { save: saveAll, discard: () => { ctx.setDirty(false); renderGachaStudio(host, ctx); } });
  }

  function validateDraft() {
    for (const cfg of draft.values()) {
      const w = Object.values(cfg.weights || {});
      if (!Number.isInteger(cfg.pity) || cfg.pity < 1 || cfg.pity > 1000) {
        throw Error(`请检查「${byId.get(cfg.id)?.name || cfg.id}」的保底抽数（1–1000）。`);
      }
      if (cfg.sr_pity != null && (!Number.isInteger(cfg.sr_pity) || cfg.sr_pity < 0 || cfg.sr_pity > 1000)) {
        throw Error(`请检查「${byId.get(cfg.id)?.name || cfg.id}」的 SR 保底抽数。`);
      }
      if (w.some(v => !Number.isInteger(v) || v < 0 || v > 10000) || w.reduce((a, b) => a + b, 0) !== 10000) {
        throw Error(`「${byId.get(cfg.id)?.name || cfg.id}」各奖励组概率合计须精确等于 100%。`);
      }
    }
  }

  async function saveAll() {
    try {
      validateDraft();
      saveBtn.disabled = true;
      await api('gacha.set', { pools: [...draft.values()] }, { tag: baseTag });
      ctx.setDirty(false);
      notify('招募卡池与概率配置已保存生效');
      await renderGachaStudio(host, ctx);
    } catch (err) {
      notify(err.message);
      saveBtn.disabled = !dirty;
    }
  }

  async function quickEnable(bannerId, e) {
    e.stopPropagation();
    if (dirty) {
      const preset = draft.get(bannerId) || catalog.presets[bannerId];
      if (preset) {
        draft.set(bannerId, { ...structuredClone(preset), enabled: true });
        selected = bannerId;
        markDirty(true);
        drawGallery(false);
        return;
      }
    }
    const row = byId.get(bannerId);
    if (!window.confirm(`立即在线开启卡池「${row?.name || bannerId}」？`)) return;
    try {
      const updated = await api('gacha.enable', { id: bannerId });
      draft = new Map((updated.pools || []).map(p => [p.id, structuredClone(p)]));
      const fresh = await api('gacha.get', undefined, { snapshot: true });
      baseTag = fresh.tag;
      selected = bannerId;
      notify(`已开启卡池「${row?.name || bannerId}」`);
      drawGallery(false);
    } catch (err) {
      notify(err.message);
    }
  }

  function renderInspector() {
    const row = byId.get(selected);
    if (!row) {
      inspector.replaceChildren(h('div', 'panel-body', h('p', 'muted-note', '点击左侧任意卡池查看与编辑保底及掉率参数。')));
      return;
    }
    const st = poolState(selected);
    const cfg = draft.get(selected);

    const head = h('div', 'panel-head',
      h('div', null,
        h('h2', null, row.name || `卡池 ${row.id}`),
        h('span', 'muted-note', [row.actor, row.edition, row.kind, `#${row.id}`].filter(Boolean).join(' · '))
      ),
      h('span', `tag ${st === 'on' ? 'ok' : st === 'off' ? 'warn' : ''}`, STATUS_LABELS[st])
    );

    const modeSelect = h('select', { 'aria-label': '区服启用状态', dataset: { control: 'mode' } },
      h('option', { value: 'on' }, '开启此卡池'),
      h('option', { value: 'off' }, '停用（保留自定义参数）'),
      h('option', { value: 'unset' }, '移出区服配置')
    );
    modeSelect.value = st;
    modeSelect.onchange = () => {
      if (modeSelect.value === 'unset') {
        draft.delete(selected);
      } else {
        const seed = cfg || catalog.presets[selected];
        if (!seed) {
          notify('该卡池缺少默认模板');
          modeSelect.value = st;
          return;
        }
        draft.set(selected, { ...structuredClone(seed), enabled: modeSelect.value === 'on' });
      }
      markDirty(true);
      drawGallery(false);
    };

    const body = h('div', 'panel-body',
      h('dl', 'kv-list',
        h('div', 'kv-row', h('dt', null, '消耗道具'), h('dd', null, row.ticket_name || '招募券')),
        (row.opening || row.closing) && h('div', 'kv-row', h('dt', null, '原表窗口'), h('dd', 'mono', `${row.opening || '不限'} → ${row.closing || '不限'}`))
      ),
      h('label', 'field', h('span', null, '区服启用状态'), modeSelect)
    );

    if (!cfg) {
      body.append(
        h('p', { class: 'muted-note', style: undefined }, '当前未纳入区服配置。切换上方状态为「开启此卡池」即可载入预设概率并编辑。')
      );
      inspector.replaceChildren(head, body);
      return;
    }

    const pityGrid = h('div', { class: 'field-grid', style: undefined });
    const pityInput = h('input', {
      type: 'number', class: 'mono', min: '1', max: '1000', step: '1',
      value: String(cfg.pity ?? 70), readOnly: selected === 4000,
    });
    pityInput.oninput = () => { cfg.pity = pityInput.value === '' ? null : pityInput.valueAsNumber; markDirty(true); };
    pityGrid.append(h('label', 'field', h('span', null, 'SSR / 最高稀有度保底抽数'), pityInput));

    if (selected === 2000) {
      const srInput = h('input', {
        type: 'number', class: 'mono', min: '0', max: '1000', step: '1',
        value: cfg.sr_pity ?? '', placeholder: '留空不设',
      });
      srInput.oninput = () => {
        if (srInput.value === '') delete cfg.sr_pity;
        else cfg.sr_pity = srInput.valueAsNumber;
        markDirty(true);
      };
      pityGrid.append(h('label', 'field', h('span', null, 'SR 保底抽数'), srInput));
    }

    const rateBox = h('div', 'rate-editor');
    const meter = h('progress', { class: 'rate-meter', max: '10000', value: '0' });
    const sumLine = h('div', 'rate-sum');

    function syncTotal() {
      const pts = Object.values(cfg.weights).reduce((a, b) => a + b, 0);
      const ok = Number.isFinite(pts) && pts === 10000;
      meter.value = Number.isFinite(pts) ? Math.max(0, Math.min(10000, pts)) : 0;
      meter.classList.toggle('under', Number.isFinite(pts) && pts < 10000);
      meter.classList.toggle('over', !Number.isFinite(pts) || pts > 10000);
      sumLine.classList.toggle('invalid', !ok);
      sumLine.replaceChildren(
        h('span', null, ok ? '概率校验通过' : '合计须精确等于 100%'),
        h('span', null, Number.isFinite(pts) ? `${pct(pts)}%` : '格式无效')
      );
    }

    for (const groupKey of row.groups) {
      const gName = row.group_names?.[groupKey] || `奖励组 ${groupKey}`;
      const num = h('input', {
        type: 'number', min: '0', max: '100', step: '0.01', required: true,
        value: String(pct(cfg.weights[groupKey] || 0)), 'aria-label': `${gName}概率百分比`,
      });
      num.oninput = () => {
        cfg.weights[groupKey] = num.validity.valid ? Math.round(num.valueAsNumber * 100) : NaN;
        syncTotal();
        markDirty(true);
      };
      rateBox.append(h('label', 'rate-row', h('span', null, `${gName} (%)`), num));
    }
    syncTotal();

    const preset = catalog.presets?.[selected];
    const resetPresetBtn = preset && h('button', {
      type: 'button', class: 'ghost-btn xs',
      onClick: () => {
        draft.set(selected, { ...structuredClone(preset), enabled: cfg.enabled });
        markDirty(true);
        renderInspector();
      },
    }, '恢复默认保底与概率');

    body.append(
      h('div', { style: undefined }, pityGrid),
      h('div', 'toolbar', h('strong', { class: 'field-label' }, '奖励组掉率分配'), resetPresetBtn),
      rateBox,
      meter,
      sumLine
    );

    inspector.replaceChildren(head, body);
  }

  function drawGallery(resetSelection = false) {
    const term = searchInput.value.trim().toLowerCase();
    const visible = banners.filter(b =>
      (!kindSelect.value || b.kind === kindSelect.value) &&
      (!stateSelect.value || poolState(b.id) === stateSelect.value) &&
      [b.name, b.actor, b.alias, b.edition, b.kind, b.id].filter(Boolean).join(' ').toLowerCase().includes(term)
    );
    const enabledTotal = [...draft.values()].filter(p => p.enabled).length;
    countLabel.textContent = `匹配 ${visible.length} / ${banners.length} 期 · 当前已开启 ${enabledTotal} 期`;

    const maxPage = Math.max(1, Math.ceil(visible.length / PER_PAGE));
    page = Math.min(page, maxPage - 1);
    const slice = visible.slice(page * PER_PAGE, (page + 1) * PER_PAGE);
    if (resetSelection || !visible.some(b => b.id === selected)) {
      selected = slice[0]?.id;
    }

    gallery.replaceChildren();
    if (!slice.length) {
      gallery.append(h('p', 'muted-note', '没有符合筛选条件的卡池。'));
    }
    for (const b of slice) {
      const st = poolState(b.id);
      const card = h('div', {
        class: 'gacha-card', role: 'button', tabIndex: '0',
        dataset: { pool: String(b.id) },
        'aria-pressed': String(b.id === selected),
        onClick: () => {
          selected = b.id;
          for (const el of gallery.querySelectorAll('.gacha-card')) {
            el.setAttribute('aria-pressed', String(Number(el.dataset.pool) === selected));
          }
          renderInspector();
        },
        onKeydown: e => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); card.click(); } },
      },
        h('div', 'gacha-art',
          b.image
            ? h('img', { src: b.image, alt: '', loading: 'lazy', decoding: 'async' })
            : h('span', 'gacha-art-fallback', b.ticket_name || 'RECRUIT'),
          h('span', 'gacha-id-chip', `#${b.id}`)
        ),
        h('div', 'gacha-card-body',
          h('strong', null, b.name || `卡池 ${b.id}`),
          h('span', 'gacha-card-meta', [b.actor, b.edition || b.kind].filter(Boolean).join(' · ') || '常驻招募'),
          h('div', 'gacha-card-foot',
            h('span', `tag ${st === 'on' ? 'ok' : st === 'off' ? 'warn' : ''}`, STATUS_LABELS[st]),
            st !== 'on'
              ? h('button', { type: 'button', class: 'ghost-btn xs', onClick: e => quickEnable(b.id, e) }, '开启')
              : h('span', 'mono muted-note', `${draft.get(b.id)?.pity ?? 70}抽`)
          )
        )
      );
      gallery.append(card);
    }

    pager.hidden = maxPage <= 1;
    pager.replaceChildren(
      h('span', 'muted-note mono', `第 ${page + 1} / ${maxPage} 页`),
      h('div', 'row-actions',
        h('button', { type: 'button', class: 'ghost-btn sm', disabled: page === 0, onClick: () => { page--; drawGallery(false); } }, '上一页'),
        h('button', { type: 'button', class: 'ghost-btn sm', disabled: page >= maxPage - 1, onClick: () => { page++; drawGallery(false); } }, '下一页')
      )
    );

    renderInspector();
  }

  searchInput.oninput = () => { page = 0; drawGallery(true); };
  kindSelect.onchange = () => { page = 0; drawGallery(true); };
  stateSelect.onchange = () => { page = 0; drawGallery(true); };

  const header = h('div', 'wb-header',
    h('div', null,
      h('h1', 'wb-title', '招募卡池工作台'),
      h('p', 'wb-sub', '可视化检索全部 113 期角色/映像/时装卡池，支持单池一键开启及保底、万分比掉率深度调优')
    ),
    h('div', 'wb-actions', reloadBtn, saveBtn)
  );

  const leftPanel = h('section', 'panel',
    h('div', 'panel-head',
      h('div', 'toolbar', searchInput, kindSelect, stateSelect),
      countLabel
    ),
    h('div', 'panel-body', gallery),
    pager
  );

  host.replaceChildren(header, h('div', 'gacha-studio', leftPanel, inspector));
  drawGallery(true);
}
