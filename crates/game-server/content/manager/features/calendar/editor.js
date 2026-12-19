import { h, fmtNum, beijingOffsetWindow } from '../../api.js';

export const EVENT_KINDS = {
  daily: '日常', sign_in: '签到', activity_gift: '活动礼包', battle_pass: '通行证', newcomer: '新人',
  photo_show: '摄影比赛', turntable: '扭蛋机', sandbag: '暴打沙袋', anniversary_wish: '周年许愿',
  recall: '好友召回', invite: '邀请活动', koi: '罗塔锦鲤', event_dialogue: '活动剧情', sakura_fireworks: '樱花烟花',
};
function renderTierPreview(rewards, names = {}) {
  if (!rewards?.length) return null;
  return h('div', null,
    h('span', 'field-label', `原表奖励预览（共 ${rewards.length} 档）`),
    h('div', 'tier-list',
      ...rewards.map((r, idx) => {
        const items = r.items || r.a_activity_gift_reward_item || r.full_server_activity_reward_item || r.recall_activity_reward_item || [r];
        const tierName = r.day ? `第 ${r.day} 天` : r.level ? `Lv.${r.level}` : r.tier ? `第 ${r.tier} 档` : `#${idx + 1}`;
        const desc = items
          .filter(i => i.item_i_d || i.ticket)
          .map(i => `${names[i.item_i_d || i.ticket] || ('物品 ' + (i.item_i_d || i.ticket))} × ${fmtNum(i.item_num ?? i.count ?? 1)}`)
          .join('、');
        return h('div', 'tier-row', h('b', null, tierName), h('span', null, desc || '—'));
      })
    )
  );
}

