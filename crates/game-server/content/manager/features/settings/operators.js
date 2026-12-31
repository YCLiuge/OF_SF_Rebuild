import { h, notify, state } from '../../api.js';
import { groupTitle, operationTitle } from '../../operation-labels.js';

function childIndex(accounts) {
  const children = new Map();
  for (const account of accounts) {
    if (!children.has(account.delegated_by)) children.set(account.delegated_by, []);
    children.get(account.delegated_by).push(account);
  }
  return children;
}

function descendantsLosing(children, parent, lost) {
  const pending = [[parent, lost]], affected = [];
  while (pending.length) {
    const [from, removed] = pending.pop();
    for (const child of children.get(from) || []) {
      const inherited = removed.filter(p => child.operations.includes(p) && !child.direct_permissions?.includes(p));
      if (inherited.length) { affected.push(child.username); pending.push([child.username, inherited]); }
    }
  }
  return affected;
}

function permissions(names, initial, onChange, direct = []) {
  const selected = new Set(initial);
  const tree = h('div', 'permissions-tree');
  const count = h('output', 'tag');
  const search = h('input', { type: 'search', 'aria-label': '筛选权限', placeholder: '搜索权限或模块' });
  const filter = h('select', { 'aria-label':'按权限类型筛选' },
    ...[['all','全部权限'], ['selected','仅看已选'], ['read','只读查询'], ['write','修改数据'], ['operators','管理员委派']]
      .map(([value,label]) => h('option', {value}, label)));
  const none = h('p', 'muted-note', '没有匹配的权限。');
  const groups = new Map();
  for (const name of names) {
    // Preserve a previously assigned script permission unless the owner revokes it.
    if (name === 'realm.stop' && !selected.has(name)) continue;
    const group = groupTitle(name);
    if (!groups.has(group)) {
      const grid = h('div', 'permissions-grid');
      const section = h('details', null, h('summary', null, group), grid);
      tree.append(section);
      groups.set(group, { section, grid, items:[] });
    }
    const type = name.startsWith('operators.') ? 'operators' : state.operations[name]?.readOnly ? 'read' : 'write';
    const title = operationTitle(name);
    const mark = h('input', {
      type:'checkbox', checked:selected.has(name), onChange: () => {
        if (mark.checked) selected.add(name); else selected.delete(name);
        for (const [write,read] of [['deck.manage','deck.view'], ['sakura.manage','sakura.lines'], ['partners.manage','partners.view'], ['safety.set','safety.get'], ['incidents.review','incidents.list']]) {
          if (name === write && mark.checked) selected.add(read);
          if (name === read && !mark.checked) selected.delete(write);
        }
        update();
        onChange?.();
      },
    });
    const badge = direct.includes(name) || name.startsWith('deck.') || name.startsWith('sakura.') || name.startsWith('partners.') || name === 'mod.publish' || name === 'safety.set'
      || ['realm.start', 'realm.standby', 'realm.stop'].includes(name)
      ? '核心管理员直授' : { read:'只读', write:'修改', operators:'委派' }[type];
    const label = h('label', { dataset:{ permission:name } }, mark, h('span', null, title), h('small', 'tag', badge));
    const {grid, items} = groups.get(group);
    items.push({name, type, label, mark, text:(group + ' ' + title + ' ' + name).toLowerCase()});
    grid.append(label);
  }
  tree.append(none);
  let filtered = false;
  function update() {
    count.textContent = '已选 ' + selected.size + ' 项';
    const query = search.value.trim().toLowerCase();
    const filtering = !!query || filter.value !== 'all';
    let any = false;
    for (const group of groups.values()) {
      const { section, items } = group;
      let matches = false;
      for (const { name, type, label, mark, text } of items) {
        mark.checked = selected.has(name);
        const allowed = filter.value === 'all' || filter.value === type || (filter.value === 'selected' && mark.checked);
        label.hidden = !allowed || !text.includes(query);
        matches ||= !label.hidden;
      }
      any ||= matches;
      section.hidden = !matches;
      if (filtering && !filtered) group.wasOpen = section.open;
      if (filtering) section.open = matches;
      else if (filtered) section.open = group.wasOpen;
      else if (names.length <= 5) section.open = true;
    }
    none.hidden = any;
    filtered = filtering;
  }
  search.oninput = filter.onchange = update;
  search.onkeydown = e => { if (e.key === 'Enter') e.preventDefault(); };
  update();
  return {
    node: h('div', 'permission-picker', h('div', 'toolbar', search, filter, count), tree), selected,
    reset() { selected.clear(); search.value = ''; filter.value = 'all'; update(); }
  };
}

