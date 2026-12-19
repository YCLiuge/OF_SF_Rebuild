import { api, state, h, copyText, notify, capacityEditorRange } from '../../api.js';

import { RULE_LABELS } from './rule-labels.js';
import { featureAssets } from './feature-assets.js';
export { RULE_LABELS };
export async function renderRealmSettings(host, ctx) {
  host.replaceChildren(h('div', 'wb-header', h('div', null, h('h1', 'wb-title', '区服参数与维护'), h('p', 'wb-sub', '正在加载区服规则与实例状态…'))));
  let st, cap, rulesSnap, rulesCat, resources, resourceCatalog;
  try {
    [st, cap, rulesSnap, rulesCat, resources, resourceCatalog] = await Promise.all([
      api('realm.status'),
      state.operations['capacity.get'] ? api('capacity.get') : Promise.resolve({ limit: 96, used: null }),
      api('rules.get', undefined, { snapshot: true }),
      api('rules.catalog'),
      state.operations['resources.get'] && api('resources.get', undefined, { snapshot: true }),
      state.operations['resources.catalog'] && api('resources.catalog'),
    ]);
  } catch (err) {
    host.replaceChildren(h('div', 'alert-banner danger', err.message));
    return;
  }

  const current = rulesSnap.data || {};
  const changes = {};
  let dirty = false;
  const pointInputs = [];

  /* Section 1: Live Capacity & Lifecycle */
  const limits = capacityEditorRange();
  const capInput = h('input', {
    type: 'number', id: 'field-limit', class: 'mono cap-num-input', min: limits.min, max: limits.max, step: '1',
    value: String(cap.limit ?? current.game_connections ?? 96), required: true,
  });
  const capBtn = h('button', { type: 'submit', class: 'solid-btn sm' }, '更新连接上限');
  const capForm = h('form', 'toolbar',
    capInput,
    ...[96, 512, 2048, 4096, 16384].filter(n => n >= limits.min && n <= limits.max).map(n =>
      h('button', { type: 'button', class: 'ghost-btn xs mono', onClick: () => { capInput.value = String(n); } }, String(n))
    ),
    capBtn
  );
  capForm.onsubmit = async e => {
    e.preventDefault();
    const limit = Number(capInput.value);
    capBtn.disabled = true;
    try {
      await api('capacity.set', { limit });
      notify(`在线最大连接数已即时调整为 ${limit}`);
      await renderRealmSettings(host, ctx);
    } catch (err) {
      notify(err.message);
      capBtn.disabled = false;
    }
  };

  const backupCmd = '.\\ops\\NativeRealm.ps1 -ServerRoot (Get-Location).Path -Action Backup';
  const stopBtn = state.operations['realm.stop'] && st.lifecycle === 'running' && h('button', {
    type: 'button', class: 'danger-btn sm',
    onClick: async () => {
      if (!window.confirm('警告：确认向当前区服发送安全停服指令？\n若未配置守护任务自动拉起，停止后需在宿主机重新启动服务。')) return;
      try {
        await api('realm.stop', {});
        notify('停服指令已送达，区服正在刷盘保存。');
      } catch (err) { notify(err.message); }
    },
  }, '请求安全停服');

  const livePanel = h('section', 'panel',
    h('div', 'panel-head',
      h('div', null,
        h('h2', null, '实时容量控制与实例运维'),
        h('span', 'muted-note', `当前连接：${cap.used ?? 0} / ${cap.limit ?? current.game_connections} · 存储：PostgreSQL`)
      ),
      stopBtn
    ),
    h('div', 'panel-body',
      h('div', 'grid-2',
        h('div', 'field',
          h('span', null, `最大同时连接数（${limits.min}–${limits.max}，在线热生效）`),
          capForm,
          h('small', null, '调低上限不会踢出已在图内的玩家，仅限制超出配额的新连接进入。')
        ),
        h('div', 'field',
          h('span', null, '区服备份（在 Windows 部署根目录的 PowerShell 执行）'),
          h('div', 'cli-box',
            h('span', null, backupCmd),
            h('button', { type: 'button', class: 'ghost-btn xs', onClick: () => copyText(backupCmd, '已复制备份命令') }, '复制')
          ),
          h('small', null, '管理脚本会短暂停服，备份后恢复原运行状态；请提前通知玩家。')
        )
      )
    ),
    h('div', 'panel-foot',
      h('div', 'spec-strip',
        h('span', 'tag mono', `新号起始 UID: ${current.uid_start}`),
        h('span', 'tag mono', `公共频道: ${current.public_min}–${current.public_max}`),
        h('span', 'tag mono', `世界聊天分区: ${current.world_min}–${current.world_max}`)
      )
    )
  );

  let resourcePanel;
  if (resources && resourceCatalog) {
    const versions = resourceCatalog.versions;
    const releaseSelect = h('select', { 'aria-label': 'TapTap 热更新版本' },
      h('option', { value: 'auto' }, '区服默认版本'),
      ...versions.map(v => h('option', { value: v.release, disabled: !v.available },
        v.release + (v.available ? '' : '（待导入）'))));
    releaseSelect.value = resources.data.release;
    const applyBtn = h('button', { type: 'button', class: 'solid-btn sm', onClick: async () => {
      applyBtn.disabled = true;
      try {
        await api('resources.set', { release: releaseSelect.value }, { tag: resources.tag });
        resources = await api('resources.get', undefined, { snapshot: true });
        releaseSelect.value = resources.data.release;
        notify('区服热更新设置已保存');
      } catch (err) { notify(err.message); } finally { applyBtn.disabled = false; }
    } }, '应用版本');
    const source = h('input', { type: 'text', placeholder: '服务器上的原版差量包路径', 'aria-label': '差量包路径' });
    const importVersion = h('select', { 'aria-label': '要导入的资源版本' },
      ...versions.map(v => h('option', { value: v.release }, v.release)));
    const importBtn = h('button', { type: 'button', class: 'ghost-btn sm', onClick: async () => {
      importBtn.disabled = true;
      try {
        await api('resources.import', { release: importVersion.value, file: source.value.trim() });
        const updated = await api('resources.catalog');
        for (const version of updated.versions) {
          const item = Array.from(releaseSelect.options).find(o => o.value === version.release);
          item.disabled = !version.available;
          item.textContent = version.release + (version.available ? '' : '（待导入）');
        }
        notify('原版差量包已校验并导入');
      } catch (err) { notify(err.message); } finally { importBtn.disabled = false; }
    } }, '校验并导入');
    resourcePanel = h('section', 'panel', h('div', 'panel-head', h('h2', null, 'TapTap 国服资源热更新')),
      h('div', 'panel-body',
        h('p', null, '本机网关在下次启动时拉取区服资源。各资源档位统一使用 11 月 7 日的 InjectFix。'),
        h('div', 'toolbar', releaseSelect, applyBtn),
        h('details', null, h('summary', null, '导入历史资源'),
          h('p', null, '使用服务端 resource-pack 从对应原版客户端导出差量包。'),
          h('div', 'toolbar', importVersion, source, importBtn))));
  }

  /* Section 2: Gameplay Rules Schedule Workbench */
  const saveRulesBtn = h('button', { type: 'button', class: 'solid-btn sm', disabled: true, onClick: saveRules }, '保存下次启动参数');
  const reloadRulesBtn = h('button', { type: 'button', class: 'ghost-btn sm', onClick: () => { ctx.setDirty(false); renderRealmSettings(host, ctx); } }, '重置修改');

  function syncDirty() {
    dirty = Object.keys(changes).length > 0;
    saveRulesBtn.disabled = !dirty;
    saveRulesBtn.textContent = dirty ? `保存下次启动参数 (${Object.keys(changes).length} 项变更)` : '保存下次启动参数';
    ctx.setDirty(dirty, { save: saveRules, discard: () => { ctx.setDirty(false); renderRealmSettings(host, ctx); } });
  }

  async function saveRules() {
    if (!Object.keys(changes).length) return;
    if (pointInputs.some(input => !input.reportValidity())) return;
    saveRulesBtn.disabled = true;
    try {
      await api('rules.schedule', changes, { tag: rulesSnap.tag });
      ctx.setDirty(false);
      notify('玩法规则参数已写入，将在区服下次启动时生效');
      await renderRealmSettings(host, ctx);
    } catch (err) {
      notify(err.message);
      saveRulesBtn.disabled = !dirty;
    }
  }

  const ruleGroups = [
    ['家园与公共频道家具规则', [
      ['home_furniture_limit', 'int', 0, 2147483647],
      ['home_furniture_point_limit', 'int', 0, 2147483647],
      ['visitor_furniture_limit', 'int', 0, 10000],
      ['public_furniture_scope', 'enum', [['channel', '按每个频道独立计算'], ['realm', '全区服共享额度']]],
      ['public_furniture_limit', 'int', 0, 10000],
      ['public_furniture_point_limit', 'int', 0, 2147483647],
    ]],
    ['多人组队、钓鱼与探索开关', [
      ['mp_team_members', 'int', 2, 16],
      ['mp_team_limit', 'int', 0, 100000],
      ['mp_team_name_length', 'int', 1, 20],
      ['fishing_min_level', 'int', 1, 10],
      ['starter_teachable_actions', 'enum', [[1, '建角默认全解锁'], [0, '按游戏内持有解锁']]],
      ['enable_collapse_rooms', 'enum', [[0, '关闭'], [1, '开放 /collapse 房间']]],
    ]],
    ['大世界掉落率与副本奖励', [
      ['monster_gift_percent', 'int', 0, 100],
      ['ordinary_ground_drop_percent', 'int', 0, 100],
      ['activity_fragment_percent', 'int', 0, 100],
      ['activity_fragment_quantity', 'int', 0, 10000],
    ]],
  ];

  const cardsContainer = h('div', { style: undefined });
  for (const [groupTitle, specs] of ruleGroups) {
    const grid = h('div', 'field-grid');
    for (const [key, kind, a, b] of specs) {
      const box = h('div', 'rule-field field');
      const diffBadge = h('span', 'tag warn', '已修改');
      diffBadge.hidden = true;
      const setVal = val => {
        if (val === current[key]) delete changes[key];
        else changes[key] = val;
        const mod = Object.hasOwn(changes, key);
        box.classList.toggle('modified', mod);
        diffBadge.hidden = !mod;
        syncDirty();
      };

      let control;
      if (kind === 'enum') {
        control = h('select', { 'aria-label': RULE_LABELS[key] },
          ...a.map(([v, text]) => h('option', { value: String(v) }, text))
        );
        control.value = String(current[key]);
        control.onchange = () => setVal(typeof a[0][0] === 'number' ? Number(control.value) : control.value);
      } else {
        control = h('input', {
          type: 'number', class: 'mono', min: String(a), max: String(b), step: '1',
          value: String(current[key] ?? 0), 'aria-label': RULE_LABELS[key],
        });
        control.oninput = () => {
          if (control.value !== '') setVal(Number(control.value));
        };
        if (key === 'home_furniture_point_limit' || key === 'public_furniture_point_limit') {
          pointInputs.push(control);
          control.required = true;
        }
      }
      box.append(h('span', null, RULE_LABELS[key], diffBadge), control);
      if (key === 'home_furniture_point_limit') {
        box.append(h('p', 'muted-note', '主人和访客共用。0 沿用游戏基础值，另计主人的家园扩容加成。'));
      } else if (key === 'public_furniture_point_limit') {
        box.append(h('p', 'muted-note', '广场和舞台按频道分别累计。0 表示不限。'));
      }
      grid.append(box);
    }

    if (specs.some(([key]) => key === 'public_furniture_point_limit')) {
      grid.append(furnitureOverrides(current, value => {
        if (value === undefined) delete changes.public_furniture_point_overrides;
        else changes.public_furniture_point_overrides = value;
        syncDirty();
      }));
    }

    if (groupTitle.includes('掉落')) {
      /* Dungeon fallback star reward template picker */
      const templates = rulesCat.templates || [];
      const tplBox = h('div', 'rule-field field span-2');
      const tplBadge = h('span', 'tag warn', '已修改');
      tplBadge.hidden = true;
      const tplSearch = h('input', { type: 'search', placeholder: '筛选奖励模板名称或编号…' });
      const tplSelect = h('select', { 'aria-label': RULE_LABELS.dungeon_star_reward_id });
      let selectedTpl = current.dungeon_star_reward_id || 0;

      function drawTpls() {
        const q = tplSearch.value.trim().toLowerCase();
        const matches = templates.filter(t => `${t.name} ${t.id}`.toLowerCase().includes(q)).slice(0, 80);
        const opts = [new Option('0 · 沿用副本原表默认奖励', '0')];
        if (selectedTpl && !matches.some(m => m.id === selectedTpl)) {
          const curMeta = templates.find(t => t.id === selectedTpl);
          opts.push(new Option(`${selectedTpl} · ${curMeta?.name || '当前模板'}`, String(selectedTpl)));
        }
        for (const m of matches) opts.push(new Option(`${m.id} · ${m.name}`, String(m.id)));
        tplSelect.replaceChildren(...opts);
        tplSelect.value = String(selectedTpl);
      }
      tplSearch.oninput = drawTpls;
      tplSelect.onchange = () => {
        selectedTpl = Number(tplSelect.value);
        if (selectedTpl === (current.dungeon_star_reward_id || 0)) delete changes.dungeon_star_reward_id;
        else changes.dungeon_star_reward_id = selectedTpl;
        const mod = Object.hasOwn(changes, 'dungeon_star_reward_id');
        tplBox.classList.toggle('modified', mod);
        tplBadge.hidden = !mod;
        syncDirty();
      };
      drawTpls();
      tplBox.append(
        h('span', null, RULE_LABELS.dungeon_star_reward_id, tplBadge),
        h('div', 'field-grid', tplSearch, tplSelect)
      );
      grid.append(tplBox);
    }

    cardsContainer.append(
      h('section', 'panel rule-group-panel',
        h('div', 'panel-head', h('h3', null, groupTitle)),
        h('div', 'panel-body', grid)
      )
    );
  }

  host.replaceChildren(
    h('div', 'wb-header',
      h('div', null,
        h('h1', 'wb-title', '区服参数与维护'),
        h('p', 'wb-sub', '实时调整在线连接容量，可视化编排家园上限、组队人数、野外掉率等玩法规则')
      ),
      h('div', 'wb-actions', reloadRulesBtn, saveRulesBtn)
    ),
    livePanel,
    ...(resourcePanel ? [resourcePanel] : []),
    ...(resourceCatalog ? [featureAssets(resourceCatalog,ctx)] : []),
    cardsContainer
  );
}

