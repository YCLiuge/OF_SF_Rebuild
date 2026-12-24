import { api, h, fmtNum, state, readScope, notify } from './api.js';

export function rewardPicker(channel, onChange = () => {}, opts = {}) {
  const selected = new Map();
  const reads = readScope(opts.signal);
  const hasCatalog = !!state.operations['rewards.catalog'];
  const inventory = channel === 'inventory';
  const action = inventory ? 'accounts.items.mutate' : channel === 'mail' ? 'mail.send' : 'codes.issue';
  const field = state.operations[action]?.inputSchema?.properties?.[inventory ? 'items' : 'rewards'];
  const limit = field?.items?.properties?.quantity?.maximum ?? (channel === 'mail' ? 4294967295 : 1000000);
  const maximum = row => Math.min(row.maximum ?? limit, limit);
  let offset = 0, pageSize = 24, generation = 0, timer = null, rows = [];

  const search = h('input', {
    type: 'search', class: 'grow',
    placeholder: opts.placeholder || '搜索物品名称或编号…', 'aria-label': opts.ariaLabel || '搜索物品名称或编号',
  });
  const groupSelect = h('select', { 'aria-label': '奖励分类' }, h('option', { value: '' }, '全部分类'));
  const cards = h('div', 'picker-grid');
  const pageInfo = h('span', 'muted-note mono');
  const prevBtn = h('button', { type: 'button', class: 'ghost-btn xs', onClick: () => load(offset - pageSize) }, '上一页');
  const nextBtn = h('button', { type: 'button', class: 'ghost-btn xs', onClick: () => load(offset + pageSize) }, '下一页');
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
        'aria-label': `${row.name}数量`,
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
          h('span', 'basket-item-name', `${row.name} `, h('small', 'mono muted-note', `#${id}`)),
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
  function drawCards() {
    cards.replaceChildren();
    if (!rows.length) {
      cards.append(h('p', 'muted-note', '未找到匹配物品。'));
      return;
    }
    for (const row of rows) {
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
            h('small', null, `${row.group} · #${row.id} (≤${fmtNum(row.maximum)})`)
          )
        )
      );
    }
  }

  async function load(start = 0) {
    clearTimeout(timer);
    const serial = ++generation;
    offset = Math.max(0, start);
    prevBtn.disabled = nextBtn.disabled = true;
    pageInfo.textContent = '读取中…';
    try {
      const result = await api('rewards.catalog', {
        channel: inventory ? 'mail' : channel,
        offset,
        group: groupSelect.value || undefined,
        query: search.value.trim() || undefined,
      }, { signal: reads.next() });
      if (serial !== generation || !host.isConnected) return;
      if (groupSelect.options.length === 1) {
        for (const g of result.groups || []) groupSelect.add(new Option(g, g));
      }
      rows = (result.items || []).map(row => ({ ...row, maximum: maximum(row) }));
      pageSize = result.page_size || 24;
      pageInfo.textContent = result.total ? `${offset + 1}–${offset + rows.length} / ${fmtNum(result.total)}` : '0 项';
      prevBtn.disabled = offset === 0;
      nextBtn.disabled = offset + rows.length >= result.total;
      drawCards();
    } catch (err) {
      if (serial !== generation || !host.isConnected) return;
      pageInfo.textContent = '读取失败';
      cards.replaceChildren(h('p', 'alert-banner danger', err.message));
    }
  }

  search.oninput = () => {
    clearTimeout(timer);
    reads.cancel();
    generation++;
    prevBtn.disabled = nextBtn.disabled = true;
    timer = setTimeout(() => { if (host.isConnected) load(0); }, 160);
  };
  groupSelect.onchange = () => load(0);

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

  const host = h('div', 'panel',
    h('div', 'panel-head',
      h('h3', null, opts.title || (channel === 'mail' ? '物品附件选择器' : '兑换码奖励选择器')),
      pageInfo
    ),
    h('div', 'panel-body',
      hasCatalog ? h('div', 'toolbar', search, groupSelect, prevBtn, nextBtn) : manualPicker(),
      hasCatalog && cards,
      channel === 'mail' && h('p', 'muted-note', `领取后同一种可堆叠物品的总数不能超过 ${fmtNum(limit)}。超限时本次领取的邮件都会保留，请消耗部分余额后再领。`),
      h('div', { style: undefined }, basketTitle, basketList)
    )
  );

  renderBasket();
  if (hasCatalog) load(0);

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
    summary: () => [...selected.values()].map(r => `${r.name} × ${r.quantity}`).join('、'),
  };
}
