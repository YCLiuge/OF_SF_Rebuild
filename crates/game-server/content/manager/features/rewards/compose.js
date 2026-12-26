import { api, state, h, notify, readScope } from '../../api.js';
import { rewardPicker } from '../../reward_picker.js';

export function render({ body, draft, signal, reload }) {
  // One delivery key belongs to the draft, including after a tab switch
  // or a response lost in transit. A new message gets a new key.
  const requestId = draft.mail.requestId ??= crypto.randomUUID();
  const lookup = readScope(signal);
  const picker = rewardPicker('mail', items => {
    draft.mail.rewards = items;
    syncPreview();
  }, { signal });

  const scopeSelect = h('select', { name: 'scope' },
    h('option', { value: 'account' }, '指定单个玩家账号'),
    h('option', { value: 'existing' }, '全服：当前已注册全体玩家'),
    h('option', { value: 'ongoing' }, '全服：含有效期内新加入玩家')
  );
  scopeSelect.value = draft.mail.scope;

  const userInput = h('input', {
    type: 'text', name: 'username', class: 'mono grow',
    value: draft.mail.username, placeholder: '输入目标登录账号…',
  });
  const quickLookupInput = h('input', { type: 'search', class: 'grow', placeholder: '按昵称 / UID 搜索玩家填入…' });
  const lookupResults = h('div', 'preset-chips');
  quickLookupInput.oninput = () => { lookup.cancel(); lookupResults.replaceChildren(); };
  quickLookupInput.onkeydown = event => {
    if (event.key !== 'Enter' || event.isComposing) return;
    event.preventDefault();
    lookupDrawer.querySelector('button').click();
  };
  const lookupDrawer = h('div', 'drawer',
    h('div', 'toolbar',
      quickLookupInput,
      h('button', {
        type: 'button', class: 'ghost-btn xs',
        onClick: async () => {
          const q = quickLookupInput.value.trim();
          if (!q) return;
          const search = lookup.next();
          try {
            const res = state.operations['accounts.list']
              ? await api('accounts.list', { query: q, limit: 10 }, { signal:search })
              : await api('accounts.find', { field: /^\d+$/.test(q) ? 'uid' : 'nickname', value: q }, { signal:search });
            if (search.aborted) return;
            const list = res.accounts || [];
            lookupResults.replaceChildren(
              ...(list.length
                ? list.map(a => h('button', {
                    type: 'button', class: 'ghost-btn xs',
                    onClick: () => {
                      userInput.value = a.username;
                      draft.mail.username = a.username;
                      lookupDrawer.hidden = true;
                      syncPreview();
                    },
                  }, `${a.nickname || '未建角'} · ${a.username}${a.uid ? ' (UID ' + a.uid + ')' : ''}`))
                : [h('span', 'muted-note', '未找到匹配玩家')])
            );
          } catch (err) { notify(err.message); }
        },
      }, '搜索'),
      h('button', { type: 'button', class: 'ghost-btn xs', onClick: () => { lookupDrawer.hidden = true; } }, '收起')
    ),
    lookupResults
  );
  lookupDrawer.hidden = true;

  const accountRow = h('div', 'field span-2',
    h('span', null, '收件玩家登录账号 *',
      (state.operations['accounts.list'] || state.operations['accounts.find']) && h('button', {
        type: 'button', class: 'ghost-btn xs',
        onClick: () => { lookupDrawer.hidden = !lookupDrawer.hidden; if (!lookupDrawer.hidden) quickLookupInput.focus(); },
      }, '按昵称 / UID 查找')
    ),
    userInput,
    lookupDrawer
  );

  const daysInput = h('input', { type: 'number', name: 'days', class: 'mono', min: '1', max: '365', value: String(draft.mail.days), required: true });
  const titleInput = h('input', { type: 'text', name: 'title', maxLength: '100', value: draft.mail.title, placeholder: '例如：周末维护补偿与补给', required: true });
  const senderInput = h('input', { type: 'text', name: 'sender', maxLength: '50', value: draft.mail.sender, required: true });
  const bodyInput = h('textarea', { name: 'body', rows: '5', maxLength: '2000', placeholder: '输入游戏内信件正文（支持换行，最长 2000 字）…', required: true }, draft.mail.body);

  const previewTitle = h('strong', null);
  const previewMeta = h('span', 'muted-note mono');
  const previewBody = h('div', 'mail-preview-body');
  const previewRewards = h('div', 'pill-cloud');

  function syncScope() {
    const single = scopeSelect.value === 'account';
    accountRow.hidden = !single;
    userInput.required = single;
    draft.mail.scope = scopeSelect.value;
    syncPreview();
  }
  function syncPreview() {
    draft.mail.username = userInput.value.trim();
    draft.mail.title = titleInput.value;
    draft.mail.sender = senderInput.value;
    draft.mail.body = bodyInput.value;
    draft.mail.days = Number(daysInput.value) || 30;
    previewTitle.textContent = titleInput.value.trim() || '（未填写邮件标题）';
    previewMeta.textContent = `${senderInput.value.trim() || '区服管理'} · 有效期 ${draft.mail.days} 天`;
    previewBody.textContent = bodyInput.value.trim() || '（邮件正文预览）';
    const summary = picker.summary();
    previewRewards.replaceChildren(
      summary ? h('span', 'tag accent', '附件：' + summary) : h('span', 'muted-note', '无物品附件')
    );
  }

  scopeSelect.onchange = syncScope;
  for (const el of [userInput, daysInput, titleInput, senderInput, bodyInput]) el.oninput = syncPreview;

  const sendBtn = h('button', { type: 'submit', class: 'solid-btn' }, '立即投递邮件');
  const resetBtn = h('button', {
    type: 'button', class: 'ghost-btn',
    onClick: () => {
      draft.mail = { scope: scopeSelect.value, username: '', title: '', sender: '区服管理', body: '', days: 30, rewards: [] };
      reload();
    },
  }, '清空重写');
  const resultBanner = h('div');

  const templateBar = h('div', 'preset-chips',
    h('span', 'muted-note', '快捷信纸模板：'),
    ...[
      ['周末补给', '周末花园补给已送达', '罗塔事务局', '亲爱的队长：\n感谢本周陪伴，已为您备好周末探索补给，祝在罗塔花园旅途愉快！'],
      ['维护补偿', '区服例行维护补偿通知', '区服管理', '亲爱的队长：\n区服例行更新与维护已完成，特奉上维护心意补给，感谢您的耐心等待。'],
      ['节庆贺礼', '特别庆典纪念贺礼', '樱庭庆典筹备组', '亲爱的队长：\n广场庆典现已开启，换上心仪装扮前往舞台打卡吧！随信附上纪念贺礼。'],
    ].map(([label, tTitle, tSender, tBody]) =>
      h('button', {
        type: 'button',
        class: 'ghost-btn xs',
        onClick: () => {
          titleInput.value = tTitle;
          senderInput.value = tSender;
          bodyInput.value = tBody;
          syncPreview();
          notify(`已套用「${label}」信件模板`, 1800, 'ok');
        },
      }, label)
    )
  );

  const formPanel = h('form', 'panel',
    h('div', 'panel-head',
      h('h2', null, '撰写游戏邮件'),
      h('span', 'muted-note mono', `投递批次 ${requestId.slice(0, 8)}`)
    ),
    h('div', 'panel-body',
      resultBanner,
      templateBar,
      h('div', 'field-grid',
        h('label', 'field', h('span', null, '投递范围'), scopeSelect),
        h('label', 'field', h('span', null, '邮件有效期（天）'), daysInput),
        accountRow,
        h('label', 'field', h('span', null, '邮件标题 *'), titleInput),
        h('label', 'field', h('span', null, '发件人署名 *'), senderInput),
        h('label', 'field span-2', h('span', null, '信件正文 *'), bodyInput)
      ),
      h('div', 'mail-preview',
        h('div', 'mail-preview-head', previewTitle, previewMeta),
        previewBody,
        previewRewards
      )
    ),
    h('div', 'panel-foot',
      h('span', 'muted-note', '投递后在线玩家回城或重开信箱即可收取附件。'),
      h('div', 'row-actions', resetBtn, sendBtn)
    )
  );

  formPanel.onsubmit = async e => {
    e.preventDefault();
    if (draft.busy || !picker.reportValidity()) return;
    const targetDesc = scopeSelect.value === 'account' ? `账号「${userInput.value.trim()}」` : scopeSelect.selectedOptions[0].textContent;
    draft.busy = sendBtn.disabled = formPanel.inert = picker.host.inert = true;
    try {
      const payload = {
        request_id: requestId,
        scope: scopeSelect.value,
        title: titleInput.value.trim(),
        sender: senderInput.value.trim(),
        body: bodyInput.value,
        days: Number(daysInput.value) || 30,
        rewards: picker.values(),
      };
      if (scopeSelect.value === 'account') payload.username = userInput.value.trim();
      const message = `确认向 ${targetDesc} 投递邮件「${payload.title}」？\n有效期 ${payload.days} 天。` +
        (payload.rewards.length > 16 ? '每位收件人将收到以下全部附件，数量较多时将分多封投递。' : '');
      if (!await picker.confirm(message, '确认投递') || signal.aborted) return;
      const res = await api('mail.send', payload, {signal});
      if (signal.aborted) return;
      draft.mail = { scope: payload.scope, username: '', title: '', sender: payload.sender, body: '', days: 30, rewards: [] };
      sendBtn.textContent = '已投递';
      resultBanner.replaceChildren(
        h('div', { class: 'alert-banner ok', style: undefined },
          `邮件已登记投递（批次 #${res.id}，当时覆盖 ${res.recipients_at_issue} 名玩家）。 `,
          res.mail_count > 1 && `每人分 ${res.mail_count} 封投递。 `,
          h('button', {
            type: 'button', class: 'ghost-btn xs',
            onClick: reload,
          }, '再写一封')
        )
      );
      body.replaceChildren(resultBanner);
      notify(`邮件批次 #${res.id} 已投递`);
    } catch (err) {
      if (!signal.aborted) notify(err.message);
    } finally {
      draft.busy = sendBtn.disabled = formPanel.inert = picker.host.inert = false;
    }
  };

  if (draft.mail.rewards.length) picker.setItems(draft.mail.rewards);
  syncScope();
  body.replaceChildren(h('div', 'grid-mail', formPanel, picker.host));
}