function furnitureOverrides(current, change) {
  const initial = current.public_furniture_point_overrides || {};
  const draft = structuredClone(initial);
  const rows = h('div');
  const maps = { 9999: '公共广场', 1000: '舞台' };
  const field = (title, min, max) => h('input', {
    type: 'number', min, max, step: 1, required: true, 'aria-label': title,
  });
  const scene = h('select', { 'aria-label': '公共地图' },
    ...Object.entries(maps).map(([id, title]) => h('option', { value: id }, title + '（' + id + '）')));
  const channel = field('频道编号', current.public_min ?? 1, current.public_max ?? 4294967295);
  const limit = field('覆盖承载力', 0, 2147483647);
  const action = h('form', 'op-fields',
    h('label', null, '公共地图', scene), h('label', null, '频道编号', channel),
    h('label', null, '覆盖承载力（点）', limit),
    h('div', 'op-submit', h('button', { type: 'submit', class: 'ghost-btn' }, '添加或替换')));
  const numeric = object => Object.entries(object).sort(([a], [b]) => Number(a) - Number(b));
  function update() {
    draw();
    change(JSON.stringify(draft) === JSON.stringify(initial) ? undefined : draft);
  }
  function draw() {
    const body = h('tbody', null, ...numeric(draft).flatMap(([map, entries]) =>
      numeric(entries).map(([room, points]) => h('tr', null,
        h('td', null, maps[map] || map), h('td', null, room), h('td', null, points || '不限'),
        h('td', null, h('button', {
          type: 'button', class: 'ghost-btn xs',
          'aria-label': '移除地图 ' + map + ' 频道 ' + room + ' 的覆盖',
          onClick: () => {
            delete draft[map][room];
            if (!Object.keys(draft[map]).length) delete draft[map];
            update();
          },
        }, '恢复默认'))))));
    rows.replaceChildren(body.childElementCount ? h('div', 'table-wrap', h('table', null,
      h('thead', null, h('tr', null, ...['公共地图', '频道', '承载力（点）', '操作'].map(s => h('th', { scope: 'col' }, s)))),
      body)) : h('p', 'muted-note', '各频道正在使用默认承载力。'));
  }
  action.onsubmit = event => {
    event.preventDefault();
    const map = scene.value, room = channel.valueAsNumber;
    (draft[map] ??= {})[room] = limit.valueAsNumber;
    update();
  };
  draw();
  return h('details', { class: 'span-2', open: Object.keys(initial).length > 0 },
    h('summary', null, '按地图与频道设置承载力'),
    h('p', 'muted-note', '覆盖只对指定地图和频道生效。填写 0 可取消该频道的承载力上限。'),
    rows, action);
}
