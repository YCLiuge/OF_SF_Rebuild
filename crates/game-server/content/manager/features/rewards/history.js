import { api, h, fmtNum, state, readScope } from '../../api.js';
import { rewardDetails } from '../../reward_picker.js';

export async function render({ body, draft, navigate, signal }) {
  const reads = readScope(signal);
  let before = null;
  const hostPanel = h('section', 'panel', h('div', 'panel-body', h('p', 'muted-note', '正在加载投递记录…')));
  body.replaceChildren(hostPanel);

  async function load() {
    const request = reads.next();
    try {
      const res = await api('mail.list', { limit: 40, before: before || undefined, include_names: true }, { signal:request });
      if (request.aborted) return;
      const batches = res.batches || [];
      const names = res.item_names || {};
      const scopeMap = { existing: '当时全体玩家', ongoing: '含有效期内新玩家' };

      const head = h('div', 'panel-head',
        h('h2', null, '历史邮件批次'),
        h('div', 'row-actions',
          before && h('button', { type: 'button', class: 'ghost-btn xs', onClick: () => { before = null; load(); } }, '返回最新'),
          h('button', { type: 'button', class: 'ghost-btn xs', onClick: load }, '刷新')
        )
      );

      if (!batches.length) {
        hostPanel.replaceChildren(head, h('div', 'panel-body', h('p', 'muted-note', '暂无游戏邮件投递记录。')));
        return;
      }

      const table = h('div', 'table-wrap',
        h('table', 'data-table',
          h('thead', null,
            h('tr', null, h('th', null, '批次'), h('th', null, '标题与正文'), h('th', null, '收件范围'), h('th', null, '当时人数'), h('th', null, '附件明细'), h('th', null, ''))
          ),
          h('tbody', null,
            ...batches.map(b => {
              const detail = rewardDetails(b.reward_count ?? b.rewards?.length, () => b.rewards.map(r => ({
                id: r.item, name: names[r.item], quantity: r.quantity,
              })), '无附件');
              return h('tr', null,
                h('td', 'mono muted-note', `#${b.id}`),
                h('td', null,
                  h('strong', null, b.title),
                  h('details', null, h('summary', 'muted-note', '展开正文'), h('p', { class: 'muted-note', style: undefined }, b.body))
                ),
                h('td', null, b.scope === 'account' ? h('span', 'tag mono', b.username) : h('span', 'tag accent', scopeMap[b.scope] || b.scope)),
                h('td', 'mono', fmtNum(b.recipients_at_issue)),
                h('td', 'muted-note', detail, b.mail_count > 1 && h('p', 'muted-note', '每人分 ' + fmtNum(b.mail_count) + ' 封投递')),
                h('td', null,
                  state.operations['mail.send'] && h('button', {
                    type: 'button', class: 'ghost-btn xs',
                    onClick: () => {
                      draft.mail = {
                        scope: b.scope,
                        username: b.username || '',
                        title: b.title,
                        sender: b.sender || '区服管理',
                        body: b.body,
                        days: Math.round((b.expires - b.issued) / 86400) || 30,
                        rewards: (b.rewards || []).map(r => ({
                          id: r.item, name: names[r.item] || `物品 ${r.item}`,
                          maximum: res.item_maximums?.[r.item], quantity: r.quantity,
                        })),
                      };
                      navigate('mail');
                    },
                  }, '复用模板')
                )
              );
            })
          )
        )
      );

      // Large batches may fill the response budget before the usual page size.
      const next = 'next' in res ? res.next : batches.length === 40 ? batches.at(-1).id : null;
      const foot = next
        ? h('div', 'panel-foot',
            h('span', 'muted-note', '按批次倒序排列'),
            h('button', { type: 'button', class: 'ghost-btn sm', onClick: () => { before = next; load(); } }, '加载更早批次')
          )
        : null;

      hostPanel.replaceChildren(...[head, table, foot].filter(Boolean));
    } catch (err) {
      if (request.aborted) return;
      hostPanel.replaceChildren(h('div', 'panel-body', h('p', 'alert-banner danger', err.message)));
    }
  }
  await load();
}
