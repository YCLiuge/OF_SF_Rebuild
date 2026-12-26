import { api, h, fmtNum, state, readScope, notify } from './api.js';

// Client UIAsset quality colors in their original order. Keep a text label
// so that identical names are distinguishable independently of color vision.
const qualityNames = ['灰色', '绿色', '蓝色', '紫色', '橙色'];
const systemNames = { 1: '斩击', 2: '打击', 3: '射击', 4: '魔法', 6: '生活' };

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
    try {
      const result = await api('rewards.catalog', {
        channel, offset, group: group.value || undefined,
        query: search.value.trim().replace(/^#(?=[0-9]+$)/, '') || undefined,
      }, { signal: reads.next() });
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
      const items = result.items.map(row => {
        const gear = result.equipment?.[row.id];
        if (!gear) return row;
        const [system, tier] = gear;
        const quality = qualityNames[tier] ? qualityNames[tier] + '品质' : '品质 ' + tier;
        return { ...row, variant: (systemNames[system] || '特殊') + ' · ' + quality };
      });
      pageSize = result.page_size || 24;
      pages = Math.ceil(result.total / pageSize);
      page.value = String(pages ? offset / pageSize + 1 : 0);
      pageCount.textContent = '/ ' + pages;
      status.textContent = result.total ? `${offset + 1}–${offset + items.length} / ${fmtNum(result.total)}` : '0 项';
      previous.disabled = offset === 0;
      next.disabled = offset + items.length >= result.total;
      page.disabled = pages < 2;
      onPage(items, channel, active);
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
  const limit = field?.items?.properties?.quantity?.maximum ?? (channel === 'mail' ? 4294967295 : 1000000);
  const maximum = row => Math.min(row.maximum ?? limit, limit);
  const cards = h('div', { class: 'picker-grid', role: 'region', tabindex: 0, 'aria-label': '可选物品' });
  const directory = hasCatalog && rewardDirectory(channel, cards, drawCards, opts);
  const basketTitle = h('span', 'field-label');
  const basketList = h('div', 'basket-list');

  function notifyChange() {
    onChange([...selected.values()].map(row => ({ ...row })));
  }

  function getValues() {
    return [...selected.entries()].map(([item, row]) => ({ item: Number(item), quantity: Number(row.quantity) }));
  }

  function renderBasket() {
    const labelBase = opts.basketLabel || (channel === 'mail' ? '已选邮件附件' : '已选兑换奖励');
    basketTitle.textContent = `${labelBase}（${selected.size} / 16）`;
    basketList.replaceChildren();
    if (!selected.size) {
      basketList.append(h('p', 'muted-note', opts.emptyText || (channel === 'mail' ? '未添加附件（允许仅发送纯文本邮件）。' : '请从上方至少勾选 1 种奖励物品。')));
      return;
    }
    for (const [id, row] of selected) {
      const qtyInput = h('input', {
        type: 'number', min: '1', max: row.maximum, step: '1', required: true,
        value: row.quantity, dataset: { count: String(id) },
        'aria-label': `${row.name}数量`, 'aria-describedby': 'basket-item-' + channel + '-' + id,
      });
      qtyInput.oninput = () => {
        row.quantity = qtyInput.value === '' ? '' : qtyInput.valueAsNumber;
        notifyChange();
      };
      const presets = [1, 10, 100, 1000].filter(n => n <= row.maximum);
      const presetBtns = h('div', 'qty-presets',
        ...presets.map(n =>
          h('button', {
            type: 'button', class: 'ghost-btn xs mono',
            onClick: () => { row.quantity = n; qtyInput.value = String(n); notifyChange(); },
          }, `×${n}`)
        ),
        row.maximum > 1 && !presets.includes(row.maximum) && h('button', {
          type: 'button', class: 'ghost-btn xs mono',
          onClick: () => { row.quantity = row.maximum; qtyInput.value = String(row.maximum); notifyChange(); },
        }, '上限')
      );
      basketList.append(
        h('div', 'basket-item',
          h('span', { class: 'basket-item-name', id: 'basket-item-' + channel + '-' + id },
            `${row.name} `, h('small', 'muted-note', [row.variant, '#' + id].filter(Boolean).join(' · '))),
          presetBtns,
          qtyInput,
          h('button', {
            type: 'button', class: 'danger-btn xs', 'aria-label': `移除 ${row.name}`,
            onClick: () => { selected.delete(id); renderBasket(); syncChecks(); notifyChange(); },
          }, '移除')
        )
      );
    }
  }

  function syncChecks() {
    for (const box of cards.querySelectorAll('input[data-item]')) {
      box.checked = selected.has(Number(box.dataset.item));
      box.disabled = !box.checked && selected.size >= 16;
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
        disabled: !selected.has(row.id) && selected.size >= 16,
        dataset: { item: String(row.id) },
      });
      box.onchange = () => {
        if (box.checked) selected.set(row.id, { ...row, quantity: 1 });
        else selected.delete(row.id);
        renderBasket();
        syncChecks();
        notifyChange();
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
      if (selected.has(id)) { basketList.querySelector('[data-count="' + id + '"]').focus(); return; }
      if (selected.size >= 16) { notify('最多可添加 16 种物品。'); return; }
      selected.set(id, { id, name:'物品 ' + id, quantity:1, maximum:limit });
      item.value = '';
      renderBasket();
      notifyChange();
    };
    return h('div', null, form, h('p', 'muted-note', '未获图鉴查询权限。可输入已知物品编号，提交时由服务器检查发放上限。'));
  }

  const host = h('div', 'panel reward-picker',
    h('div', 'panel-head',
      h('h3', null, opts.title || (channel === 'mail' ? '物品附件选择器' : '兑换码奖励选择器'))
    ),
    h('div', 'panel-body',
      hasCatalog ? directory.controls : manualPicker(),
      hasCatalog && cards,
      channel === 'mail' && h('p', 'muted-note', `领取后同一种可堆叠物品的总数不能超过 ${fmtNum(limit)}。超限时本次领取的邮件都会保留，请消耗部分余额后再领。`),
      h('div', { style: undefined }, basketTitle, basketList)
    )
  );

  renderBasket();
  if (hasCatalog) directory.start();

  return {
    host,
    values: getValues,
    reportValidity: () => [...basketList.querySelectorAll('input')].every(input => input.reportValidity()),
    clear() { selected.clear(); renderBasket(); syncChecks(); notifyChange(); },
    setItems(items) {
      selected.clear();
      for (const it of items) {
        if (selected.size >= 16) break;
        selected.set(Number(it.id), {
          id: Number(it.id),
          name: it.name || `物品 ${it.id}`,
          group: it.group || '',
          variant: it.variant || '',
          maximum: maximum(it),
          quantity: it.quantity ?? 1,
        });
      }
      renderBasket();
      syncChecks();
      notifyChange();
    },
    addItem(row, qty = 1) {
      if (!selected.has(row.id) && selected.size >= 16) return false;
      const prev = selected.get(row.id);
      const max = maximum(row);
      const nextQty = Math.min((prev?.quantity || 0) + qty, max);
      selected.set(row.id, { ...row, maximum: max, quantity: nextQty });
      renderBasket();
      syncChecks();
      notifyChange();
      return true;
    },
    summary: () => [...selected.values()].map(r =>
      [r.name, r.variant, '#' + r.id].filter(Boolean).join(' · ') + ' × ' + r.quantity).join('、'),
  };
}