/* Calendar Workbench shared by Events Studio & Blessing Trees */
export function editorFor(group, catalog, snapshotData, onDirty) {
  const isTree = group === 'blessings';
  const key = isTree ? 'trees' : 'events';
  const all = catalog[key] || [];
  const itemNames = catalog.item_names || {};
  const overrides = new Map((snapshotData[key] || []).map(r => [r.id, structuredClone(r)]));
  const byId = new Map(all.map(r => [r.id, r]));

  let selectedId = (snapshotData[key]?.[0]?.id && byId.has(snapshotData[key][0].id)) ? snapshotData[key][0].id : all[0]?.id;

  const searchInput = h('input', {
    type: 'search', class: 'grow',
    placeholder: isTree ? '搜索祈愿树名称、期号或日期…' : '搜索活动名称、玩法分类、编号或日期…',
    'aria-label': '搜索排期项目',
  });
  const kindFilter = !isTree
    ? h('select', { 'aria-label': '活动类型' },
        h('option', { value: '' }, '全部玩法类型'),
        ...[...new Set(all.map(r => r.kind).filter(Boolean))].map(k => h('option', { value: k }, EVENT_KINDS[k] || k))
      )
    : null;
  const scopeFilter = h('select', { 'aria-label': '状态筛选' },
    h('option', { value: 'all' }, '全部期次'),
    h('option', { value: 'override' }, '已自定义覆盖'),
    h('option', { value: 'on' }, '强制开启'),
    h('option', { value: 'off' }, '强制停用')
  );

  const summaryNote = h('span', 'muted-note mono');
  const stream = h('div', { class: 'item-stream', role: 'listbox', 'aria-label': isTree ? '祈愿树列表' : '活动列表' });
  const inspector = h('aside', 'panel inspector-sticky');

  const itemState = id => (!overrides.has(id) ? 'stock' : overrides.get(id).enabled ? 'on' : 'off');
  const dateSpan = r => `${(r.rotation_opens_at || r.opens_at)?.slice(0, 10) || '不限起'} → ${(r.rotation_closes_at || r.closes_at)?.slice(0, 10) || '不限止'}`;

  function renderInspector() {
    const spec = byId.get(selectedId);
    if (!spec) {
      inspector.replaceChildren(h('div', 'panel-body', h('p', 'muted-note', '从左侧列表选择一期进行配置。')));
      return;
    }
    const st = itemState(selectedId);
    const cur = overrides.get(selectedId);
    const kindLabel = isTree ? '祈愿树' : (EVENT_KINDS[spec.kind] || '活动');

    const seg = h('div', 'seg-tabs',
      ...[
        ['stock', '沿用原表日历'],
        ['on', '启用自定义'],
        ['off', '强制停用'],
      ].map(([val, label]) =>
        h('button', {
          type: 'button', class: 'seg-tab', 'aria-selected': String(st === val),
          dataset: { modeVal: val },
          onClick: () => {
            if (val === 'stock') overrides.delete(selectedId);
            else overrides.set(selectedId, { ...(cur || { id: selectedId, opens_at: null, closes_at: null }), enabled: val === 'on' });
            onDirty();
            drawList(false);
          },
        }, label)
      )
    );

    const body = h('div', 'panel-body',
      h('dl', 'kv-list',
        h('div', 'kv-row', h('dt', null, '期次编号 / 类型'), h('dd', 'mono', `#${spec.id} · ${kindLabel}`)),
        h('div', 'kv-row', h('dt', null, '国服原表时间'), h('dd', 'mono', `${spec.opens_at || '不限'} → ${spec.closes_at || '不限'}`)),
        spec.rotation && h('div', 'kv-row', h('dt', null, `第 ${spec.rotation} 轮复刻`),
          h('dd', 'mono', `${spec.rotation_opens_at} → ${spec.rotation_closes_at}`)),
        spec.nodes != null && h('div', 'kv-row', h('dt', null, '兑换节点数'), h('dd', 'mono', `${spec.nodes} 个节点`)),
        spec.currency_ids?.length > 0 && h('div', 'kv-row',
          h('dt', null, '消耗代币'),
          h('dd', null, spec.currency_ids.map(cid => itemNames[cid] || `#${cid}`).join('、'))
        )
      ),
      h('div', 'field', h('span', null, '区服排期策略'), seg)
    );

    if (cur && cur.enabled) {
      const openInput = h('input', {
        type: 'datetime-local', class: 'mono', step: '1',
        value: (cur.opens_at || '').replace(' ', 'T'),
        'aria-label': '自定义开始时间',
      });
      const closeInput = h('input', {
        type: 'datetime-local', class: 'mono', step: '1',
        value: (cur.closes_at || '').replace(' ', 'T'),
        'aria-label': '自定义结束时间',
      });
      const fmtVal = v => (v ? v.replace('T', ' ') + (v.length === 16 ? ':00' : '') : null);
      openInput.oninput = () => { cur.opens_at = fmtVal(openInput.value); onDirty(); };
      closeInput.oninput = () => { cur.closes_at = fmtVal(closeInput.value); onDirty(); };

      const applyPreset = days => {
        if (!days) {
          cur.opens_at = cur.closes_at = null;
          openInput.value = closeInput.value = '';
        } else {
          const [s, e] = beijingOffsetWindow(days);
          cur.opens_at = s; cur.closes_at = e;
          openInput.value = s.replace(' ', 'T');
          closeInput.value = e.replace(' ', 'T');
        }
        onDirty();
      };

      body.append(
        h('div', { class: 'field-grid', style: undefined },
          h('label', 'field', h('span', null, '自定义开始（留空沿用原表）'), openInput),
          h('label', 'field', h('span', null, '自定义结束（留空沿用原表）'), closeInput)
        ),
        h('div', 'preset-chips',
          h('span', 'muted-note', '快捷时段：'),
          ...[[7, '即日起 7 天'], [14, '即日起 14 天'], [30, '即日起 30 天'], [90, '即日起 90 天'], [0, '清空（沿用原表时间）']].map(([d, label]) =>
            h('button', { type: 'button', class: 'ghost-btn xs', onClick: () => applyPreset(d) }, label)
          )
        )
      );

      if (!isTree && spec.kind === 'activity_gift') {
        const giftSelect = h('select', { 'aria-label': '礼包发放方式' },
          h('option', { value: 'stock' }, '沿用原表默认规则'),
          h('option', { value: 'true' }, '按登录天数逐档分阶段发放'),
          h('option', { value: 'false' }, '一次性开放全部档位')
        );
        giftSelect.value = cur.staged_gifts === undefined ? 'stock' : String(cur.staged_gifts);
        giftSelect.onchange = () => {
          if (giftSelect.value === 'stock') delete cur.staged_gifts;
          else cur.staged_gifts = giftSelect.value === 'true';
          onDirty();
        };
        body.append(h('label', 'field', h('span', null, '活动礼包解锁方式'), giftSelect));
      }
    }

    const preview = renderTierPreview(spec.rewards, itemNames);
    if (preview) body.append(preview);

    inspector.replaceChildren(
      h('div', 'panel-head',
        h('h2', null, spec.name),
        st === 'on' ? h('span', 'tag ok', '● 强制开启') : st === 'off' ? h('span', 'tag danger', '○ 强制停用') : h('span', 'tag', '原表排期')
      ),
      body
    );
  }

  function drawList(resetSelection = false) {
    const q = searchInput.value.trim().toLowerCase();
    const kf = kindFilter?.value || '';
    const sf = scopeFilter.value;
    const shown = all.filter(r => {
      if (kf && r.kind !== kf) return false;
      const st = itemState(r.id);
      if (sf === 'override' && !overrides.has(r.id)) return false;
      if ((sf === 'on' || sf === 'off') && st !== sf) return false;
      return [r.name, EVENT_KINDS[r.kind], dateSpan(r), r.id].filter(Boolean).join(' ').toLowerCase().includes(q);
    });

    summaryNote.textContent = `显示 ${shown.length} / ${all.length} 期 · 已自定义 ${overrides.size} 期`;
    if (resetSelection || !shown.some(r => r.id === selectedId)) {
      selectedId = shown[0]?.id;
    }

    stream.replaceChildren();
    if (!shown.length) {
      stream.append(h('div', 'panel-body', h('p', 'muted-note', '没有符合筛选条件的项目。')));
    }
    for (const r of shown) {
      const st = itemState(r.id);
      const rowBtn = h('button', {
        type: 'button', class: 'stream-row', role: 'option',
        dataset: { entryId: String(r.id) },
        'aria-selected': String(r.id === selectedId),
        onClick: () => {
          selectedId = r.id;
          for (const el of stream.querySelectorAll('.stream-row')) {
            el.setAttribute('aria-selected', String(Number(el.dataset.entryId) === selectedId));
          }
          renderInspector();
        },
      },
        h('div', 'stream-row-main',
          h('div', 'stream-row-title',
            h('span', null, r.name),
            h('span', 'mono muted-note', `#${r.id}`)
          ),
          h('div', 'stream-row-sub', `${isTree ? `${r.nodes || 0} 节点` : (EVENT_KINDS[r.kind] || '活动')} · ${dateSpan(r)}`)
        ),
        st === 'on' ? h('span', 'tag ok', '启用') : st === 'off' ? h('span', 'tag danger', '停用') : h('span', 'tag', '原表')
      );
      stream.append(rowBtn);
    }
    renderInspector();
  }

  searchInput.oninput = () => drawList(true);
  if (kindFilter) kindFilter.onchange = () => drawList(true);
  scopeFilter.onchange = () => drawList(true);

  const leftPanel = h('section', 'panel',
    h('div', 'panel-head',
      h('div', 'toolbar', searchInput, kindFilter, scopeFilter),
      summaryNote
    ),
    stream
  );

  drawList(false);
  return {
    host: h('div', 'grid-split', leftPanel, inspector),
    values: () => ({ [key]: [...overrides.values()] }),
    clearAll() { overrides.clear(); onDirty(); drawList(false); },
  };
}
