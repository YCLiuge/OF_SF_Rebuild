import { api, state, h, fmtNum, notify, readScope } from '../../api.js';

export async function render({ body, draft, navigate, signal }) {
  const reads = readScope(signal);
  let channel = 'mail', offset = 0;
  let generation = 0, timer;
  const chSelect = h('select', { 'aria-label': '适用渠道' },
    h('option', { value: 'mail' }, '邮件可发物品'),
    h('option', { value: 'codes' }, '兑换码可发物品')
  );
  const grpSelect = h('select', { 'aria-label': '物品分类' }, h('option', { value: '' }, '全部分类'));
  const qInput = h('input', { type: 'search', class: 'grow', placeholder: '输入物品中文名或数字模板 ID…' });
  const tableSlot = h('div');
  const footSlot = h('div', 'panel-foot');

  const panel = h('section', 'panel',
    h('div', 'panel-head',
      h('div', 'toolbar', chSelect, grpSelect, qInput),
      (state.operations['mail.send'] || state.operations['codes.issue']) &&
        h('span', 'muted-note', '选择物品可直接加入已获授权的草稿')
    ),
    tableSlot,
    footSlot
  );
  body.replaceChildren(panel);

  async function addToDraft(target, item, button) {
    const revision = generation;
    button.disabled = true;
    try {
      if (target !== channel) {
        const found = await api('rewards.catalog', { channel: target, query: String(item.id) }, {signal});
        if (revision !== generation || !button.isConnected) return;
        item = found.items?.find(row => row.id === item.id);
        if (!item) {
          notify(target === 'mail' ? '该物品不能作为邮件附件。' : '该物品不能作为兑换码奖励。');
          return;
        }
      }
      const { rewards } = draft[target];
      if (!rewards.some(row => row.id === item.id)) {
        if (rewards.length >= 16) {
          notify('草稿中已有 16 种物品，请先移除一种。');
          return;
        }
        rewards.push({ ...item, quantity: 1 });
      }
      navigate(target);
    } catch (error) {
      if (button.isConnected) notify(error.message);
    } finally {
      button.disabled = false;
    }
  }

  async function load() {
    clearTimeout(timer);
    const revision = ++generation;
    tableSlot.inert = footSlot.inert = true;
    try {
      const res = await api('rewards.catalog', {
        channel,
        group: grpSelect.value || undefined,
        query: qInput.value.trim() || undefined,
        offset,
      }, { signal: reads.next() });
      if (revision !== generation || !panel.isConnected) return;
      if (grpSelect.options.length === 1) {
        for (const g of res.groups || []) grpSelect.add(new Option(g, g));
      }
      const items = res.items || [];
      const pageSize = res.page_size || 24;
      tableSlot.replaceChildren(
        h('div', 'table-wrap',
          h('table', 'data-table',
            h('thead', null, h('tr', null, h('th', null, '物品 ID'), h('th', null, '物品名称'), h('th', null, '所属分类'), h('th', null, '单次发放上限'), h('th', null, ''))),
            h('tbody', null,
              ...(items.length
                ? items.map(it =>
                    h('tr', null,
                      h('td', 'mono muted-note', `#${it.id}`),
                      h('td', null, h('strong', null, it.name)),
                      h('td', null, h('span', 'tag', it.group)),
                      h('td', 'mono', fmtNum(it.maximum)),
                      h('td', null,
                        h('div', 'row-actions',
                          state.operations['mail.send'] && h('button', {
                            type: 'button', class: 'ghost-btn xs',
                            onClick: event => addToDraft('mail', it, event.currentTarget),
                          }, '+ 加入邮件'),
                          state.operations['codes.issue'] && h('button', {
                            type: 'button', class: 'ghost-btn xs',
                            onClick: event => addToDraft('codes', it, event.currentTarget),
                          }, '+ 加入兑换码')
                        )
                      )
                    )
                  )
                : [h('tr', null, h('td', { colSpan: '5', class: 'muted-note' }, '没有符合条件的物品。'))])
            )
          )
        )
      );
      footSlot.replaceChildren(
        h('span', 'muted-note mono', `共 ${fmtNum(res.total)} 种匹配物品（当前 ${res.total ? offset + 1 : 0}–${offset + items.length}）`),
        h('div', 'row-actions',
          h('button', { type: 'button', class: 'ghost-btn sm', disabled: offset === 0, onClick: () => { offset = Math.max(0, offset - pageSize); load(); } }, '上一页'),
          h('button', { type: 'button', class: 'ghost-btn sm', disabled: offset + items.length >= res.total, onClick: () => { offset += pageSize; load(); } }, '下一页')
        )
      );
    } catch (err) {
      if (revision !== generation || !panel.isConnected) return;
      tableSlot.replaceChildren(h('div', 'panel-body', h('p', 'alert-banner danger', err.message)));
      footSlot.replaceChildren();
    } finally {
      if (revision === generation) tableSlot.inert = footSlot.inert = false;
    }
  }

  chSelect.onchange = () => { channel = chSelect.value; grpSelect.replaceChildren(new Option('全部分类', '')); offset = 0; load(); };
  grpSelect.onchange = () => { offset = 0; load(); };
  qInput.oninput = () => {
    reads.cancel();
    generation++;
    tableSlot.inert = footSlot.inert = true;
    clearTimeout(timer);
    offset = 0;
    timer = setTimeout(() => { if (panel.isConnected) load(); }, 160);
  };
  await load();
}
