import { api, state, h, fmtNum, notify } from '../../api.js';
import { inventoryGrant } from './inventory-grant.js';

const KIND_LABELS = {
  weapon: '武器',
  armor: '护甲',
  poster: '映像',
  pet: '宠物',
  treasure: '藏宝图',
  outfit: '时装外观',
  inscription: '铭文',
  base_item: '叠加物品',
  other: '其他',
};

function inventoryPager(items, describe, position, draw) {
  const pageSize = 40;
  let searchKeys, matches;
  const status = h('span', 'muted-note mono');
  const prev = h('button', { type: 'button', class: 'ghost-btn xs',
    onClick: () => { position.offset -= pageSize; show(); } }, '上一页');
  const next = h('button', { type: 'button', class: 'ghost-btn xs',
    onClick: () => { position.offset += pageSize; show(); } }, '下一页');
  const controls = h('div', 'toolbar', status, prev, next);
  function show() {
    const last = Math.max(0, Math.ceil(matches.length / pageSize) - 1) * pageSize;
    position.offset = Math.min(last, Math.max(0, position.offset));
    const end = Math.min(position.offset + pageSize, matches.length);
    status.textContent = `${matches.length ? position.offset + 1 : 0}–${end} / ${fmtNum(matches.length)}`;
    prev.disabled = !position.offset;
    next.disabled = end >= matches.length;
    controls.hidden = matches.length <= pageSize;
    draw(matches.slice(position.offset, end));
  }
  function filter(value) {
    const query = value.trim().toLowerCase();
    if (query !== position.query) position.offset = 0;
    position.query = query;
    if (query) {
      searchKeys ??= items.map(item => describe(item).toLowerCase());
      matches = items.filter((_, index) => searchKeys[index].includes(query));
    } else {
      matches = items;
    }
    show();
  }
  return { controls, filter };
}

