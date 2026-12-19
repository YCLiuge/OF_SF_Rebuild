import { api, state, h, fmtTime, notify } from '../../api.js';
import { operationTitle, outcomeTitle, gmSource } from '../../operation-labels.js';

export async function renderGm(body, ctx) {
  if (!body.isConnected || ctx.signal.aborted) return;
  const loading = h('p', 'muted-note', '正在读取 GM 名单与审计日志…');
  body.replaceChildren(loading);
  const current = () => loading.isConnected && !ctx.signal.aborted;
  try {
    const data = await ctx.api('gm.list', { limit: 60 });
    if (!current()) return;
    const modeSelect = h('select', { 'aria-label': '授权依据' },
      h('option', { value: 'username' }, '按登录账号'),
      h('option', { value: 'uid' }, '按公开 UID')
    );
    const targetInput = h('input', { type: 'text', class: 'grow mono', placeholder: '输入要授权的登录账号或数字 UID', required: true });
    const grant = h('button', { type: 'submit', class: 'solid-btn sm' }, '授予 /gm 权限');
    const grantForm = h('form', 'toolbar',
      modeSelect,
      targetInput,
      grant
    );
    grantForm.onsubmit = async e => {
      e.preventDefault();
      const val = targetInput.value.trim();
      if (!val || grant.disabled) return;
      if (modeSelect.value === 'uid' && (!/^\d+$/.test(val) || Number(val) < 1 || Number(val) >= 4294967295)) {
        notify('请输入有效的公开 UID。');
        return;
      }
      grant.disabled = true;
      try {
        const payload = modeSelect.value === 'uid' ? { uid: Number(val) } : { username: val };
        await api('gm.grant', payload);
        notify('GM 授权已生效');
        await renderGm(body, ctx);
      } catch (err) { notify(err.message); }
      finally { grant.disabled = false; }
    };

    const admins = data.administrators || [];
    const grantPanel = h('section', 'panel',
      h('div', 'panel-head',
        h('h2', null, `当前授权管理员（${admins.length} 人）`),
        h('span', 'muted-note', '授权角色可在游戏聊天框使用 /gm announce、/gm mail、/gm give、/gm moonspot 等指令')
      ),
      state.operations['gm.grant'] && h('div', 'panel-body', grantForm),
      admins.length === 0
        ? h('div', 'panel-body', h('p', 'muted-note', '当前没有任何玩家拥有游戏内 /gm 权限。'))
        : h('div', 'table-wrap',
            h('table', 'data-table',
              h('thead', null, h('tr', null, h('th', null, '登录账号'), h('th', null, '角色昵称'), h('th', null, '公开 UID'), h('th', null, ''))),
              h('tbody', null,
                ...admins.map(a =>
                  h('tr', null,
                    h('td', 'mono', a.account || '（本地档案）'),
                    h('td', null, a.nickname || '—'),
                    h('td', 'mono', a.uid ? `UID ${a.uid}` : '—'),
                    h('td', null,
                      h('div', 'row-actions',
                        state.operations['gm.revoke'] && (a.account || a.uid) && h('button', {
                          type: 'button', class: 'danger-btn xs',
                          onClick: async event => {
                            if (!window.confirm(`确认撤销 ${a.account || ('UID ' + a.uid)} 的 GM 权限？`)) return;
                            const button = event.currentTarget;
                            button.disabled = true;
                            try {
                              await api('gm.revoke', a.account ? { username: a.account } : { uid: a.uid });
                              notify('已撤销 GM 权限');
                              await renderGm(body, ctx);
                            } catch (err) { notify(err.message); }
                            finally { button.disabled = false; }
                          },
                        }, '撤销权限')
                      )
                    )
                  )
                )
              )
            )
          )
    );

    const records = data.records || [];
    const auditPanel = h('section', 'panel',
      h('div', 'panel-head',
        h('h2', null, 'GM 指令与权限审计流水'),
        h('span', 'muted-note mono', `最近 ${records.length} 条`)
      ),
      records.length === 0
        ? h('div', 'panel-body', h('p', 'muted-note', '尚无 GM 指令执行记录。'))
        : h('div', 'table-wrap',
            h('table', 'data-table',
              h('thead', null,
                h('tr', null, h('th', null, '#'), h('th', null, '时间'), h('th', null, '执行者'), h('th', null, '渠道 / 动作'), h('th', null, '结果'), h('th', null, '明细'))
              ),
              h('tbody', null,
                ...records.map(r =>
                  h('tr', null,
                    h('td', 'mono muted-note', r.seq_text ?? String(r.seq)),
                    h('td', 'mono muted-note', fmtTime(r.time)),
                    h('td', 'mono', r.uid ? `UID ${r.uid_text ?? r.uid}` : '服主控制台'),
                    h('td', 'mono', [gmSource(r.source || r.actor), operationTitle(r.command || r.operation)].join(' · ')),
                    h('td', null, h('span', `tag ${r.outcome === 'ok' || r.outcome === 'changed' ? 'ok' : ''}`, outcomeTitle(r.outcome))),
                    h('td', 'mono muted-note', r.detail || '—')
                  )
                )
              )
            )
          )
    );

    body.replaceChildren(grantPanel, auditPanel);
    if (data.denied?.length) {
      const rows = data.denied.map(entry => h('tr', null,
        h('td', null, new Date(entry.utc_day * 86400000).toISOString().slice(0, 10)),
        h('td', 'mono', entry.uid), h('td', null, gmSource(entry.source)), h('td', 'mono', entry.attempts)));
      body.append(h('section', 'panel',
        h('div', 'panel-head', h('h2', null, '未授权的 GM 指令请求')),
        h('div', 'table-wrap', h('table', 'data-table',
          h('thead', null, h('tr', null, ...['日期（UTC）','玩家 UID','来源','拒绝次数'].map(title => h('th', null, title)))),
          h('tbody', null, ...rows)))));
    }
  } catch (err) {
    if (!current()) return;
    body.replaceChildren(h('div', 'alert-banner danger', err.message));
  }
}
