import { api, state, h, fmtNum, beijingOffsetWindow, copyText, notify, readScope } from '../../api.js';
import { rewardDetails, rewardPicker } from '../../reward_picker.js';

function randomCode() {
  const alphabet = 'ABCDEFGHJKLMNPQRSTUVWXYZ23456789';
  const bytes = crypto.getRandomValues(new Uint8Array(8));
  return 'OF' + Array.from(bytes, b => alphabet[b % alphabet.length]).join('');
}

function limitInput(value, name) {
  const maximum = state.operations['codes.issue'].inputSchema?.properties?.per_player_limit?.maximum;
  return h('input', { type: 'number', name, class: 'mono', min: 1, max: maximum ?? 10000000,
    step: 1, required: true, value });
}

function quotaInput(value, name) {
  const maximum = state.operations['codes.issue'].inputSchema?.properties?.quota?.maximum;
  return h('input', { type: 'number', name, class: 'mono', min: 0, max: maximum ?? 10000000,
    step: 1, value, required: true });
}

// datetime-local is a Beijing wall clock, independent of the operator's time zone.
function expiryTime(value) {
  return value ? value.replace('T', ' ') + (value.length === 16 ? ':00' : '') : null;
}

function issuer(draft, signal, onIssued) {
  const saved = draft.codes;
  const preview = h('p', 'reward-summary span-2', '尚未选择奖励');
  const picker = rewardPicker('codes', rows => {
    saved.rewards = rows;
    preview.textContent = rows.length ? '每次领取 ' + picker.summary() : '尚未选择奖励';
  }, { signal });
  if (saved.rewards.length) picker.setItems(saved.rewards);
  const codeInput = h('input', {
    type: 'text', name: 'code', class: 'mono', maxLength: 48, required: true, autocomplete: 'off',
    value: saved.code, placeholder: '字母、数字、下划线或短横线', pattern: '[a-zA-Z0-9_\\-]{1,48}',
    title: '口令限 1 至 48 个字母、数字、下划线或短横线',
  });
  const kindSelect = h('select', { name: 'kind' },
    h('option', { value: 'redemption' }, '普通兑换码'),
    h('option', { value: 'inherit' }, '继承奖励码')
  );
  kindSelect.value = saved.kind;
  const quotaField = quotaInput(saved.quota, 'quota');
  const perPlayerInput = limitInput(saved.perPlayer, 'per_player_limit');
  const expiryInput = h('input', { type: 'datetime-local', name: 'expires_at', class: 'mono', step: 1, value: saved.expiry });
  function remember() {
    Object.assign(saved, { code: codeInput.value, kind: kindSelect.value,
      quota: quotaField.value, perPlayer: perPlayerInput.value, expiry: expiryInput.value });
  }
  for (const input of [codeInput, kindSelect, quotaField, perPlayerInput, expiryInput]) {
    input.oninput = input.onchange = remember;
  }

  const issueBtn = h('button', { type: 'submit', class: 'solid-btn sm' }, '签发兑换码');
  const form = h('form', 'panel codes-form',
    h('div', 'panel-head', h('h2', null, '签发新兑换码'),
      h('button', { type: 'button', class: 'ghost-btn sm', onClick: () => {
        codeInput.value = randomCode();
        remember();
        codeInput.focus();
      } }, '随机生成口令')),
    h('div', 'panel-body field-grid',
      h('label', 'field span-2', h('span', null, '兑换口令'), codeInput),
      h('label', 'field span-2', h('span', null, '口令类型'), kindSelect),
      h('label', 'field', h('span', null, '全服总次数'), quotaField,
        h('small', null, '填 0 不限总次数。')),
      h('label', 'field', h('span', null, '每角色领取上限（次）'), perPlayerInput,
        h('small', null, '填 2 或更大整数可重复领取。')),
      h('div', 'field span-2',
        h('label', 'field', h('span', null, '到期时间（北京时间，留空永不过期）'), expiryInput),
        h('div', 'preset-chips',
          ...[7, 30, 90, 0].map(days => h('button', { type: 'button', class: 'ghost-btn xs', onClick: () => {
            expiryInput.value = days ? beijingOffsetWindow(days)[1].replace(' ', 'T') : '';
            remember();
          } }, days ? '+' + days + ' 天' : '永不过期')))), preview),
    h('div', 'panel-foot', h('span', 'muted-note', '每次领取发放一份奖励，计入全服总次数。'), issueBtn)
  );

  form.onsubmit = async event => {
    event.preventDefault();
    if (draft.busy || !form.reportValidity() || !picker.reportValidity()) return;
    const rewards = picker.values();
    if (!rewards.length) {
      notify('请至少选择 1 种兑换码奖励物品');
      return;
    }
    const code = codeInput.value.trim().toUpperCase();
    const quota = quotaField.valueAsNumber;
    const per_player_limit = perPlayerInput.valueAsNumber;
    const expires_at = expiryTime(expiryInput.value);
    const total = quota ? '全服共 ' + fmtNum(quota) + ' 次' : '全服不限总次数';
    const message = ['确认签发' + kindSelect.selectedOptions[0].textContent + '「' + code + '」？',
      total + '，每角色限领 ' + fmtNum(per_player_limit) + ' 次。',
      expires_at ? '截至北京时间 ' + expires_at : '永不过期', '每次领取以下奖励。'].join('\n');
    draft.busy = issueBtn.disabled = form.inert = picker.host.inert = true;
    try {
      if (!await picker.confirm(message, '确认签发') || signal.aborted) return;
      const res = await api('codes.issue', { code, kind: kindSelect.value, quota, per_player_limit, expires_at, rewards }, { signal });
      if (signal.aborted) return;
      notify('兑换码 ' + res.code + ' 已签发');
      codeInput.value = '';
      quotaField.value = '0';
      perPlayerInput.value = '1';
      expiryInput.value = '';
      kindSelect.value = 'redemption';
      remember();
      picker.clear();
      onIssued(res.code);
    } catch (err) {
      if (!signal.aborted) notify(err.message);
    } finally {
      draft.busy = issueBtn.disabled = form.inert = picker.host.inert = false;
    }
  };
  return { host: h('div', { id: 'codes-issuer', class: 'grid-mail' }, form, picker.host), codeInput };
}