export function createInventoryView() {
  let invView = 'stack';
  let invFilter = '';
  let instFilter = '';
  const stackPage = { offset: 0, query: '' };
  const instancePage = { offset: 0, query: '' };

  return function renderInventory(content, snapshot, reloadDetail, onRefreshList) {
    const acct = snapshot.account;
    const canEdit = Boolean(state.operations['accounts.items.mutate']);
    const currencies = snapshot.currencies || [];
    const bagItems = snapshot.bag_items || [];
    const instItems = snapshot.instance_items || [];
    const instCounts = snapshot.instance_counts || {};
    const chars = snapshot.characters || [];
    const totalInst = Object.values(instCounts).reduce((a, b) => a + (b || 0), 0);
    if (!acct.has_character) {
      content.append(
        h('div', 'alert-banner warn',
          '该账号仅完成了注册，尚未进入游戏创建角色存档，因此暂无背包数据。'
        )
      );
      return;
    }

    async function mutate(changes, success, button) {
      button.disabled = true;
      try {
        const result = await api('accounts.items.mutate', { account_ref: acct.account_ref, ...changes });
        notify(success + (result.kicked_online ? '（在线角色已下线同步）' : ''), 3000, 'ok');
        await reloadDetail(true);
        onRefreshList();
      } catch (err) {
        notify(err.message);
      } finally {
        button.disabled = false;
      }
    }

    const currencyStrip = h('div', 'currency-strip',
      ...currencies.map(cur =>
        h('button', {
          type: 'button', class: 'currency-chip',
          disabled: !canEdit,
          title: canEdit ? `点击直接设定「${cur.name}」持有数量` : cur.name,
          onClick: async event => {
            const raw = window.prompt(`设置「${acct.nickname || acct.username}」的【${cur.name} (#${cur.item_id})】持有数量（输入 0 清零）：`, String(cur.count));
            if (raw === null) return;
            const next = raw.trim() ? Number(raw.trim()) : NaN;
            if (!Number.isInteger(next) || next < 0 || next > 2000000000) {
              notify('请输入 0 至 2,000,000,000 之间的整数。');
              return;
            }
            await mutate({ action: 'set_count', item_id: cur.item_id, count: next },
              `已将「${cur.name}」数量更新为 ${fmtNum(next)}`, event.currentTarget);
          },
        },
          h('small', null, `${cur.name} · #${cur.item_id}`),
          h('strong', null, fmtNum(cur.count))
        )
      )
    );

    const leftBox = h('div', 'panel');
    const viewSwitcher = h('div', 'filter-pills',
      ...[
        ['stack', `叠加物品 (${bagItems.length})`],
        ['instances', `实例装备与宠物 (${totalInst})`],
        ['chars', `探索员 (${chars.length})`],
      ].map(([vid, vlabel]) =>
        h('button', {
          type: 'button', class: 'filter-pill',
          dataset: { view: vid },
          'aria-pressed': String(invView === vid),
          onClick: () => {
            invView = vid;
            for (const button of viewSwitcher.querySelectorAll('button')) {
              button.setAttribute('aria-pressed', String(button.dataset.view === vid));
            }
            renderLeftInventory();
          },
        }, vlabel)
      )
    );
    const leftBody = h('div', 'panel-body');
    leftBox.append(
      h('div', 'panel-head', h('h3', null, '当前持有物品清单'), viewSwitcher),
      leftBody
    );

    function renderLeftInventory() {
      leftBody.replaceChildren();
      if (invView === 'stack') {
        const filterInput = h('input', {
          type: 'search', class: 'grow', value: invFilter,
          placeholder: '筛选已有物品名称、分类或编号…', 'aria-label': '筛选背包物品',
        });
        const listHost = h('div', 'table-wrap inv-scroll');
        const pager = inventoryPager(bagItems, it => `${it.name} ${it.group} ${it.item_id}`, stackPage, matched => {
          if (!matched.length) {
            listHost.replaceChildren(h('p', 'muted-note', bagItems.length ? '没有匹配的背包物品。' : '当前角色背包暂无叠加物品。'));
            return;
          }
          listHost.replaceChildren(
            h('table', 'data-table',
              h('thead', null,
                h('tr', null, h('th', null, '物品名称'), h('th', null, '分类'), h('th', null, '数量管理'), h('th', null, ''))
              ),
              h('tbody', null,
                ...matched.map(it => {
                  const qtyInput = h('input', {
                    type: 'number', min: '0', max: '2000000000', step: '1',
                    class: 'inv-qty-input', value: String(it.count),
                    disabled: !it.editable,
                    'aria-label': `${it.name}持有数量`,
                  });
                  return h('tr', null,
                    h('td', null,
                      h('strong', null, it.name),
                      ' ',
                      h('small', 'mono muted-note', `#${it.item_id}`)
                    ),
                    h('td', null, h('span', 'tag', it.group || KIND_LABELS[it.kind] || '其他')),
                    h('td', null,
                      canEdit && it.editable
                        ? h('div', 'toolbar',
                            qtyInput,
                            h('button', {
                              type: 'button', class: 'ghost-btn xs',
                              onClick: async event => {
                                const next = qtyInput.valueAsNumber;
                                if (!Number.isInteger(next) || next < 0 || next > 2000000000) {
                                  notify('请输入 0 至 2,000,000,000 的有效整数。');
                                  return;
                                }
                                await mutate({ action: 'set_count', item_id: it.item_id, count: next },
                                  `已更新「${it.name}」数量为 ${fmtNum(next)}`, event.currentTarget);
                              },
                            }, '设数量')
                          )
                        : h('span', 'mono muted-note', it.kind === 'inscription'
                            ? (it.level > 0 ? 'Lv.' + fmtNum(it.level) : '等级未知')
                            : fmtNum(it.count) + (it.kind === 'outfit' ? '（独立外观）' : ''))
                    ),
                    h('td', null,
                      h('div', 'row-actions',
                        canEdit && h('button', {
                          type: 'button', class: 'danger-btn xs',
                          onClick: async event => {
                            if (!window.confirm(`确定从「${acct.nickname || acct.username}」背包移除【${it.name} (#${it.item_id})】？`)) return;
                            await mutate({ action: 'remove_item', item_id: it.item_id },
                              `已从背包移除「${it.name}」`, event.currentTarget);
                          },
                        }, '移除')
                      )
                    )
                  );
                })
              )
            )
          );
        });
        filterInput.oninput = () => {
          invFilter = filterInput.value;
          pager.filter(invFilter);
        };
        leftBody.append(h('div', { class: 'toolbar', style: 'margin-bottom:10px' }, filterInput), listHost, pager.controls);
        pager.filter(invFilter);
      } else if (invView === 'instances') {
        const summaryBar = h('div', { class: 'preset-chips', style: 'margin-bottom:10px' },
          ...Object.entries(instCounts).filter(([, c]) => c > 0).map(([k, c]) =>
            h('span', 'tag accent', `${KIND_LABELS[k] || k}：${fmtNum(c)}`)
          )
        );
        const filterInput = h('input', {
          type: 'search', class: 'grow', value: instFilter,
          placeholder: '筛选实例名称、实例 ID 或模板编号…', 'aria-label': '筛选实例物品',
        });
        const listHost = h('div', 'table-wrap inv-scroll');
        const pager = inventoryPager(instItems, it => `${it.name} ${it.instance_id} ${it.item_id} ${KIND_LABELS[it.kind] || it.kind}`, instancePage, matched => {
          if (!matched.length) {
            listHost.replaceChildren(h('p', 'muted-note', instItems.length ? '没有匹配的实例物品。' : '当前角色暂无武器、护甲、映像或宠物实例。'));
            return;
          }
          listHost.replaceChildren(
            h('table', 'data-table',
              h('thead', null,
                h('tr', null, h('th', null, '实例 / 模板'), h('th', null, '类型'), h('th', null, '养成状态'), h('th', null, ''))
              ),
              h('tbody', null,
                ...matched.map(it =>
                  h('tr', null,
                    h('td', null,
                      h('strong', null, it.name),
                      h('div', 'mono muted-note', `实例 #${it.instance_id} · 模板 #${it.item_id}`)
                    ),
                    h('td', null, h('span', 'tag', KIND_LABELS[it.kind] || it.kind)),
                    h('td', 'mono muted-note',
                      [
                        it.level ? `Lv.${it.level}` : '',
                        it.strength_level ? `+${it.strength_level}` : '',
                        it.star ? `${it.star}★` : '',
                        it.wearer_id ? `穿戴中(#${it.wearer_id})` : '',
                        it.is_lock ? '已锁定' : '',
                      ].filter(Boolean).join(' · ') || '初始状态'
                    ),
                    h('td', null,
                      h('div', 'row-actions',
                        canEdit && h('button', {
                          type: 'button', class: 'danger-btn xs',
                          onClick: async event => {
                            if (!window.confirm(`确认移除实例 #${it.instance_id}【${it.name}】？如已穿戴将自动从预设卸下。`)) return;
                            await mutate({ action: 'remove_instance', instance_id: it.instance_id },
                              `已移除实例 #${it.instance_id}【${it.name}】`, event.currentTarget);
                          },
                        }, '移除实例')
                      )
                    )
                  )
                )
              )
            )
          );
        });
        filterInput.oninput = () => {
          instFilter = filterInput.value;
          pager.filter(instFilter);
        };
        if (instItems.length < totalInst) {
          summaryBar.append(h('span', 'muted-note', `可筛选最近 ${fmtNum(instItems.length)} 件实例，共 ${fmtNum(totalInst)} 件。`));
        }
        leftBody.append(summaryBar, h('div', { class: 'toolbar', style: 'margin-bottom:10px' }, filterInput), listHost, pager.controls);
        pager.filter(instFilter);
      } else {
        if (!chars.length) {
          leftBody.append(h('p', 'muted-note', '暂无已解锁探索员记录。'));
        } else {
          leftBody.append(
            h('div', 'table-wrap inv-scroll',
              h('table', 'data-table',
                h('thead', null, h('tr', null, h('th', null, '探索员'), h('th', null, '编号'), h('th', null, '等级 / 上限'), h('th', null, '星级'))),
                h('tbody', null,
                  ...chars.map(ch =>
                    h('tr', null,
                      h('td', null, h('strong', null, ch.name)),
                      h('td', 'mono muted-note', `#${ch.character_id}`),
                      h('td', 'mono', `Lv.${ch.level} / ${ch.max_level}`),
                      h('td', 'mono', `${ch.star} ★`)
                    )
                  )
                )
              )
            )
          );
        }
      }
    }
    renderLeftInventory();

    if (!canEdit || !state.operations['rewards.catalog']) {
      content.append(currencyStrip, leftBox);
      return;
    }
    content.append(currencyStrip, h('div', 'grid-mail', leftBox, inventoryGrant(acct, reloadDetail, onRefreshList)));
  };
}
