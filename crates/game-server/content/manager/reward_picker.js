import { api, h, fmtNum, state, readScope, notify } from './api.js';

// Client UIAsset quality colors in their original order. Keep a text label
// so that identical names are distinguishable independently of color vision.
const qualityNames = ['灰色', '绿色', '蓝色', '紫色', '橙色'];
const systemNames = { 1: '斩击', 2: '打击', 3: '射击', 4: '魔法', 6: '生活' };

// Limit rendering, not the number of grants. The same pager lets the operator
// inspect the exact snapshot on the final confirmation and in the history.
function rewardPages(renderRow, editing = false) {
  const size = editing ? 8 : 12;
  let rows = [], page = 0;
  const search = h('input', { type: 'search', placeholder: '按名称、分类或编号查找',
    'aria-label': editing ? '搜索已选物品' : '搜索明细' });
  const status = h('span', { class: 'muted-note', role: 'status' });
  const prev = h('button', { type: 'button', class: 'ghost-btn xs', onClick: () => { page--; draw(); } }, '上一页');
  const next = h('button', { type: 'button', class: 'ghost-btn xs', onClick: () => { page++; draw(); } }, '下一页');
  const jump = h('input', { type: 'text', inputmode: 'numeric', class: 'mono', 'aria-label': editing ? '已选页码' : '明细页码' });
  const pages = h('span', 'muted-note');
  const controls = h('div', 'reward-pages', search, h('div', 'picker-navigation', status,
    h('div', 'picker-pages', prev, jump, pages, next)));
  const list = h('div', editing ? 'basket-list' : 'reward-lines');
  const host = h('div', 'reward-page', controls, list);
  function draw() {
    const query = search.value.trim().toLowerCase();
    const exact = /^#[0-9]+$/.test(query);
    const matches = query ? rows.filter(row => exact ? '#' + row.id === query :
      String(row.id).includes(query) || [row.name, row.group, row.variant].some(value =>
        value?.toLowerCase().includes(query))) : rows;
    const count = Math.ceil(matches.length / size);
    page = Math.max(0, Math.min(page, count - 1));
    const start = page * size;
    controls.hidden = !search.value && rows.length <= size;
    status.textContent = (query ? '匹配 ' : '共 ') + fmtNum(matches.length) + ' 种';
    prev.disabled = !page;
    next.disabled = page + 1 >= count;
    jump.disabled = count < 2;
    jump.value = String(count ? page + 1 : 0);
    pages.textContent = '/ ' + count;
    list.replaceChildren(...matches.slice(start, start + size).map(renderRow));
    if (!matches.length && query) list.append(h('p', 'muted-note', '没有符合条件的物品。'));
    list.scrollTop = 0;
  }
  jump.onchange = () => {
    if (/^[0-9]+$/.test(jump.value.trim())) page = Number(jump.value) - 1;
    draw();
  };
  jump.onkeydown = event => {
    if (event.key === 'Enter') { event.preventDefault(); jump.onchange(); }
  };
  search.oninput = () => { page = 0; draw(); };
  return {
    host, list,
    update(items, focus) {
      rows = items;
      if (!rows.length || focus !== undefined) {
        search.value = '';
        page = focus === undefined ? 0 : Math.floor(rows.findIndex(row => row.id === focus) / size);
      }
      draw();
    },
  };
}

function describe(row) {
  return [row.name, row.variant, '#' + row.id].filter(Boolean).join(' · ') + ' × ' + fmtNum(row.quantity);
}

export function rewardSummary(rows) {
  if (!rows.length) return '';
  const sample = rows.slice(0, 3).map(describe).join('、');
  if (rows.length <= 3) return sample;
  let units = 0;
  for (const row of rows) units += Number.isSafeInteger(row.quantity) && row.quantity > 0 ? row.quantity : NaN;
  return '共 ' + fmtNum(rows.length) + ' 种，' + (Number.isSafeInteger(units) ? '合计 ' + fmtNum(units) + ' 件' : '请核对数量') +
    '。' + sample + ' 等';
}