const states = {
  active: ['可领取', 'ok'],
  exhausted: ['已领完', 'warn'],
  expired: ['已过期', 'warn'],
  disabled: ['已停用', 'danger'],
};

function copyButton(code) {
  return h('button', { type: 'button', class: 'ghost-btn xs', 'aria-label': '复制口令 ' + code,
    onClick: () => copyText(code, '已复制兑换码 ' + code) }, '复制');
}

function renderBuiltins(section, items, query, noIssued) {
  const matches = items.filter(item => item.code.toUpperCase().includes(query.toUpperCase()))
    .sort((a, b) => Number(b.code === 'OFWEAPONS') - Number(a.code === 'OFWEAPONS'));
  section.hidden = !matches.length;
  if (!matches.length) {
    section.replaceChildren();
    return;
  }
  const preview = matches[0].code === 'OFWEAPONS' ? 'OFWEAPONS · 整套武器' : matches[0].code;
  section.open = noIssued || !!query || section.dataset.expanded === 'true';
  section.replaceChildren(
    h('summary', { onClick: () => { section.dataset.expanded = String(!section.open); } },
      h('span', 'codes-summary', '常驻与内置特殊码',
      h('span', 'muted-note', matches.length + ' 个'), h('span', 'codes-preview', preview))),
    h('div', 'codes-reference-body',
      h('p', 'muted-note', '口令搜索包含内置码，状态筛选仅用于签发记录。'),
      h('div', 'codes-builtins', matches.map(item => h('article', { dataset: { builtin: item.code } },
        h('div', 'codes-builtin-head', h('strong', 'mono', item.code), copyButton(item.code)),
        h('div', 'codes-builtin-title', item.code === 'OFWEAPONS' && h('span', 'tag accent', '整套武器'), item.description),
        h('div', 'muted-note', item.rule),
        h('div', 'codes-builtin-foot',
          item.status === 'shadowed' ? h('span', 'tag warn', '已被同名码覆盖') : h('span', 'tag ok', '生效中'),
          h('span', 'muted-note', item.used == null ? '领取次数未统计' : '累计领取 ' + fmtNum(item.used) + ' 次'))
      ))))
  );
}

