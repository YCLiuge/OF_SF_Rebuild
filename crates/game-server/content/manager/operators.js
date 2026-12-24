import { h, state, LIFECYCLE_LABELS, fmtNum } from './api.js';
import { operationTitle, groupTitle } from './operation-labels.js';
import { field, fieldLabel, fieldWire } from './operation-fields.js';

function summary(name, value) {
  switch (name) {
    case 'realm.status':
      return '区服' + (LIFECYCLE_LABELS[value.lifecycle] || '状态未知') +
        (value.accounts == null ? '' : ' · 玩家账号 ' + fmtNum(value.accounts) + ' 个');
    case 'accounts.list':
    case 'accounts.find':
      return '本次返回 ' + value.accounts.length + ' 个玩家账号';
    case 'capacity.get':
    case 'capacity.set':
      return '当前连接上限 ' + fmtNum(value.limit);
    case 'maintenance.get':
    case 'maintenance.set':
      return value.enabled ? '区服维护中' + (value.reason ? ' · ' + value.reason : '') : '区服正常开放';
    case 'mail.send':
      return '邮件批次 #' + value.id + ' 已投递，覆盖 ' + fmtNum(value.recipients_at_issue) + ' 名玩家';
    case 'codes.issue':
      return '已签发兑换码「' + value.code + '」';
    default:
      return '';
  }
}

// Only operations returned by the backend are offered here. Narrowly delegated
// accounts can use a single operation without needing an entire dashboard's reads.
import { editorFor } from './app/plugins.js';