function reviewList(rows) {
  const pager = rewardPages(row => h('div', 'reward-line', describe(row)));
  pager.update(rows);
  return pager.host;
}

// Instantiate the paged contents only on demand, even for many large batches.
export function rewardDetails(count, getRows, empty) {
  if (!count) return empty;
  if (count <= 2) return getRows().map(describe).join('、');
  const details = h('details', 'reward-details', h('summary', null, '查看 ' + fmtNum(count) + ' 种物品'));
  details.ontoggle = () => {
    details.querySelector('.reward-page')?.remove();
    if (details.open) details.append(reviewList(getRows()));
  };
  return details;
}

function confirmRewards(rows, message, action, signal) {
  if (signal?.aborted) return false;
  const summary = rewardSummary(rows) || '无物品附件';
  if (rows.length <= 16) return window.confirm(message + '\n' + (rows.length ? rows.map(describe).join('、') : summary));
  return new Promise(resolve => {
    const check = h('input', { type: 'checkbox' });
    const confirm = h('button', { type: 'button', class: 'solid-btn sm', disabled: true,
      onClick: () => { if (check.checked) box.close('confirmed'); } }, action);
    const cancel = h('button', { type: 'button', class: 'ghost-btn sm', autofocus: true, onClick: () => box.close() }, '返回修改');
    const box = h('dialog', { class: 'panel reward-review', 'aria-label': '核对批量奖励' },
      h('header', 'panel-head', h('h2', null, '核对批量奖励')),
      h('div', 'panel-body', h('p', 'reward-message', message), h('p', 'reward-summary', summary), reviewList(rows)),
      h('footer', 'panel-foot', h('label', 'reward-ack', check, '已核对发放范围和全部 ' + fmtNum(rows.length) + ' 种物品'),
        h('div', 'row-actions', cancel, confirm)));
    const close = () => box.close();
    check.onchange = () => { confirm.disabled = !check.checked; };
    box.addEventListener('close', () => {
      signal?.removeEventListener('abort', close);
      box.remove();
      resolve(!signal?.aborted && box.returnValue === 'confirmed');
    }, { once: true });
    signal?.addEventListener('abort', close, { once: true });
    document.body.append(box);
    box.showModal();
  });
}

function catalogRows(result) {
  return result.items.map(row => {
    const gear = result.equipment?.[row.id];
    if (!gear) return row;
    const [system, tier] = gear;
    const quality = qualityNames[tier] ? qualityNames[tier] + '品质' : '品质 ' + tier;
    return { ...row, variant: (systemNames[system] || '特殊') + ' · ' + quality };
  });
}