function codeItems(row, names, maximums) {
  return Object.entries(row.rewards || {}).map(([id, quantity]) =>
    ({ id: Number(id), name: names[id], quantity, maximum: maximums?.[id] }));
}

function rewardsCell(row, names) {
  return rewardDetails(row.reward_count ?? Object.keys(row.rewards || {}).length,
    () => codeItems(row, names), row.description || '未记录奖励内容');
}

function codeRow(row, names, maximums, withdraw, edit) {
  const [status, tone] = states[row.status] || (row.enabled ? ['已启用', ''] : states.disabled);
  const type = row.kind === 'inherit' ? '继承奖励' : '普通兑换';
  const expiry = row.expires_at || '未设到期时间';
  const editable = row.source === 'issued' && row.revision && ['redemption', 'inherit'].includes(row.kind);
  return h('tr', { dataset: { code: row.code } },
    h('td', 'codes-key',
      h('strong', 'mono', row.code),
      h('span', 'muted-note', type)),
    h('td', 'codes-state',
      h('span', 'tag ' + tone, status),
      h('span', 'muted-note', expiry)),
    h('td', 'codes-limit', h('span', 'mono', fmtNum(row.used)), ' / ', row.quota ? fmtNum(row.quota) : '不限'),
    h('td', 'codes-player', h('div', 'codes-allowance',
      h('span', row.per_player_limit > 1 ? 'tag accent' : '', fmtNum(row.per_player_limit) + ' 次'))),
    h('td', 'codes-contents', rewardsCell(row, names)),
    h('td', 'codes-actions', h('div', 'row-actions', copyButton(row.code),
      editable && state.operations['codes.issue'] && h('button', {
        type: 'button', class: 'ghost-btn xs codes-edit', 'aria-label': '编辑 ' + row.code + ' 设置',
        'aria-haspopup': 'dialog', onClick: () => edit(row, names, maximums),
      }, '编辑设置'),
      row.source === 'issued' && row.status === 'active' && row.enabled && state.operations['codes.withdraw'] && h('button', {
        type: 'button', class: 'danger-btn xs', onClick: event => withdraw(row.code, event.currentTarget),
      }, '停用')))
  );
}

