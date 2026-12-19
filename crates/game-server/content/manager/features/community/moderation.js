import { api, state, h, fmtTime, copyText, notify, readScope } from '../../api.js';

const REPORT_CATEGORIES = ['昵称违规', '聊天违规', '广告刷屏', '欺诈交易', '作弊外挂', '个性签名', '其他举报', '家园摆设', '照片墙作品'];
const CHAT_CHANNELS = ['默认频道', '聊天室', '私聊', '系统', '公告', '队伍', '公会', '喇叭'];
export async function renderModerationHub(host, ctx, opts = {}) {
  const can = name => !!state.operations[name];
  const tabs = [['reports', '玩家举报工单'], ['photos', '公开照片墙巡检']]
    .filter(([tab]) => ctx.canVisit('moderation', tab));
  if (!tabs.length) return;
  const reads = readScope(ctx.signal);
  let activeTab = tabs.find(([tab]) => tab === opts.tab)?.[0] || tabs[0][0];
  let reportFilter = 'pending';
  let reportBefore = null;
  let photoBefore = null;

  const header = h('div', 'wb-header');
  const body = h('div');
  host.replaceChildren(header, body);

  function renderHead() {
    ctx.selectTab(activeTab);
    header.replaceChildren(
      h('div', null,
        h('h1', 'wb-title', '社区内容审核'),
        h('p', 'wb-sub', [can('reports.list') && (can('reports.resolve') ? '处理玩家举报' : '查看玩家举报'),
          can('photos.list') && (can('photos.withdraw') ? '巡检并下架违规照片' : '查看公开照片')].filter(Boolean).join(' · '))
      ),
      h('div', { class: 'seg-tabs', role: 'tablist' },
        ...tabs.map(([key, label]) => h('button', {
          type: 'button', class:'seg-tab', role:'tab', 'aria-selected':String(activeTab === key),
          onClick: () => {
            if (activeTab === key) return;
            activeTab = key;
            renderHead();
            if (key === 'reports') loadReports(); else loadPhotos();
          },
        }, label))
      )
    );
  }

  async function resolveReport(event, row, photo) {
    if (photo && !window.confirm(`撤回涉事照片（分享码 ${photo}）并将工单 #${row.id} 标记为已处理？`)) return;
    const actions = event.currentTarget.parentElement;
    if (actions.inert) return;
    actions.inert = true;
    let withdrawn = false;
    try {
      if (photo) {
        await api('photos.withdraw', `{"code":${photo}}`, { method: 'POST' });
        withdrawn = true;
      }
      await api('reports.resolve', { id: row.id });
      notify(`举报工单 #${row.id} 已标记处理`);
      ctx.refreshTelemetrySilent();
      if (actions.isConnected) loadReports();
    } catch (err) {
      notify(withdrawn ? '照片已下架，工单仍需标记处理。' + err.message : err.message);
    } finally {
      actions.inert = false;
    }
  }

  async function loadReports() {
    const signal = reads.next();
    const panel = h('section', 'panel', h('div', 'panel-body', h('p', 'muted-note', '正在读取举报工单…')));
    body.replaceChildren(panel);
    try {
      const params = { limit: 40 };
      if (reportBefore) params.before = reportBefore;
      // Omitting resolved on the server means pending. Merge both ordered
      // streams before cutting the page, sharing the same exclusive cursor.
      const states = reportFilter === 'all' ? [false, true] : [reportFilter === 'resolved'];
      const pages = await Promise.all(states.map(resolved => api('reports.list', { ...params, resolved }, { signal })));
      if (signal.aborted) return;
      const reports = new Map(pages.flatMap(page => page.reports).map(row => [row.id, row]));
      const rows = [...reports.values()].sort((a, b) => b.id - a.id).slice(0, params.limit);

      const filterTabs = h('div', 'seg-tabs',
        ...[
          ['pending', '待处理'],
          ['resolved', '已归档'],
          ['all', '全部工单'],
        ].map(([val, label]) =>
          h('button', {
            type: 'button', class: 'seg-tab', 'aria-selected': String(reportFilter === val),
            onClick: () => { reportFilter = val; reportBefore = null; loadReports(); },
          }, label)
        )
      );

      const head = h('div', 'panel-head',
        filterTabs,
        h('div', 'row-actions',
          reportBefore && h('button', { type: 'button', class: 'ghost-btn xs', onClick: () => { reportBefore = null; loadReports(); } }, '返回最新'),
          h('button', { type: 'button', class: 'ghost-btn xs', onClick: loadReports }, '刷新')
        )
      );

      if (!rows.length) {
        panel.replaceChildren(head, h('div', 'panel-body', h('p', 'muted-note', reportFilter === 'pending' ? '当前没有待处理的玩家举报。' : '该筛选条件下暂无举报记录。')));
        return;
      }

      const table = h('div', 'table-wrap',
        h('table', 'data-table',
          h('thead', null,
            h('tr', null, h('th', null, '单号 / 时间'), h('th', null, '类别'), h('th', null, '被举报对象'), h('th', null, '举报人'), h('th', null, '举报理由与现场内容'), h('th', null, '状态'), h('th', null, '操作'))
          ),
          h('tbody', null,
            ...rows.map(r => {
              const photoCode = r.photo_text || (r.photo ? String(r.photo) : '');
              return h('tr', null,
                h('td', 'mono muted-note', `#${r.id}`, h('div', null, fmtTime(r.created))),
                h('td', null,
                  h('span', 'tag', REPORT_CATEGORIES[r.category] || `类别 ${r.category}`),
                  r.category === 1 && h('div', 'muted-note', CHAT_CHANNELS[r.channel] || '')
                ),
                h('td', null,
                  h('strong', null, r.target_name || '未知角色'),
                  h('div', 'mono muted-note', `UID ${r.target}`),
                  can('accounts.find') && ctx.canVisit('players', 'directory') && h('button', {
                    type:'button', class:'ghost-btn xs',
                    onClick: () => ctx.go('players', { tab:'directory', mode:'uid', query:String(r.target) }),
                  }, '查找被举报人')
                ),
                h('td', null,
                  h('span', null, r.reporter_name || '未知'),
                  h('div', 'mono muted-note', `UID ${r.reporter}`)
                ),
                h('td', null,
                  r.reason && h('div', null, h('strong', null, r.reason)),
                  r.content && h('div', 'muted-note', r.content),
                  photoCode && h('div', 'mono', `照片分享码: ${photoCode}`)
                ),
                h('td', null, r.resolved ? h('span', 'tag ok', '已处理') : h('span', 'tag warn', '待处理')),
                h('td', null,
                  !r.resolved && can('reports.resolve') && h('div', 'row-actions',
                    photoCode && can('photos.withdraw') && h('button', {
                      type: 'button', class: 'danger-btn xs',
                      onClick: event => resolveReport(event, r, photoCode),
                    }, '下架照片并结单'),
                    h('button', {
                      type: 'button', class: 'solid-btn xs',
                      onClick: event => resolveReport(event, r),
                    }, '标记已处理')
                  )
                )
              );
            })
          )
        )
      );

      const foot = rows.length === 40
        ? h('div', 'panel-foot',
            h('span', 'muted-note', '按举报时间倒序'),
            h('button', { type: 'button', class: 'ghost-btn sm', onClick: () => { reportBefore = rows.at(-1).id; loadReports(); } }, '查看更早工单')
          )
        : null;

      panel.replaceChildren(...[head, table, foot].filter(Boolean));
    } catch (err) {
      panel.replaceChildren(h('div', 'panel-body', h('p', 'alert-banner danger', err.message)));
    }
  }

  async function loadPhotos() {
    const signal = reads.next();
    const panel = h('section', 'panel', h('div', 'panel-body', h('p', 'muted-note', '正在读取公开照片墙…')));
    body.replaceChildren(panel);
    try {
      const q = photoBefore ? `?limit=40&before=${encodeURIComponent(photoBefore)}` : '?limit=40';
      const res = await api(`/admin/v1/operations/photos.list${q}`, undefined, { method: 'GET', signal });
      if (signal.aborted) return;
      const photos = res.photos || [];
      const searchInput = h('input', { type: 'search', placeholder: '筛选标题、作者或分享码…' });
      const tbody = h('tbody');

      async function withdrawPhoto(codeStr, title, button) {
        if (!window.confirm(`确认从公开照片墙下架「${title || '未命名照片'}」（分享码 ${codeStr}）？`)) return;
        button.disabled = true;
        try {
          /* Preserve exact 64-bit integer precision in JSON body */
          await api('photos.withdraw', `{"code":${codeStr}}`, { method: 'POST' });
          notify(`照片 ${codeStr} 已从照片墙撤回`);
          if (!signal.aborted) loadPhotos();
        } catch (err) { notify(err.message); }
        finally { button.disabled = false; }
      }

      function drawRows() {
        const needle = searchInput.value.trim().toLowerCase();
        const shown = photos.filter(p => `${p.title || ''} ${p.author || ''} ${p.code_text || p.code}`.toLowerCase().includes(needle));
        tbody.replaceChildren(
          ...(shown.length
            ? shown.map(p => {
                const codeStr = String(p.code_text || p.code);
                return h('tr', null,
                  h('td', null, h('strong', null, p.title || '未命名作品')),
                  h('td', null, p.author || '—'),
                  h('td', 'mono',
                    codeStr, ' ',
                    h('button', { type: 'button', class: 'ghost-btn xs', onClick: () => copyText(codeStr, `已复制分享码 ${codeStr}`) }, '复制')
                  ),
                  h('td', 'mono muted-note', fmtTime(p.posted_ms)),
                  h('td', null,
                    can('photos.withdraw') && h('div', 'row-actions',
                      h('button', { type: 'button', class: 'danger-btn xs', onClick: event => withdrawPhoto(codeStr, p.title, event.currentTarget) }, '撤回下架')
                    )
                  )
                );
              })
            : [h('tr', null, h('td', { colSpan: '5', class: 'muted-note' }, '没有匹配的公开照片。'))])
        );
      }
      searchInput.oninput = drawRows;
      drawRows();

      const head = h('div', 'panel-head',
        h('h2', null, `公开照片墙记录（本页 ${photos.length} 张）`),
        h('div', 'toolbar',
          searchInput,
          photoBefore && h('button', { type: 'button', class: 'ghost-btn xs', onClick: () => { photoBefore = null; loadPhotos(); } }, '返回最新'),
          h('button', { type: 'button', class: 'ghost-btn xs', onClick: loadPhotos }, '刷新')
        )
      );

      const foot = photos.length === 40
        ? h('div', 'panel-foot',
            h('span', 'muted-note', '按发布时间倒序'),
            h('button', {
              type: 'button', class: 'ghost-btn sm',
              onClick: () => { photoBefore = String(photos.at(-1).code_text || photos.at(-1).code); loadPhotos(); },
            }, '查看更早照片')
          )
        : null;

      panel.replaceChildren(
        ...[
          head,
          h('div', 'table-wrap',
            h('table', 'data-table',
              h('thead', null, h('tr', null, h('th', null, '作品标题'), h('th', null, '发布作者'), h('th', null, '64 位分享码'), h('th', null, '发布时间'), h('th', null, ''))),
              tbody
            )
          ),
          foot,
        ].filter(Boolean)
      );
    } catch (err) {
      panel.replaceChildren(h('div', 'panel-body', h('p', 'alert-banner danger', err.message)));
    }
  }

  renderHead();
  if (activeTab === 'photos') await loadPhotos();
  else await loadReports();
}