export function renderGranted(mount, ctx, opts = {}) {
  const operations = Object.entries(state.operations).filter(([,spec]) => spec.availability !== 'stopped');
  mount.replaceChildren(h('h1', 'wb-title', '管理操作目录'));
  if (!operations.length) {
    mount.append(h('p', 'panel panel-body', '此账号尚未分配管理权限。请联系核心管理员。'));
    return;
  }
  const groups=new Map();
  for (const [name] of operations) {
    const group=groupTitle(name);
    if (!groups.has(group)) groups.set(group,h('optgroup',{label:group}));
    groups.get(group).append(h('option',{value:name},operationTitle(name)));
  }
  const choice = h('select', { 'aria-label': '选择管理操作' }, ...groups.values());
  if (operations.some(([name]) => name === opts.operation)) choice.value = opts.operation;
  const form = h('form', 'granted-operation panel panel-body');
  const result = h('pre');
  const feedback=h('p',{role:'status',class:'form-feedback'});
  const detail=h('details',{class:'op-result',hidden:true},h('summary',null,'查看返回数据'),result);
  function resetBatch() {
    const operationId = form.elements.namedItem('operation_id');
    if (operationId) { operationId.value = crypto.randomUUID().replaceAll('-',''); operationId.readOnly = true; }
    const requestId = form.elements.namedItem('request_id');
    if (requestId) requestId.value = crypto.randomUUID();
  }
  const target = () => choice.value === opts.operation && opts.target && form.elements.namedItem('account_ref')?.value === opts.values?.account_ref
    ? '玩家「' + opts.target + '」' : '';
  function show() {
    const spec = state.operations[choice.value], schema = spec.inputSchema;
    if (choice.value === 'realm.standby' || choice.value === 'realm.start') {
      const stop = choice.value === 'realm.standby';
      form.replaceChildren(h('h2', null, operationTitle(choice.value)),
        h('p', 'muted-note', stop
          ? '停止游戏服务后，管理端仍可登录。获得开服权限的管理员可以在此重新开服。'
          : '区服正在运行。停服完成后，此页面会自动显示开服按钮。'),
        h('div', 'op-submit', stop
          ? h('button', { type:'button', class:'danger-btn', 'data-standby':true, onClick:ctx.standby }, '安全停服')
          : h('button', { type:'button', class:'ghost-btn',
              onClick:() => document.dispatchEvent(new Event('manager-check-lifecycle')) }, '刷新区服状态')));
      return;
    }
    const dedicated = editorFor(choice.value);
    if (dedicated) {
      if (dedicated.tab === 'safety' && !ctx.canVisit('duty','safety')) {
        form.replaceChildren(h('p','muted-note','请先取得「查看检测阈值与聊天限速」权限。'));
        return;
      }
      form.replaceChildren(h('h2',null,operationTitle(choice.value)), h('p','muted-note',spec.description),
        h('div',null,h('button',{type:'button',class:'solid-btn',onClick:()=>ctx.go(dedicated.id,{tab:dedicated.tab})},dedicated.label)));
      return;
    }
    const fields = Object.entries(schema.properties || {}).map(([key, prop]) => {
      if (key === 'images' && state.identity?.role !== 'root') {
        if (choice.value !== 'notice.edit') return null;
        return h('label', 'check-line', h('input', { type:'checkbox', name:'images', value:'[]' }), '移除公告的全部附图');
      }
      return field(choice.value,key,prop,(schema.required || []).includes(key),
        choice.value === opts.operation ? opts.values?.[key] : undefined);
    });
    form.replaceChildren(h('div','op-heading',h('h2',null,operationTitle(choice.value)),h('span','tag',groupTitle(choice.value))),
      h('div','op-fields',...fields),
      h('div','op-submit',h('button', { type: 'submit', class: 'solid-btn' }, spec.readOnly ? '查询' : operationTitle(choice.value))),
      feedback, detail);
    result.textContent = feedback.textContent = ''; detail.hidden=true; detail.open=false;
    if (target()) {
      form.elements.namedItem('account_ref').readOnly = true;
      form.querySelector('.op-heading').append(h('strong', null, target()));
    }
    resetBatch();
  }
  form.addEventListener('submit', async e => {
    e.preventDefault();
    const name = choice.value, spec = state.operations[name], fields = spec.inputSchema.properties || {};
    const parts = [], query = new URLSearchParams();
    const submit = form.querySelector('[type=submit]');
    if (!submit || submit.disabled) return;
    try {
      for (const [key, value] of new FormData(form)) {
        if (!value.length) continue;
        let wire, queryValue;
        try { ({wire,query:queryValue}=fieldWire(form.elements.namedItem(key),fields[key])); }
        catch { throw Error('请检查「'+fieldLabel(name,key)+'」的输入格式。'); }
        query.set(key,queryValue);
        parts.push(JSON.stringify(key) + ':' + wire);
      }
      let subject = target() || '当前区服', action = operationTitle(name);
      if (['accounts.ban','accounts.mute','accounts.unban','accounts.unmute','accounts.kick'].includes(name)) {
        subject = target() || '账号引用「' + form.elements.account_ref.value.trim() + '」';
        if (name === 'accounts.ban' || name === 'accounts.mute') {
          const duration = form.elements.duration_seconds?.value.trim(), expiry = form.elements.expires_at?.value;
          if (duration && expiry) throw Error('请选择时长或截止时间中的一项。');
          if (!form.elements.reason.value.trim()) throw Error('请填写处置原因。');
          action += duration ? ' ' + duration + ' 秒' : expiry ? '至 ' + expiry.replace('T',' ') + '（北京）' : '，长期生效，直至手动解除';
        }
      }
      if (!spec.readOnly && !window.confirm('对' + subject + '执行「' + action + '」？')) return;
      form.inert = submit.disabled = choice.disabled = true;
      feedback.textContent = spec.readOnly ? '正在查询…' : '正在提交…';
      const value = spec.readOnly
        ? await ctx.api('/admin/v1/operations/' + name + (query.size ? '?' + query : ''), undefined, { method: 'GET' })
        : await ctx.api(name, '{' + parts.join(',') + '}', { method: 'POST' });
      if (!form.isConnected) return;
      result.textContent = JSON.stringify(value, null, 2);
      feedback.textContent = summary(name, value) || (spec.readOnly ? '查询完成' : operationTitle(name)+'已完成');
      detail.hidden=false; detail.open=spec.readOnly;
      const password = form.elements.namedItem('new_password');
      if (password) password.value = '';
      resetBatch();
    } catch (error) { result.textContent = ''; detail.hidden=true; feedback.textContent=error.message; }
    finally { form.inert = submit.disabled = choice.disabled = false; }
  });
  choice.addEventListener('change', show);
  mount.append(h('label','op-picker',h('span',null,'选择管理操作'),choice), form);
  show();
}
