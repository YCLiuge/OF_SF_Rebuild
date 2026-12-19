import { state, h, readScope } from '../../api.js';
import { buildAccountManager } from './account.js';
import { buildResetDrawer } from './password.js';
import { directoryTable } from './directory-table.js';

export function createDirectory(ctx, opts) {
  let query = opts.query || '';
  let offset = 0;
  const pageSize = 30;
  let managedAccountRef = opts.accountRef || null;
  const canList = Boolean(state.operations['accounts.list']);
  const canFind = Boolean(state.operations['accounts.find']);
  let searchMode = canFind && opts.mode === 'uid' ? 'uid' : canList ? 'auto' : 'username';

  return async function loadDirectory(body) {
    const searchInput = h('input', {
      type: 'search', class: 'grow', value: query,
      placeholder: '输入登录账号、角色昵称或公开 UID，回车查询…',
      'aria-label': '搜索玩家',
    });
    const exactSelect = h('select', { 'aria-label': '精确查找方式' },
      canList && h('option', { value: 'auto' }, '模糊检索全库'),
      canFind && h('option', { value: 'username' }, '精确：登录账号'),
      canFind && h('option', { value: 'nickname' }, '精确：角色昵称'),
      canFind && h('option', { value: 'uid' }, '精确：公开 UID')
    );
    exactSelect.value = searchMode;
    const searchBtn = h('button', { type: 'submit', class: 'solid-btn sm' }, '查询');
    const clearBtn = h('button', {
      type: 'button', class: 'ghost-btn sm',
      onClick: () => { query = ''; searchInput.value = ''; offset = 0; runSearch(); },
    }, '重置');

    let quickFilter = 'all';
    let page;
    const filterPills = h('div', 'filter-pills',
      h('span', 'muted-note', '本页筛选'),
      ...[
        ['all', '全部'],
        ['online', '当前在线'],
        ['gm', '已授 GM'],
        ['uncreated', '未建角'],
      ].map(([id, label]) =>
        h('button', {
          type: 'button',
          class: 'filter-pill',
          dataset: { qf: id },
          'aria-pressed': String(quickFilter === id),
          onClick: () => {
            quickFilter = id;
            for (const b of filterPills.querySelectorAll('.filter-pill')) {
              b.setAttribute('aria-pressed', String(b.dataset.qf === id));
            }
            drawPage();
          },
        }, label)
      )
    );

    const bar = h('form', 'toolbar', searchInput, exactSelect, searchBtn, clearBtn, filterPills);
    const managerSlot = h('div');
    const drawerSlot = h('div');
    const tableSlot = h('div', 'panel', h('div', 'panel-body', h('p', 'muted-note', '正在加载玩家名录…')));
    const searches = readScope(ctx.signal);

    function openManager(accountRef) {
      managedAccountRef = accountRef;
      drawerSlot.replaceChildren();
      managerSlot.replaceChildren(
        buildAccountManager(
          ctx,
          accountRef,
          runSearch,
          () => {
            if (managedAccountRef !== accountRef) return;
            managedAccountRef = null;
            managerSlot.replaceChildren();
          }
        )
      );
    }

    function openReset(row) {
      managedAccountRef = null;
      managerSlot.replaceChildren();
      const drawer = buildResetDrawer(row, saved => {
        if (drawer.parentNode === drawerSlot) drawer.remove();
        if (saved) runSearch();
      });
      drawerSlot.replaceChildren(drawer);
    }

    function drawPage() {
      if (!page) return;
      tableSlot.replaceChildren(...directoryTable(ctx, { ...page, quickFilter }, {
        openManager, openReset, refresh: runSearch,
        onPage: next => { offset = next; runSearch(); },
      }));
    }

    bar.onsubmit = e => {
      e.preventDefault();
      query = searchInput.value.trim();
      searchMode = exactSelect.value;
      offset = 0;
      runSearch();
    };

    body.replaceChildren(bar, managerSlot, drawerSlot, tableSlot);
    if (managedAccountRef && state.operations['accounts.detail']) {
      openManager(managedAccountRef);
    }

    async function runSearch() {
      if (ctx.signal.aborted || !body.isConnected) return;
      const signal = searches.next();
      page = null;
      tableSlot.replaceChildren(h('div', 'panel-body', h('p', 'muted-note', '正在加载玩家名录…')));
      try {
        let rows = [], total = 0;
        if (searchMode !== 'auto') {
          if (!query) {
            tableSlot.replaceChildren(h('div', 'panel-body', h('p', 'muted-note', '请输入查询条件。')));
            return;
          }
          const res = await ctx.api('accounts.find', { field: searchMode, value: query }, {signal});
          rows = res.accounts || [];
          total = rows.length;
        } else {
          const res = await ctx.api('accounts.list', { query, limit: pageSize, offset }, {signal});
          rows = res.accounts || [];
          total = res.total ?? rows.length;
        }
        if (signal.aborted || !body.isConnected) return;

        if (searchMode === 'auto' && offset > 0 && offset >= total) {
          offset = Math.max(0, Math.floor((total - 1) / pageSize) * pageSize);
          return runSearch();
        }
        page = { rows, total, query, searchMode, offset, pageSize };
        drawPage();
      } catch (err) {
        if (signal.aborted || !body.isConnected) return;
        tableSlot.replaceChildren(h('div', 'panel-body', h('p', 'alert-banner danger', err.message)));
      }
    }

    await runSearch();
  };
}
