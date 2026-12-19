import { api, state, h, fmtNum, fmtPlayerActivity, copyText, notify } from '../../api.js';

export function directoryTable(ctx, { rows, total, quickFilter, query, searchMode, offset, pageSize }, { openManager, openReset, onPage, refresh }) {
  if (quickFilter === 'online') rows = rows.filter(r => r.is_online);
  else if (quickFilter === 'gm') rows = rows.filter(r => r.is_gm);
  else if (quickFilter === 'uncreated') rows = rows.filter(r => !r.has_character);

  const head = h('div', 'panel-head',
    h('h2', null, query ? `检索结果（共 ${fmtNum(total)} 名）` : `全服玩家名录（共 ${fmtNum(total)} 名）`),
    h('span', 'muted-note mono', total ? `本页匹配 ${rows.length} 条` : '0 条')
  );

  const table = !rows.length ? h('div', 'panel-body',
    h('p', 'muted-note', total ? '本页没有符合筛选条件的账号。' : '没有匹配的账号或角色。')
  ) : h('div', 'table-wrap',
    h('table', 'data-table player-directory',
      h('thead', null,
        h('tr', null,
          h('th', null, '角色 / UID'),
          h('th', null, '登录账号'),
          h('th', null, '等级 / 世界'),
          h('th', null, '家园赞'),
          h('th', null, '状态与权限'),
          h('th', null, '最后活跃'),
          h('th', null, '操作')
        )
      ),
      h('tbody', null,
        ...rows.map(r =>
          h('tr', null,
            h('td', null,
              h('div', null, h('strong', null, r.nickname || '尚未取名')),
              r.uid
                ? h('button', {
                    type: 'button', class: 'ghost-btn xs mono', title: '点击复制 UID',
                    onClick: () => copyText(r.uid, `已复制 UID ${r.uid}`),
                  }, `UID ${r.uid}`)
                : h('small', 'muted-note', '尚未进图建角')
            ),
            h('td', 'mono', r.username),
            h('td', 'mono', r.level ? `Lv.${r.level} · W${r.world_level ?? 0}` : '—'),
            h('td', 'mono', r.garden_likes ? fmtNum(r.garden_likes) : '0'),
            h('td', null,
              r.is_online ? h('span', 'tag ok', '● 在线') : h('span', 'tag', '离线'),
              ' ',
              r.is_gm && h('span', 'tag accent', 'GM')
            ),
            h('td', 'mono muted-note', fmtPlayerActivity(r)),
            h('td', null,
              h('div', 'row-actions',
                state.operations['accounts.detail'] && h('button', {
                  type: 'button', class: 'accent-btn xs',
                  onClick: () => openManager(r.account_ref),
                }, '管理账号'),
                ctx.canVisit('rewards', 'mail') && h('button', {
                  type: 'button', class: 'ghost-btn xs',
                  onClick: () => ctx.go('rewards', { tab: 'mail', recipient: r.username }),
                }, '发邮件'),
                state.operations['accounts.reset'] && h('button', {
                  type: 'button', class: 'ghost-btn xs',
                  onClick: () => openReset(r),
                }, '重置密码'),
                ...['accounts.ban', 'accounts.unban', 'accounts.kick'].filter(name =>
                  state.operations[name] && (name !== 'accounts.kick' || !state.operations['accounts.detail']))
                  .map(name => h('button', {
                    type:'button', class:'ghost-btn xs',
                    onClick: () => ctx.go('granted', { operation:name, values:{ account_ref:r.account_ref }, target:r.username }),
                  }, { 'accounts.ban':'封禁', 'accounts.unban':'解封', 'accounts.kick':'断开连接' }[name])),
                state.operations[r.is_gm ? 'gm.revoke' : 'gm.grant'] && (
                  r.is_gm
                    ? h('button', {
                        type: 'button', class: 'danger-btn xs',
                        onClick: async () => {
                          if (!window.confirm(`撤销账号「${r.username}」的游戏内 /gm 权限？`)) return;
                          try {
                            await api('gm.revoke', { username: r.username });
                            notify(`已撤销 ${r.username} 的 GM 权限`);
                            refresh();
                          } catch (err) { notify(err.message); }
                        },
                      }, '撤 GM')
                    : h('button', {
                        type: 'button', class: 'ghost-btn xs',
                        onClick: async () => {
                          if (!window.confirm(`授予账号「${r.username}」游戏内 /gm 管理权限？`)) return;
                          try {
                            await api('gm.grant', { username: r.username });
                            notify(`已授予 ${r.username} 游戏内 GM 权限`);
                            refresh();
                          } catch (err) { notify(err.message); }
                        },
                      }, '授 GM')
                )
              )
            )
          )
        )
      )
    )
  );

  const foot = total > pageSize && searchMode === 'auto'
    ? h('div', 'panel-foot',
        h('span', 'muted-note mono', `共 ${fmtNum(total)} 条`),
        h('div', 'row-actions',
          h('button', {
            type: 'button', class: 'ghost-btn sm', disabled: offset === 0,
            onClick: () => onPage(Math.max(0, offset - pageSize)),
          }, '上一页'),
          h('button', {
            type: 'button', class: 'ghost-btn sm', disabled: offset + pageSize >= total,
            onClick: () => onPage(offset + pageSize),
          }, '下一页')
        )
      )
    : null;

  return [head, table, foot].filter(Boolean);
}