export async function renderOperators(mount, ctx, opts = {}) {
  const root = state.identity?.role === 'root';
  const api = ctx.api;
  const { accounts, can_create: canCreate, grantable_operations: grantable } = await ctx.api('/admin/v1/operators');
  let children = childIndex(accounts);
  const choice = h('select', { 'aria-label': '选择管理员' });
  function syncOptions(selected) {
    choice.replaceChildren(...accounts.map(account => h('option', { value:account.username },
      account.username + (account.role === 'root' ? ' · 核心管理员' : ''))));
    if (accounts.some(a => a.username === selected)) choice.value = selected;
  }
  syncOptions();
  async function refreshAccounts() {
    try {
      const fresh = await api('/admin/v1/operators');
      accounts.splice(0, accounts.length, ...fresh.accounts);
      children = childIndex(accounts);
      syncOptions(choice.value);
    } catch (err) {
      if (mount.isConnected) notify('操作已完成，但账号列表更新失败。请刷新后再操作。', 6000, 'warn');
    }
  }
  const picker = h('label', 'operator-choice', root ? '管理账号' : '我创建的账号', choice);
  const editor = h('div', 'operator-editor');
  const createBox = h('details', 'operator-create');
  const username = h('input', { name: 'username', required: true, autocomplete: 'off', minLength: 3, maxLength: 40 });
  const password = h('input', { name: 'password', type: 'password', required: true, autocomplete: 'new-password', minLength: 8, maxLength: 128 });
  const initial = permissions(grantable, []);
  const initialBox = h('details', 'initial-grants', h('summary', null, '设置初始权限'), initial.node);
  const submit = h('button', { type: 'submit', class: 'solid-btn' }, '创建管理员');
  const error = h('p', { role: 'status', class: 'form-feedback' });
  const create = h('form', 'granted-operation', h('div', 'op-fields', h('label', null, '新管理员账号', username,
      h('small', 'muted-note', '3 至 40 个字符，可用中文、字母、数字、点、下划线和短横线。')),
      h('label', null, '初始密码', password, h('small', 'muted-note', '8 至 128 个字符。'))),
    h('p','muted-note', root ? '初始权限默认为空，创建后仍可调整。' : '只能委派自己已有的权限。账号创建后，只有核心管理员可以修改权限。'),
    initialBox, h('div', 'op-submit', submit), error);
  create.onsubmit = async e => {
    e.preventDefault();
    if (submit.disabled || choice.disabled || !canCreate) return;
    if (username.value.trim().normalize('NFKC').toLowerCase() === 'root') {
      error.textContent = 'root 为核心管理员保留账号，请更换账号名。';
      return;
    }
    create.inert = editor.inert = choice.disabled = submit.disabled = true; error.textContent = '';
    try {
      const account = await api('/admin/v1/operators', {
        username: username.value.trim(), password: password.value, operations: [...initial.selected].sort(),
      }, { method: 'POST' });
      if (!mount.isConnected) return;
      accounts.push(account);
      children = childIndex(accounts);
      choice.append(h('option', { value: account.username }, account.username));
      choice.value = account.username;
      create.reset(); initial.reset(); initialBox.open = false; createBox.open = false;
      ctx.setDirty(false); draw(); notify('管理员 ' + account.username + ' 已创建。');
    } catch (err) { error.textContent = err.message; }
    finally {
      create.inert = editor.inert = choice.disabled = submit.disabled = false;
      if (!createBox.open) choice.focus();
    }
  };
  createBox.append(h('summary', null, '新建管理员'), create);
  createBox.open = canCreate && (!!opts.create || !accounts.length);
  let displayed;
  let deleting = false;
  function draw() {
    displayed = choice.value;
    picker.hidden = !accounts.length || createBox.open;
    editor.hidden = createBox.open;
    const account = accounts.find(a => a.username === displayed);
    editor.replaceChildren();
    if (!account) return;
    if (account.role === 'root' || account.username === 'root') {
      editor.append(h('p', null, '核心管理员拥有全部区服管理权限，不能删除或修改权限。'));
      return;
    }
    const deleteButton = account.can_delete && account.username !== state.identity.username && h('button', {
      type: 'button', class: 'danger-btn', onClick: async () => {
        if (deleting || choice.disabled || submit.disabled ||
            !window.confirm('删除管理员「' + account.username + '」？其登录会话将失效，下级会失去从该账号继承的权限。') ||
            !ctx.confirmLeave()) return;
        ctx.setDirty(false);
        editor.inert = deleting = deleteButton.disabled = choice.disabled = submit.disabled = true;
        try {
          const result = await api('/admin/v1/operators/delete', { username: account.username, revision: account.revision });
          if (!mount.isConnected) return;
          const selectedIndex = choice.selectedIndex;
          accounts.splice(accounts.indexOf(account), 1);
          choice.remove(selectedIndex);
          notify('已删除管理员 ' + account.username + '。' + (result.affected_descendants
            ? '已收回 ' + result.affected_descendants + ' 个下级账号继承的权限。' : ''));
          if (root && children.has(account.username)) await refreshAccounts();
          else children = childIndex(accounts);
        } catch (err) { notify(err.message); }
        finally {
          editor.inert = deleting = deleteButton.disabled = choice.disabled = submit.disabled = false;
          if (mount.isConnected) draw();
        }
      }
    }, '删除管理员');
    if (!root) {
      editor.append(account.operations.length
        ? h('ul', 'permission-summary', ...account.operations.map(name => h('li', null, operationTitle(name))))
        : h('p', 'muted-note', '此账号尚未分配操作权限。'));
      if (deleteButton) editor.append(h('div', 'op-submit', deleteButton));
      return;
    }
    async function save() {
      if (apply.disabled || deleting || choice.disabled || submit.disabled) return;
      editor.inert = apply.disabled = choice.disabled = submit.disabled = true;
      try {
        const next = await api('/admin/v1/operators/permissions', {
          username: account.username, operations: [...perms.selected].sort(), revision: account.revision
        });
        if (!mount.isConnected) return;
        Object.assign(account, next); ctx.setDirty(false);
        notify('已保存 ' + account.username + ' 的权限。' + (next.affected_descendants ? '同步收回 ' + next.affected_descendants + ' 个下级账号的对应权限。' : ''));
        if (next.affected_descendants) await refreshAccounts();
        draw();
      } catch (err) { notify(err.message); apply.disabled = false; }
      finally { editor.inert = choice.disabled = submit.disabled = false; }
    }
    const apply = h('button', { type: 'button', class: 'solid-btn', disabled: true, onClick: save }, '保存权限');
    const preview = h('p', { class: 'muted-note', 'aria-live': 'polite' });
    const perms = permissions(grantable, account.operations, () => {
      const dirty = perms.selected.size !== account.operations.length || account.operations.some(p => !perms.selected.has(p));
      const lost = account.operations.filter(p => !perms.selected.has(p));
      const affected = lost.length ? descendantsLosing(children, account.username, lost) : [];
      const added = perms.selected.size - account.operations.length + lost.length;
      preview.textContent = dirty ? '新增 ' + added + ' 项，收回 ' + lost.length + ' 项。保存后该账号须重新登录。' +
        (affected.length ? '将同时收回 ' + affected.length + ' 个下级账号的对应权限：' + affected.slice(0, 6).join('、') + (affected.length > 6 ? ' 等' : '') : '') : '';
      apply.disabled = !dirty;
      ctx.setDirty(dirty, { save, discard: () => { if (!choice.disabled) { ctx.setDirty(false); draw(); } } });
    }, account.direct_permissions);
    editor.append(h('h2', null, account.username + ' 的权限'));
    if (account.delegated_by) editor.append(h('p', 'muted-note', '授权上级为 ' + account.delegated_by + '。核心管理员直接授予的单项权限不随上级权限收回。'));
    editor.append(perms.node, preview, h('div', 'op-submit', deleteButton || null, apply));
  }
  choice.onchange = () => { if (!ctx.confirmLeave()) { choice.value = displayed; return; } draw(); };
  createBox.addEventListener('toggle', () => {
    if (createBox.open && (choice.disabled || !ctx.confirmLeave())) { createBox.open = false; return; }
    if (createBox.open) draw();
    else {
      picker.hidden = !accounts.length;
      editor.hidden = false;
    }
  });
  mount.replaceChildren(h('h1', 'wb-title', '管理员权限'), h('section', 'panel panel-body',
    canCreate ? createBox : null, picker, editor,
    !canCreate && !accounts.length ? h('p', 'muted-note', '没有你创建的管理员账号。') : null));
  draw();
  if (opts.create && canCreate) username.focus();
}

