import { api, state, h, fmtNum, beijingOffsetWindow, copyText, notify, readScope } from '../../api.js';
import { rewardPicker } from '../../reward_picker.js';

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

function issuer(draft, signal, onIssued) {
  const saved = draft.codes;
  const picker = rewardPicker('codes', rows => { saved.rewards = rows; }, { signal });
  if (saved.rewards.length) picker.setItems(saved.rewards);
  const fields = state.operations['codes.issue'].inputSchema?.properties || {};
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
  const quotaInput = h('input', { type: 'number', name: 'quota', class: 'mono', min: 0,
    max: fields.quota?.maximum ?? 10000000, step: 1, value: saved.quota, required: true });
  const perPlayerInput = limitInput(saved.perPlayer, 'per_player_limit');
  const expiryInput = h('input', { type: 'datetime-local', name: 'expires_at', class: 'mono', step: 1, value: saved.expiry });
  function remember() {
    Object.assign(saved, { code: codeInput.value, kind: kindSelect.value,
      quota: quotaInput.value, perPlayer: perPlayerInput.value, expiry: expiryInput.value });
  }
  for (const input of [codeInput, kindSelect, quotaInput, perPlayerInput, expiryInput]) {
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
      h('label', 'field', h('span', null, '全服总次数'), quotaInput,
        h('small', null, '填 0 不限总次数。')),
      h('label', 'field', h('span', null, '每角色领取上限（次）'), perPlayerInput,
        h('small', null, '填 2 或更大整数可重复领取。')),
      h('div', 'field span-2',
        h('label', 'field', h('span', null, '到期时间（北京时间，留空永不过期）'), expiryInput),
        h('div', 'preset-chips',
          ...[7, 30, 90, 0].map(days => h('button', { type: 'button', class: 'ghost-btn xs', onClick: () => {
            expiryInput.value = days ? beijingOffsetWindow(days)[1].replace(' ', 'T') : '';
            remember();
          } }, days ? '+' + days + ' 天' : '永不过期'))))),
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
    const quota = quotaInput.valueAsNumber;
    const per_player_limit = perPlayerInput.valueAsNumber;
    const expiry = expiryInput.value;
    const expires_at = expiry ? expiry.replace('T', ' ') + (expiry.length === 16 ? ':00' : '') : null;
    const total = quota ? '全服共 ' + fmtNum(quota) + ' 次' : '全服不限总次数';
    if (!window.confirm(['确认签发' + kindSelect.selectedOptions[0].textContent + '「' + code + '」？',
      total + '，每角色限领 ' + fmtNum(per_player_limit) + ' 次。',
      expires_at ? '截至北京时间 ' + expires_at : '永不过期', '每次领取 ' + picker.summary()].join('\n'))) return;
    draft.busy = issueBtn.disabled = form.inert = picker.host.inert = true;
    try {
      const res = await api('codes.issue', { code, kind: kindSelect.value, quota, per_player_limit, expires_at, rewards }, { signal });
      if (signal.aborted) return;
      notify('兑换码 ' + res.code + ' 已签发');
      codeInput.value = '';
      quotaInput.value = '0';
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

function rewardsCell(row, names) {
  const entries = Object.entries(row.rewards || {}).map(([id, count]) =>
    (names[id] || '#' + id) + ' × ' + fmtNum(count));
  if (!entries.length) return row.description || '未记录奖励内容';
  if (entries.length < 3) return entries.join('、');
  return h('details', 'codes-rewards',
    h('summary', null, entries[0] + ' 等 ' + entries.length + ' 项'),
    h('ul', null, entries.map(text => h('li', null, text))));
}

function codeRow(row, names, withdraw, edit) {
  const [status, tone] = states[row.status] || (row.enabled ? ['已启用', ''] : states.disabled);
  const type = row.kind === 'inherit' ? '继承奖励' : '普通兑换';
  const expiry = row.expires_at || '未设到期时间';
  const editable = row.source === 'issued' && row.enabled && ['redemption', 'inherit'].includes(row.kind);
  return h('tr', { dataset: { code: row.code } },
    h('td', 'codes-key',
      h('strong', 'mono', row.code),
      h('span', 'muted-note', type)),
    h('td', 'codes-state',
      h('span', 'tag ' + tone, status),
      h('span', 'muted-note', expiry)),
    h('td', 'codes-limit', h('span', 'mono', fmtNum(row.used)), ' / ', row.quota ? fmtNum(row.quota) : '不限'),
    h('td', 'codes-player', h('div', 'codes-allowance',
      h('span', row.per_player_limit > 1 ? 'tag accent' : '', fmtNum(row.per_player_limit) + ' 次'),
      editable && state.operations['codes.issue'] && h('button', {
        type: 'button', class: 'ghost-btn xs codes-edit', 'aria-label': '调整 ' + row.code + ' 每角色领取上限',
        'aria-haspopup': 'dialog', onClick: () => edit(row),
      }, '调整'))),
    h('td', 'codes-contents', rewardsCell(row, names)),
    h('td', 'codes-actions', h('div', 'row-actions', copyButton(row.code),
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

  function edit(row) {
    if (draft.busy) return;
    const input = limitInput(row.per_player_limit, 'new_per_player_limit');
    const save = h('button', { type: 'submit', class: 'solid-btn sm', disabled: true }, '保存上限');
    const message = h('p', { class: 'alert-banner danger', role: 'alert', hidden: true });
    const form = h('form', null,
      h('header', 'panel-head', h('h2', null, '调整每角色领取上限'), h('strong', 'mono', row.code)),
      h('div', 'panel-body',
        h('p', null, '当前每角色限领 ' + fmtNum(row.per_player_limit) + ' 次，全服已领 ' + fmtNum(row.used) + ' 次。'),
        h('label', 'field', h('span', null, '每角色新上限（次）'), input),
        h('p', { class: 'muted-note', id: 'codes-limit-note' },
          '已领取次数继续计入新上限，达到上限的角色无法再领。全服总次数、有效期和奖励内容保持不变。'),
        message),
      h('footer', 'panel-foot',
        h('button', { type: 'button', class: 'ghost-btn sm', onClick: () => box.close() }, '取消'), save));
    const box = h('dialog', { class: 'panel codes-limit-dialog', 'aria-label': '调整每角色领取上限',
      'aria-describedby': 'codes-limit-note', onCancel: event => { if (draft.busy) event.preventDefault(); } }, form);
    box.addEventListener('close', () => box.remove(), { once: true });
    input.oninput = () => {
      message.hidden = true;
      save.disabled = !input.validity.valid || input.valueAsNumber === row.per_player_limit;
    };
    form.onsubmit = async event => {
      event.preventDefault();
      if (draft.busy || save.disabled || !form.reportValidity()) return;
      draft.busy = form.inert = true;
      try {
        await api('codes.issue', { code: row.code, update_limit: true, per_player_limit: input.valueAsNumber }, { signal });
        if (signal.aborted) return;
        box.close();
        notify(row.code + ' 已调整为每角色限领 ' + fmtNum(input.valueAsNumber) + ' 次');
        await load();
        const current = Array.from(tbody.rows).find(tr => tr.dataset.code === row.code);
        current?.querySelector('.codes-edit')?.focus({ preventScroll: true });
      } catch (err) {
        if (!signal.aborted) {
          const stale = err.code === 'code_not_editable';
          message.textContent = stale ? '这个兑换码已停用或不存在，无法调整。' : err.message;
          message.hidden = false;
          if (stale) {
            input.disabled = save.disabled = true;
            await load();
          }
        }
      } finally {
        draft.busy = form.inert = false;
      }
    };
    body.append(box);
    box.showModal();
    input.select();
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
      nextCursor = res.has_more && rows.length ? rows.at(-1).code : '';
      list.classList.toggle('codes-paged', !!nextCursor || cursors.length > 1);
      footer.hidden = list.querySelector('thead').hidden = !rows.length;
      page.textContent = '第 ' + cursors.length + ' 页 · 本页 ' + rows.length + ' 个';
      tbody.replaceChildren(...(rows.length
        ? rows.map(row => codeRow(row, res.item_names || {}, withdraw, edit))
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