export async function render({ body, draft, signal }) {
  const canList = !!state.operations['codes.list'];
  const canIssue = !!state.operations['codes.issue'];
  const reads = readScope(signal);
  const saved = draft.codes;
  const create = canIssue && issuer(draft, signal, code => {
    if (!canList) return;
    setExpanded(false);
    filter.value = code;
    status.value = '';
    reset();
    filter.focus();
  });
  if (!canList) {
    if (create) body.append(create.host);
    return;
  }

  const toggle = create && h('button', { type: 'button', class: 'solid-btn sm',
    'aria-controls': create.host.id, onClick: () => {
      if (draft.busy) return;
      setExpanded(!saved.expanded);
      if (saved.expanded) create.codeInput.focus();
    } });
  function setExpanded(open) {
    saved.expanded = open;
    create.host.hidden = !open;
    toggle.setAttribute('aria-expanded', String(open));
    toggle.textContent = open ? '收起签发' : '签发新兑换码';
  }
  if (create) setExpanded(saved.expanded || saved.rewards.length > 0);

  const filter = h('input', { type: 'search', maxLength: 48, placeholder: '按口令查找，含内置码', value: saved.query,
    'aria-label': '筛选兑换码', onInput: () => reset(180) });
  const status = h('select', { 'aria-label': '筛选兑换码状态', onChange: () => reset() },
    h('option', { value: '' }, '全部签发状态'),
    ...Object.entries(states).map(([key, [text]]) => h('option', { value: key }, text)));
  status.value = saved.status;
  const clear = h('button', { type: 'button', class: 'ghost-btn sm', onClick: () => {
    filter.value = status.value = '';
    reset();
    filter.focus();
  } }, '清除筛选');
  const tbody = h('tbody');
  const count = h('span', 'muted-note');
  const page = h('span', { class: 'muted-note', role: 'status' });
  const cursors = [''];
  let nextCursor = '', revision = 0, timer;
  const prev = h('button', { type: 'button', class: 'ghost-btn sm', disabled: true, onClick: () => {
    if (cursors.length > 1) { cursors.pop(); load(true); }
  } }, '上一页');
  const next = h('button', { type: 'button', class: 'ghost-btn sm', disabled: true, onClick: () => {
    if (nextCursor) { cursors.push(nextCursor); load(true); }
  } }, '下一页');
  const reference = h('details', { class: 'codes-reference', hidden: true });
  const footer = h('div', 'panel-foot', page, h('div', 'row-actions', prev, next));
  const list = h('section', 'panel codes-list',
    h('div', 'panel-head',
      h('div', 'codes-caption', h('h2', null, '管理台签发记录'), count),
      h('div', 'toolbar codes-filters', filter, status, clear)),
    reference,
    h('div', 'table-wrap', h('table', 'data-table codes-table',
      h('thead', null, h('tr', null, ...['口令 / 类型', '状态 / 到期时间（北京）', '全服已领 / 上限（次）', '每角色上限', '奖励内容', '操作']
        .map(title => h('th', { scope: 'col' }, title)))), tbody)),
    footer);
  body.classList.add('codes-workspace');
  if (create) body.append(h('div', 'codes-heading', h('span', 'muted-note', '可查询已停用和已过期的兑换码。'), toggle), create.host);
  body.append(list);

  function reset(delay = 0) {
    saved.query = filter.value;
    saved.status = status.value;
    cursors.length = 1;
    nextCursor = '';
    count.textContent = '';
    reference.inert = true;
    reads.cancel();
    revision++;
    clearTimeout(timer);
    prev.disabled = next.disabled = tbody.inert = true;
    list.setAttribute('aria-busy', 'true');
    clear.disabled = !filter.value && !status.value;
    page.textContent = '正在查找…';
    if (delay) timer = setTimeout(() => load(), delay);
    else load();
  }
  signal.addEventListener('abort', () => clearTimeout(timer), { once: true });

  function edit(row, names, maximums) {
    if (draft.busy || !canIssue || row.source !== 'issued' || !row.revision) return;
    const lifetime = new AbortController();
    const owner = AbortSignal.any([signal, lifetime.signal]);
    const canToggle = !!state.operations['codes.withdraw'];
    const quota = quotaInput(row.quota, 'new_quota');
    const limit = limitInput(row.per_player_limit, 'new_per_player_limit');
    const expiry = h('input', { type: 'datetime-local', name: 'new_expires_at', class: 'mono', step: 1,
      value: row.expires_at?.replace(' ', 'T') || '' });
    const enabled = h('select', { name: 'new_enabled' }, new Option('启用', 'true'), new Option('停用', 'false'));
    enabled.value = String(row.enabled);
    const status = h('p', { class: 'muted-note span-2', role: 'status' });
    const preview = h('p', 'reward-summary span-2');
    const message = h('p', { class: 'alert-banner danger', role: 'alert', hidden: true });
    const save = h('button', { type: 'submit', class: 'solid-btn sm', form: 'code-settings', disabled: true }, '保存设置');
    const cancel = h('button', { type: 'button', class: 'ghost-btn sm', onClick: () => box.close() }, '取消');
    const type = row.kind === 'inherit' ? '继承奖励码' : '普通兑换码';
    const chosen = codeItems(row, names, maximums);
    let changedRewards = false, stale = false;
    const picker = rewardPicker('codes', items => {
      changedRewards = items.length !== chosen.length || items.some(item => row.rewards?.[item.id] !== item.quantity);
      preview.textContent = items.length ? '每次领取 ' + picker.summary() : '请至少保留 1 种奖励。';
      sync();
    }, { signal: owner, id: 'code-edit', title: '每次领取的奖励' });
    const form = h('form', { id: 'code-settings', class: 'field-grid' },
      h('p', 'span-2', type + ' · 全服已领 ' + fmtNum(row.used) + ' 次'),
      h('label', 'field', h('span', null, '全服总次数'), quota, h('small', null, '填 0 不限总次数。')),
      h('label', 'field', h('span', null, '每角色领取上限（次）'), limit),
      h('label', 'field span-2', h('span', null, '到期时间（北京时间，留空永不过期）'), expiry),
      h('div', 'preset-chips span-2', [7, 30, 90, 0].map(days => h('button', {
        type: 'button', class: 'ghost-btn xs', onClick: () => {
          expiry.value = days ? beijingOffsetWindow(days)[1].replace(' ', 'T') : '';
          sync();
        },
      }, days ? '+' + days + ' 天' : '永不过期'))),
      canToggle && h('label', 'field span-2', h('span', null, '启用状态'), enabled),
      status,
      h('p', 'muted-note span-2', '已领取次数继续计入新上限。不会补发或撤回历史奖励，新奖励仅用于此后符合条件的领取。'),
      preview);
    const box = h('dialog', { class: 'panel codes-settings', 'aria-label': '编辑兑换码设置',
      onCancel: event => { if (draft.busy) event.preventDefault(); } },
      h('header', 'panel-head', h('h2', null, '编辑兑换码设置'), h('strong', 'mono', row.code)),
      h('div', 'panel-body grid-mail', form, picker.host),
      h('footer', 'panel-foot', message, h('div', 'row-actions', cancel, save)));
    const close = () => box.close();
    signal.addEventListener('abort', close, { once: true });
    box.addEventListener('close', () => {
      signal.removeEventListener('abort', close);
      lifetime.abort();
      box.remove();
    }, { once: true });

    function settings() {
      return { code: row.code, revision: row.revision, update_settings: true,
        quota: quota.valueAsNumber, per_player_limit: limit.valueAsNumber,
        expires_at: expiryTime(expiry.value), ...(canToggle ? { enabled: enabled.value === 'true' } : {}) };
    }
    function sync() {
      if (stale) return;
      const values = settings();
      const tooLow = values.quota > 0 && values.quota < row.used;
      quota.setCustomValidity(tooLow ? '总次数不能低于已领取次数，填 0 可取消总次数限制。' : '');
      const expired = values.expires_at && values.expires_at < beijingOffsetWindow(0)[0];
      status.textContent = tooLow ? quota.validationMessage : '保存后状态预计为' +
        ((values.enabled ?? row.enabled) === false ? '停用' : expired ? '已过期' :
          values.quota && values.quota <= row.used ? '已领完' : '可领取') + '。';
      status.classList.toggle('codes-warning', tooLow || !!expired);
      const changed = values.quota !== row.quota || values.per_player_limit !== row.per_player_limit ||
        values.expires_at !== row.expires_at || (canToggle && values.enabled !== row.enabled) || changedRewards;
      save.disabled = !changed || !form.checkValidity();
      message.hidden = true;
    }
    for (const field of [quota, limit, expiry, enabled]) field.oninput = field.onchange = sync;
    form.onsubmit = async event => {
      event.preventDefault();
      if (draft.busy || stale || save.disabled || !form.reportValidity() || !picker.reportValidity()) return;
      const data = settings();
      if (changedRewards) data.rewards = picker.values();
      if (data.rewards?.length === 0 || (!changedRewards && !chosen.length)) {
        message.textContent = '请至少保留 1 种奖励。';
        message.hidden = false;
        return;
      }
      const total = value => value ? fmtNum(value) + ' 次' : '不限';
      const changes = ['确认修改' + type + '「' + row.code + '」？全服已领 ' + fmtNum(row.used) + ' 次。',
        '全服总次数 ' + total(row.quota) + ' → ' + total(data.quota) + '，每角色 ' +
          fmtNum(row.per_player_limit) + ' → ' + fmtNum(data.per_player_limit) + ' 次。',
        '到期时间（北京）' + (row.expires_at || '永久') + ' → ' + (data.expires_at || '永久'),
        status.textContent,
        changedRewards ? '已领记录保留。后续每次奖励由 ' + fmtNum(chosen.length) + ' 种改为以下内容。' :
          '已领记录和每次奖励保持不变。'];
      draft.busy = box.inert = true;
      try {
        if (!await picker.confirm(changes.join('\n'), '确认修改') || owner.aborted) return;
        await api('codes.issue', data, { signal: owner });
        if (signal.aborted) return;
        box.close();
        notify('已更新兑换码 ' + row.code + '。历史领取记录已保留。');
        await load();
        const current = Array.from(tbody.rows).find(tr => tr.dataset.code === row.code);
        (current?.querySelector('.codes-edit') || filter).focus({ preventScroll: true });
      } catch (err) {
        if (owner.aborted) return;
        stale = ['code_settings_changed', 'code_not_editable', 'unknown_code'].includes(err.code);
        message.textContent = stale ? '兑换码已变更，请关闭后重新编辑。' : err.code === 'code_quota_below_used' ?
          '总次数不能低于最新领取次数，请提高额度或填 0。' : err.message;
        message.hidden = false;
        if (stale) {
          save.disabled = true;
          cancel.textContent = '关闭';
          await load();
        }
      } finally {
        draft.busy = box.inert = false;
      }
    };
    picker.setItems(chosen);
    body.append(box);
    box.showModal();
    quota.select();
  }

  async function withdraw(code, button) {
    if (draft.busy || !window.confirm('确认停用兑换码「' + code + '」？停用后玩家将无法继续兑换。')) return;
    button.disabled = draft.busy = true;
    try {
      await api('codes.withdraw', { code }, { signal });
      if (signal.aborted) return;
      notify('已停用兑换码 ' + code);
      await load();
    } catch (err) {
      if (!signal.aborted) notify(err.message);
    } finally {
      button.disabled = draft.busy = false;
    }
  }

  async function load(move = false) {
    if (signal.aborted || !list.isConnected) return;
    clearTimeout(timer);
    const serial = ++revision;
    prev.disabled = next.disabled = tbody.inert = true;
    clear.disabled = !filter.value && !status.value;
    list.setAttribute('aria-busy', 'true');
    page.textContent = '正在加载…';
    try {
      const res = await api('codes.list', { include_names: true, limit: 40, query: filter.value.trim() || undefined,
        status: status.value || undefined, after: cursors.at(-1) || undefined }, { signal: reads.next() });
      if (serial !== revision || signal.aborted || !list.isConnected) return;
      const rows = res.codes;
      if (!rows.length && cursors.length > 1) {
        cursors.pop();
        return load(move);
      }
      if (res.total != null) count.textContent = res.total ? '共 ' + fmtNum(res.total) + ' 个 · 可领取 ' +
        fmtNum(res.enabled) + ' 个' : '';
      renderBuiltins(reference, res.builtin_codes || [], filter.value.trim(), !rows.length && !status.value);
      nextCursor = res.has_more && rows.length ? res.next || rows.at(-1).code : '';
      list.classList.toggle('codes-paged', !!nextCursor || cursors.length > 1);
      footer.hidden = list.querySelector('thead').hidden = !rows.length;
      page.textContent = '第 ' + cursors.length + ' 页 · 本页 ' + rows.length + ' 个';
      tbody.replaceChildren(...(rows.length
        ? rows.map(row => codeRow(row, res.item_names || {}, res.item_maximums, withdraw, edit))
        : [h('tr', null, h('td', { colSpan: 6, class: 'codes-empty muted-note' },
            filter.value || status.value ? '没有符合筛选条件的签发记录。' : '暂未签发兑换码。'))]));
      next.disabled = !nextCursor;
      if (move && list.getBoundingClientRect().top < 0) list.scrollIntoView({ block: 'start' });
    } catch (err) {
      if (serial !== revision || signal.aborted || !list.isConnected) return;
      count.textContent = '';
      reference.hidden = true;
      footer.hidden = false;
      tbody.replaceChildren(h('tr', null, h('td', { colSpan: 6, class: 'codes-empty alert-banner danger' }, err.message)));
      page.replaceChildren(h('button', { type: 'button', class: 'ghost-btn sm', onClick: () => load() }, '重新加载'));
    } finally {
      if (serial === revision) {
        prev.disabled = cursors.length < 2;
        reference.inert = tbody.inert = false;
        list.setAttribute('aria-busy', 'false');
      }
    }
  }
  await load();
}
