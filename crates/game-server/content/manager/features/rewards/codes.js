import { api, state, h, fmtNum, beijingOffsetWindow, copyText, notify, readScope } from '../../api.js';
import { rewardPicker } from '../../reward_picker.js';

const BUILTIN_CODES = [
  ['OFMONTH', '月卡虚拟权益邮件'],
  ['OFPASS', '当期高级通行证权益'],
  ['OFGEMS', '菱石补给包'],
  ['OFSALE', '商城特惠礼盒'],
];

function randomCode() {
  const alphabet = 'ABCDEFGHJKLMNPQRSTUVWXYZ23456789';
  const bytes = crypto.getRandomValues(new Uint8Array(8));
  return 'OF' + Array.from(bytes, b => alphabet[b % alphabet.length]).join('');
}
export async function render({ body, draft, signal }) {
  const canList = !!state.operations['codes.list'];
  const canIssue = !!state.operations['codes.issue'];
  const reads = readScope(signal);
  const saved = draft.codes;
  const picker = canIssue && rewardPicker('codes', rows => { saved.rewards = rows; }, { signal });
  if (canIssue && saved.rewards.length) picker.setItems(saved.rewards);

  const codeInput = h('input', {
    type: 'text', name: 'code', class: 'mono grow', maxLength: '48',
    placeholder: '例如 ROTA2026（仅限字母数字 _ -）', required: true,
  });
  const kindSelect = h('select', { name: 'kind' },
    h('option', { value: 'redemption' }, '普通全服兑换码'),
    h('option', { value: 'inherit' }, '继承奖励专属码')
  );
  const quotaInput = h('input', { type: 'number', class: 'mono', min: '0', max: '10000000', value: '0', required: true });
  const expiryInput = h('input', { type: 'datetime-local', class: 'mono', step: '1' });
  codeInput.value = saved.code;
  kindSelect.value = saved.kind;
  quotaInput.value = saved.quota;
  expiryInput.value = saved.expiry;
  function remember() {
    Object.assign(saved, { code:codeInput.value, kind:kindSelect.value, quota:quotaInput.value, expiry:expiryInput.value });
  }
  for (const field of [codeInput, kindSelect, quotaInput, expiryInput]) field.oninput = field.onchange = remember;

  const setExpiryDays = days => {
    if (!days) { expiryInput.value = ''; remember(); return; }
    const [, end] = beijingOffsetWindow(days);
    expiryInput.value = end.replace(' ', 'T');
    remember();
  };

  const issueBtn = h('button', { type: 'submit', class: 'solid-btn sm' }, '签发兑换码');
  const filterInput = h('input', { type: 'search', maxLength: '48', placeholder: '筛选口令…', 'aria-label': '筛选兑换码' });
  const tbody = h('tbody');
  const listTitle = h('h2', null, '已签发兑换码');
  const pageStatus = h('span', 'muted-note mono');
  const before = [''];
  let nextCursor = '', revision = 0, timer;
  const prev = h('button', { type: 'button', class: 'ghost-btn sm', disabled: true,
    onClick: () => { if (before.length > 1) { before.pop(); loadCodes(); } } }, '上一页');
  const next = h('button', { type: 'button', class: 'ghost-btn sm', disabled: true,
    onClick: () => { if (nextCursor) { before.push(nextCursor); loadCodes(); } } }, '下一页');
  const listSlot = h('section', 'panel',
    h('div', 'panel-head', listTitle, h('div', 'toolbar', filterInput)),
    h('div', 'table-wrap', h('table', 'data-table',
      h('thead', null, h('tr', null, ...['口令', '类型', '状态', '名额', '有效期至', '奖励内容', ''].map(label => h('th', null, label)))),
      tbody)),
    h('div', 'panel-foot', pageStatus, h('div', 'row-actions', prev, next))
  );
  filterInput.oninput = () => {
    reads.cancel();
    before.length = 1;
    revision++;
    prev.disabled = next.disabled = true;
    clearTimeout(timer);
    timer = setTimeout(() => { if (listSlot.isConnected) loadCodes(); }, 160);
  };

  const createForm = h('form', 'panel',
    h('div', 'panel-head',
      h('h2', null, '签发新兑换码'),
      h('button', { type: 'button', class: 'ghost-btn xs mono', onClick: () => { codeInput.value = randomCode(); remember(); } }, '随机生成口令')
    ),
    h('div', 'panel-body',
      h('div', 'field-grid',
        h('label', 'field', h('span', null, '兑换口令 *'), codeInput),
        h('label', 'field', h('span', null, '口令类型'), kindSelect),
        h('label', 'field', h('span', null, '总名额上限（0 表示不限人数）'), quotaInput),
        h('div', 'field',
          h('span', null, '到期时间（北京时间，留空永不过期）'),
          expiryInput,
          h('div', 'preset-chips',
            ...[ [7, '+7天'], [30, '+30天'], [90, '+90天'], [0, '永不过期'] ].map(([d, label]) =>
              h('button', { type: 'button', class: 'ghost-btn xs', onClick: () => setExpiryDays(d) }, label)
            )
          )
        )
      )
    ),
    h('div', 'panel-foot',
      h('span', 'muted-note', '内置常驻权益码：' + BUILTIN_CODES.map(([c, d]) => `${c} (${d})`).join(' · ')),
      issueBtn
    )
  );

  createForm.onsubmit = async e => {
    e.preventDefault();
    if (draft.busy || !canIssue || !picker.reportValidity()) return;
    const rewards = picker.values();
    if (!rewards.length) {
      notify('请至少选择 1 种兑换码奖励物品');
      return;
    }
    const code = codeInput.value.trim().toUpperCase();
    const quota = Number(quotaInput.value) || 0;
    const expires_at = expiryInput.value ? expiryInput.value.replace('T', ' ') + (expiryInput.value.length === 16 ? ':00' : '') : null;
    if (!window.confirm(`确认签发兑换码「${code}」（${quota ? '限 ' + quota + ' 人' : '不限名额'}）？\n奖励：${picker.summary()}`)) return;
    draft.busy = issueBtn.disabled = createForm.inert = picker.host.inert = true;
    try {
      const res = await api('codes.issue', { code, kind: kindSelect.value, quota, expires_at, rewards }, {signal});
      if (signal.aborted) return;
      notify(`兑换码 ${res.code} 已签发`);
      codeInput.value = '';
      remember();
      picker.clear();
      if (canList) loadCodes();
    } catch (err) {
      notify(err.message);
    } finally {
      draft.busy = issueBtn.disabled = createForm.inert = picker.host.inert = false;
    }
  };

  async function loadCodes() {
    clearTimeout(timer);
    const serial = ++revision;
    prev.disabled = next.disabled = true;
    pageStatus.textContent = '正在加载…';
    try {
      const res = await api('codes.list', {
        include_names: true, limit: 40, query: filterInput.value.trim() || undefined, after: before.at(-1) || undefined,
      }, { signal: reads.next() });
      if (serial !== revision || !listSlot.isConnected) return;
      const shown = res.codes || [];
      const names = res.item_names || {};
      if (res.total !== undefined) listTitle.textContent = `已签发兑换码（共 ${fmtNum(res.total)} 个，启用中 ${fmtNum(res.enabled)} 个）`;
      nextCursor = res.has_more && shown.length ? shown.at(-1).code : '';
      next.disabled = !nextCursor;
      pageStatus.textContent = `第 ${before.length} 页 · 本页 ${shown.length} 个`;
      tbody.replaceChildren(
          ...(shown.length
            ? shown.map(c => {
                const rewardStr = Object.entries(c.rewards || {}).map(([id, qty]) => `${names[id] || ('#' + id)} × ${fmtNum(qty)}`).join('、');
                return h('tr', null,
                  h('td', null,
                    h('strong', 'mono', c.code), ' ',
                    h('button', { type: 'button', class: 'ghost-btn xs', onClick: () => copyText(c.code, `已复制兑换码 ${c.code}`) }, '复制')
                  ),
                  h('td', null, c.kind === 'inherit' ? h('span', 'tag accent', '继承奖励') : h('span', 'tag', '普通兑换')),
                  h('td', null, c.enabled ? h('span', 'tag ok', '启用中') : h('span', 'tag danger', '已停用')),
                  h('td', 'mono', c.quota ? `限 ${fmtNum(c.quota)} 人` : '不限'),
                  h('td', 'mono muted-note', c.expires_at || '长期有效'),
                  h('td', 'muted-note', rewardStr),
                  h('td', null,
                    c.enabled && state.operations['codes.withdraw'] && h('div', 'row-actions',
                      h('button', {
                        type: 'button', class: 'danger-btn xs',
                        onClick: async event => {
                          if (!window.confirm(`确认停用兑换码「${c.code}」？停用后玩家将无法继续兑换。`)) return;
                          const button = event.currentTarget;
                          button.disabled = true;
                          try {
                            await api('codes.withdraw', { code: c.code }, {signal});
                            notify(`已停用兑换码 ${c.code}`);
                            if (listSlot.isConnected) await loadCodes();
                          } catch (err) { notify(err.message); }
                          finally { button.disabled = false; }
                        },
                      }, '停用')
                    )
                  )
                );
              })
            : [h('tr', null, h('td', { colSpan: '7', class: 'muted-note' }, '没有匹配的兑换码记录。'))])
      );
    } catch (err) {
      if (serial !== revision || !listSlot.isConnected) return;
      tbody.replaceChildren(h('tr', null, h('td', { colSpan: '7', class: 'alert-banner danger' }, err.message)));
      pageStatus.replaceChildren(h('button', { type: 'button', class: 'ghost-btn xs', onClick: loadCodes }, '重新加载'));
    } finally {
      if (serial === revision) prev.disabled = before.length < 2;
    }
  }

  if (canIssue) body.append(h('div', 'grid-mail', createForm, picker.host));
  if (canList) {
    body.append(listSlot);
    await loadCodes();
  }
}