// The reference catalogue and the three grant pickers share search, paging and
// cancellation. Only the reference catalogue can switch channels.
export function rewardDirectory(channel, slot, onPage, opts = {}) {
  const reference = channel === 'all';
  const reads = readScope(opts.signal);
  let offset = 0, pageSize = 24, pages = 0, revision = 0, timer;
  const channels = reference && h('select', { 'aria-label': '适用渠道' },
    new Option('全部物品', 'all'), new Option('邮件可发物品', 'mail'),
    new Option('背包可发物品', 'inventory'), new Option('兑换码可发物品', 'codes'));
  const group = h('select', { 'aria-label': reference ? '物品分类' : '奖励分类' },
    new Option('全部分类', ''));
  const search = h('input', {
    type: 'search', placeholder: opts.placeholder || '搜索物品名称或编号…',
    'aria-label': opts.ariaLabel || '搜索物品名称或编号',
  });
  const status = h('span', { class: 'muted-note mono', 'aria-live': 'polite' });
  const previous = h('button', { type: 'button', class: 'ghost-btn xs', onClick: () => load(offset - pageSize) }, '上一页');
  const next = h('button', { type: 'button', class: 'ghost-btn xs', onClick: () => load(offset + pageSize) }, '下一页');
  const page = h('input', { type: 'text', inputmode: 'numeric', class: 'mono', 'aria-label': '物品页码' });
  const pageCount = h('span', 'mono muted-note');
  const controls = h('div', 'picker-controls',
    h('div', 'picker-filters', channels, group, search),
    h('div', 'picker-navigation', status,
      h('div', 'picker-pages', previous, page, pageCount, next)));

  function jump() {
    const current = offset / pageSize + 1;
    const input = page.value.trim();
    const target = /^[0-9]+$/.test(input) ? Math.max(1, Math.min(pages, Number(input))) : current;
    page.value = String(target);
    if (target !== current) load((target - 1) * pageSize);
  }
  page.onchange = jump;
  page.onkeydown = event => {
    if (event.key === 'Enter') { event.preventDefault(); jump(); }
  };

  function pending() {
    clearTimeout(timer);
    opts.onFilter?.(null);
    previous.disabled = next.disabled = page.disabled = slot.inert = true;
    slot.setAttribute('aria-busy', 'true');
    status.textContent = '读取中…';
    return ++revision;
  }

  async function load(start = 0, reveal = true) {
    // A disabled page field can also fire change when it loses focus.
    offset = Math.max(0, start);
    const serial = pending();
    const active = () => serial === revision && slot.isConnected && !opts.signal?.aborted;
    const filter = { channel, group: group.value || undefined,
      query: search.value.trim().replace(/^#(?=[0-9]+$)/, '') || undefined };
    try {
      const result = await api('rewards.catalog', { ...filter, offset }, { signal: reads.next() });
      if (!active()) return;
      if (group.options.length === 1) {
        for (const [section, entries] of result.sections || []) {
          group.append(h('optgroup', { label: section },
            entries.map(([name, count]) => new Option(name + '（' + fmtNum(count) + '）', name))));
        }
        if (group.options.length === 1) {
          for (const name of result.groups || []) group.add(new Option(name, name));
        }
      }
      const items = catalogRows(result);
      pageSize = result.page_size || 24;
      pages = Math.ceil(result.total / pageSize);
      page.value = String(pages ? offset / pageSize + 1 : 0);
      pageCount.textContent = '/ ' + pages;
      status.textContent = result.total ? `${offset + 1}–${offset + items.length} / ${fmtNum(result.total)}` : '0 项';
      previous.disabled = offset === 0;
      next.disabled = offset + items.length >= result.total;
      page.disabled = pages < 2;
      onPage(items, channel, active);
      opts.onFilter?.(filter, result.total);
      // Never inherit the previous group's internal scroll or an anchored row.
      slot.scrollTop = slot.scrollLeft = 0;
      if (reveal && (document.activeElement === document.body || controls.contains(document.activeElement))) {
        const top = slot.getBoundingClientRect().top;
        const padding = parseFloat(getComputedStyle(document.documentElement).scrollPaddingTop) || 0;
        if (top < padding || top + 100 > window.innerHeight) controls.scrollIntoView({ block: 'start' });
      }
    } catch (err) {
      if (!active()) return;
      status.textContent = '读取失败';
      page.value = pageCount.textContent = '';
      slot.replaceChildren(h('div', 'picker-empty',
        h('p', 'alert-banner danger', err.message),
        h('button', { type: 'button', class: 'ghost-btn sm', onClick: () => load(offset) }, '重试')));
    } finally {
      if (active()) {
        slot.inert = false;
        slot.removeAttribute('aria-busy');
      }
    }
  }

  if (channels) channels.onchange = () => {
    channel = channels.value;
    group.replaceChildren(new Option('全部分类', ''));
    load();
  };
  group.onchange = () => load();
  // Some IMEs send the last input before compositionend. Debounce both sequences.
  function scheduleSearch(event) {
    reads.cancel();
    pending();
    if (!event.isComposing) timer = setTimeout(() => {
      if (slot.isConnected && !opts.signal?.aborted) load();
    }, 160);
  }
  search.addEventListener('input', scheduleSearch);
  search.addEventListener('compositionend', scheduleSearch);
  return { controls, start: () => load(0, false) };
}

export function rewardPicker(channel, onChange = () => {}, opts = {}) {
  const selected = new Map();
  const hasCatalog = !!state.operations['rewards.catalog'];
  const inventory = channel === 'inventory';
  const action = inventory ? 'accounts.items.mutate' : channel === 'mail' ? 'mail.send' : 'codes.issue';
  const field = state.operations[action]?.inputSchema?.properties?.[inventory ? 'items' : 'rewards'];
  const capacity = inventory ? field?.maxItems ?? 16 : Infinity;
  const limit = field?.items?.properties?.quantity?.maximum ?? (channel === 'mail' ? 4294967295 : 1000000);
  const maximum = row => Math.min(row.maximum ?? limit, limit);
  const cards = h('div', { class: 'picker-grid', role: 'region', tabindex: 0, 'aria-label': '可选物品' });
  const basketTitle = h('span', 'field-label');
  const basket = rewardPages(basketRow, true);
  const empty = h('p', 'muted-note', opts.emptyText ||
    (channel === 'mail' ? '未添加附件（允许仅发送纯文本邮件）。' : '请从上方至少勾选 1 种奖励物品。'));
  const bulk = hasCatalog && !inventory && bulkControls();
  const directory = hasCatalog && rewardDirectory(channel, cards, drawCards, { ...opts, onFilter: bulk?.filter });
  const clear = !inventory && h('button', { type: 'button', class: 'danger-btn xs', onClick: () => {
    if (!selected.size || !window.confirm('确认移除已选的全部 ' + fmtNum(selected.size) + ' 种物品？')) return;
    clearItems();
  } }, '清空已选');

  function bulkControls() {
    const reads = readScope(opts.signal);
    let filter, total, pending;
    const current = h('button', { type: 'button', class: 'ghost-btn xs', onClick: () => change(filter) });
    const remove = h('button', { type: 'button', class: 'ghost-btn xs', onClick: () => change(filter, true) });
    const all = h('button', { type: 'button', class: 'ghost-btn xs',
      onClick: () => change({ channel }) }, '全选所有物品');
    const cancel = h('button', { type: 'button', class: 'ghost-btn xs', onClick: () => stop('已取消批量操作。') }, '取消操作');
    const status = h('span', { class: 'muted-note', role: 'status' });
    const host = h('div', 'picker-bulk', h('div', 'preset-chips', current, remove, all, cancel),
      h('span', 'muted-note', '跨页选择，保留已有数量。全选所有物品会忽略分类和搜索。'), status);
    function refresh() {
      const filtered = filter?.group || filter?.query;
      current.hidden = remove.hidden = !filtered;
      current.textContent = filter?.query ? '全选搜索结果' : '全选当前分类';
      remove.textContent = filter?.query ? '取消搜索结果' : '取消当前分类';
      cancel.hidden = !pending;
      all.disabled = !filter || !!pending;
      remove.disabled = !selected.size || !total || all.disabled;
      current.disabled = !total || all.disabled;
      basket.host.inert = !!pending;
      if (clear) clear.disabled = !selected.size || !!pending;
      for (const box of cards.querySelectorAll('input[data-item]')) box.disabled = !!pending;
    }
    function stop(text) {
      reads.cancel();
      pending = null;
      status.textContent = text;
      refresh();
    }
    async function change(scope, removing = false) {
      if (!scope || !filter || pending) return;
      const request = pending = reads.next();
      status.textContent = '正在读取全部匹配物品…';
      refresh();
      try {
        const result = await api('rewards.catalog', { ...scope, bulk: true }, { signal: request });
        if (request.aborted || !host.isConnected) return;
        const items = catalogRows(result);
        const distinct = new Set(items.map(row => row.id));
        if (result.total !== items.length || distinct.size !== items.length ||
            (scope === filter && items.length !== total) ||
            items.some(row => !Number.isSafeInteger(row.id) || row.id < 1 ||
              !Number.isSafeInteger(row.maximum) || row.maximum < 1 || (scope.group && row.group !== scope.group))) {
          throw Error('物品清单不完整或已变化，请重新筛选。');
        }
        const before = selected.size;
        for (const row of items) {
          if (removing) selected.delete(row.id);
          else if (!selected.has(row.id)) selected.set(row.id, { ...row, maximum: maximum(row), quantity: 1 });
        }
        const changed = Math.abs(selected.size - before);
        stop((removing ? '已取消 ' : '已新增 ') + fmtNum(changed) + ' 种。');
        update();
      } catch (err) {
        if (!request.aborted && host.isConnected) stop('批量操作失败。' + err.message);
      }
    }
    return { host, refresh, busy: () => !!pending, cancel: () => stop(''),
      filter(scope, count) {
        filter = scope;
        total = count;
        stop('');
      } };
  }

  function notifyChange() {
    onChange([...selected.values()]);
  }

  function getValues() {
    return [...selected.values()].map(row => ({ item: row.id, quantity: Number(row.quantity) }));
  }

  function renderBasket(focus) {
    const labelBase = opts.basketLabel || (channel === 'mail' ? '已选邮件附件' : '已选兑换奖励');
    basketTitle.textContent = labelBase + '（' + fmtNum(selected.size) + (inventory ? ' / ' + capacity : ' 种') + '）';
    empty.hidden = !!selected.size;
    basket.update([...selected.values()], focus);
    if (clear) clear.disabled = !selected.size;
    if (bulk) bulk.refresh();
  }

  function update(focus) {
    renderBasket(focus);
    syncChecks();
    notifyChange();
  }

  function clearItems() {
    if (bulk) bulk.cancel();
    selected.clear();
    update();
  }

  function focusItem(id) {
    renderBasket(id);
    return basket.list.querySelector('[data-count="' + id + '"]');
  }

  function reportValidity() {
    if (bulk && bulk.busy()) {
      notify('请等待批量选择完成，或先取消操作。');
      return false;
    }
    for (const row of selected.values()) {
      if (!Number.isSafeInteger(row.quantity) || row.quantity < 1 || row.quantity > row.maximum) {
        const input = focusItem(row.id);
        input.focus();
        input.reportValidity();
        return false;
      }
    }
    return true;
  }

  function basketRow(row) {
    const id = row.id;
    const qtyInput = h('input', {
      type: 'number', min: '1', max: row.maximum, step: '1', required: true,
      value: row.quantity, dataset: { count: String(id) },
      'aria-label': row.name + '数量', 'aria-describedby': 'basket-item-' + (opts.id || channel) + '-' + id,
    });
    qtyInput.oninput = () => {
      row.quantity = qtyInput.value === '' ? '' : qtyInput.valueAsNumber;
      notifyChange();
    };
    const presets = [1, 10, 100, 1000].filter(n => n <= row.maximum);
    const extra = row.maximum > 0 && !presets.includes(row.maximum);
    if (extra) presets.push(row.maximum);
    if (row.maximum === 0) qtyInput.setCustomValidity('此物品已不能通过当前渠道发放，请先移除。');
    const presetBtns = row.maximum === 0 ? h('span', 'tag danger', '已不可发，请移除') :
      h('div', 'qty-presets', presets.map(n => h('button', {
      type: 'button', class: 'ghost-btn xs mono',
      onClick: () => { row.quantity = n; qtyInput.value = String(n); notifyChange(); },
    }, extra && n === row.maximum ? '上限' : '×' + n)));
    return h('div', 'basket-item',
      h('span', { class: 'basket-item-name', id: 'basket-item-' + (opts.id || channel) + '-' + id },
        row.name + ' ', h('small', 'muted-note', [row.variant, '#' + id].filter(Boolean).join(' · '))),
      presetBtns, qtyInput,
      h('button', {
        type: 'button', class: 'danger-btn xs', 'aria-label': '移除 ' + row.name,
        onClick: () => { selected.delete(id); update(); },
      }, '移除'));
  }

  function syncChecks() {
    for (const box of cards.querySelectorAll('input[data-item]')) {
      box.checked = selected.has(Number(box.dataset.item));
      box.disabled = !box.checked && selected.size >= capacity;
    }
  }
  function drawCards(rows) {
    cards.replaceChildren();
    if (!rows.length) {
      cards.append(h('p', 'picker-empty muted-note', '未找到匹配物品，请更换分类或搜索词。'));
      return;
    }
    for (const entry of rows) {
      const row = { ...entry, maximum: maximum(entry) };
      const box = h('input', {
        type: 'checkbox',
        checked: selected.has(row.id),
        disabled: !selected.has(row.id) && selected.size >= capacity,
        dataset: { item: String(row.id) },
      });
      box.onchange = () => {
        if (box.checked) selected.set(row.id, { ...row, quantity: 1 });
        else selected.delete(row.id);
        update(box.checked ? row.id : undefined);
      };
      cards.append(
        h('label', 'picker-card',
          box,
          h('span', null,
            h('strong', null, row.name),
            h('small', null, [row.group, row.variant].filter(Boolean).join(' · ')),
            h('small', 'mono', '#' + row.id, ' · ≤' + fmtNum(row.maximum))
          )
        )
      );
    }
  }

  // Issuing mail or codes does not imply access to the searchable catalog.
  // Operators with only write permission can supply known IDs. The server
  // checks eligibility and each item's channel-specific maximum at submission.
  function manualPicker() {
    const item = h('input', { type:'number', min:1, max:4294967295, required:true, placeholder:'物品编号', 'aria-label':'物品编号' });
    const form = h('form', 'toolbar', item, h('button', { type:'submit', class:'ghost-btn sm' }, '添加物品'));
    form.onsubmit = event => {
      event.preventDefault();
      const id = item.valueAsNumber;
      if (selected.has(id)) { focusItem(id).focus(); return; }
      if (selected.size >= capacity) { notify('最多可添加 ' + capacity + ' 种物品。'); return; }
      selected.set(id, { id, name:'物品 ' + id, quantity:1, maximum:limit });
      item.value = '';
      update(id);
    };
    return h('div', null, form, h('p', 'muted-note', '未获图鉴查询权限。可输入已知物品编号，提交时由服务器检查发放上限。'));
  }

  const host = h('div', 'panel reward-picker',
    h('div', 'panel-head',
      h('h3', null, opts.title || (channel === 'mail' ? '物品附件选择器' : '兑换码奖励选择器'))
    ),
    h('div', 'panel-body',
      hasCatalog ? directory.controls : manualPicker(),
      bulk && bulk.host,
      hasCatalog && cards,
      channel === 'mail' && h('p', 'muted-note', `领取后同一种可堆叠物品的总数不能超过 ${fmtNum(limit)}。超限时本次领取的邮件都会保留，请消耗部分余额后再领。`),
      h('div', 'basket-caption', basketTitle, clear), empty, basket.host
    )
  );

  renderBasket();
  if (hasCatalog) directory.start();

  return {
    host,
    values: getValues,
    reportValidity,
    clear: clearItems,
    setItems(items) {
      selected.clear();
      for (const it of items) {
        if (selected.size >= capacity) break;
        selected.set(Number(it.id), {
          id: Number(it.id),
          name: it.name || `物品 ${it.id}`,
          group: it.group || '',
          variant: it.variant || '',
          maximum: maximum(it),
          quantity: it.quantity ?? 1,
        });
      }
      update();
    },
    addItem(row, qty = 1) {
      if (!selected.has(row.id) && selected.size >= capacity) return false;
      const prev = selected.get(row.id);
      const max = maximum(row);
      const nextQty = Math.min((prev?.quantity || 0) + qty, max);
      selected.set(row.id, { ...row, maximum: max, quantity: nextQty });
      update(row.id);
      return true;
    },
    summary: () => rewardSummary([...selected.values()]),
    confirm: (message, action) => confirmRewards([...selected.values()], message, action, opts.signal),
  };
}
