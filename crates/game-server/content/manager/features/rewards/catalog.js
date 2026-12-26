import { api, state, h, fmtNum, notify } from '../../api.js';
import { rewardDirectory } from '../../reward_picker.js';

const labels = { mail: '邮件', inventory: '背包', codes: '兑换码' };

function limits(item) {
  if (!item.limits) return fmtNum(item.maximum);
  const byLimit = new Map();
  for (const [key, label] of Object.entries(labels)) {
    const max = item.limits[key];
    if (!max) continue;
    if (!byLimit.has(max)) byLimit.set(max, []);
    byLimit.get(max).push(label);
  }
  if (!byLimit.size) return h('span', 'muted-note', '仅供查阅');
  return [...byLimit].map(([max, channels]) =>
    h('span', 'reward-catalog-limit', channels.length === 3 ? '全部渠道' : channels.join('、'),
      ' ', h('span', 'mono', fmtNum(max))));
}

export async function render({ body, draft, navigate, signal }) {
  const canAdd = state.operations['mail.send'] || state.operations['codes.issue'];
  const tableSlot = h('div', {
    class: 'reward-catalog-scroll', role: 'region', tabindex: 0, 'aria-label': '物品图鉴结果',
  });
  const directory = rewardDirectory('all', tableSlot, draw, {
    signal, placeholder: '输入物品中文名或数字模板 ID…', ariaLabel: '检索图鉴物品名称或编号',
  });
  body.replaceChildren(h('section', 'panel reward-catalog',
    h('div', 'panel-head', directory.controls), tableSlot));
  await directory.start();

  async function addToDraft(target, item, button, channel, active) {
    button.disabled = true;
    try {
      if (item.limits) {
        const maximum = item.limits[target];
        if (!maximum) return;
        item = { ...item, maximum };
      } else if (target !== channel) {
        const found = await api('rewards.catalog', { channel: target, query: String(item.id) }, { signal });
        if (!active()) return;
        const match = found.items?.find(row => row.id === item.id);
        if (!match) {
          notify(target === 'mail' ? '该物品不能作为邮件附件。' : '该物品不能作为兑换码奖励。');
          return;
        }
        item = { ...item, ...match };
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
      if (active()) notify(error.message);
    } finally {
      button.disabled = false;
    }
  }

  function draw(items, channel, active) {
    if (!items.length) {
      tableSlot.replaceChildren(h('p', 'picker-empty muted-note', '没有符合条件的物品，请更换分类或搜索词。'));
      return;
    }
    const button = (it, target) => {
      if (it.limits && !it.limits[target]) return null;
      return h('button', {
        type: 'button', class: 'ghost-btn xs',
        onClick: event => addToDraft(target, it, event.currentTarget, channel, active),
      }, '+ 加入' + labels[target]);
    };
    tableSlot.replaceChildren(
      h('table', 'data-table',
        h('thead', null, h('tr', null, h('th', null, '物品 ID'), h('th', null, '物品名称'),
          h('th', null, '所属分类'), h('th', null, '单次发放上限'), canAdd && h('th', null, '加入草稿'))),
        h('tbody', null, items.map(it =>
          h('tr', null,
            h('td', 'mono muted-note', '#' + it.id),
            h('td', null, h('strong', null, it.name), it.variant && h('small', 'muted-note', it.variant)),
            h('td', null, h('span', 'tag', it.group)),
            h('td', 'reward-catalog-limits', limits(it)),
            canAdd && h('td', null, h('div', 'row-actions',
              state.operations['mail.send'] && button(it, 'mail'),
              state.operations['codes.issue'] && button(it, 'codes'))))))));
  }
}
