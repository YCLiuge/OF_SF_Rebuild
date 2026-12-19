import { h, fmtTime, notify } from '../../api.js';
import { collectFiles, sendObjects, sizeText, changes, isAddon, moduleRows, validateDraft, publication } from './mod-files.js';

const button = (text, onClick, style = 'ghost-btn sm') => h('button', { type:'button', class:style, onClick }, text);
const kinds = { host:'宿主', module:'模块', data:'数据', media:'媒体' };
const isCore = f => f.type === 'host' || f.module_id === 'logic_main' || f.path === 'UserLibs/Chat.Client.dll';
const rollout = '签名后，已开启受管 Mod 的 PC 玩家会在下次启动时同步。独立扩展由玩家在左 Alt+6 → 扩展 中确认，代码变更后需再确认。安卓只同步兼容资源。';
const names = new Map(Object.entries({
  chinese_chess:'中国象棋', draw_guess:'你画我猜', arcade:'街机', local_home:'本地家园',
  home_editor:'家园编辑器', game_optimizer:'游戏优化', chat_guard:'聊天辅助',
  map_hot_update:'地图更新', memorial_placement:'纪念物摆放', ofsf_catalog:'玩法目录',
  ofsf_sdk_pack:'Community 邀请菜单',
}));
const moduleTitle = id => names.get(id) ?? (id.startsWith('ofsdk_') ? id.slice(6) : id);

export async function mountPublisher(host, ctx) {
  const request = body => ctx.api('mod.publish', body, {signal:ctx.signal});
  const summary = h('div', 'panel-head');
  const work = h('div', 'panel-body mod-stack');
  const log = h('div', 'panel-body world-rows');
  const report = h('p', {class:'muted-note', role:'status', 'aria-live':'polite'});
  const meter = h('progress', {max:1, value:0, hidden:true, 'aria-label':'上传进度'});
  const status = h('div', 'mod-progress', meter, report);
  const display = h('section', 'panel', summary, status, work);
  const history = h('section', 'panel', h('div', 'panel-head', h('h2', null, '发布历史')), log);
  host.replaceChildren(h('div', 'mod-workspace', display, history));
  let current, draft = [], busy = false, find = '', filter = 'all';
  const diff = () => changes(current?.files ?? [], draft);
  const changed = () => current && diff().size > 0;

  async function run(action) {
    if (busy || ctx.signal.aborted) return;
    busy = display.inert = history.inert = true;
    report.textContent = '';
    report.className = 'muted-note';
    try { await action(); }
    catch (err) {
      if (ctx.signal.aborted) return;
      report.textContent = err.message;
      report.className = 'alert-banner danger';
      notify(err.message, 5500, 'danger');
    } finally {
      busy = display.inert = history.inert = false;
      meter.hidden = true;
    }
  }

  function use(data) {
    current = data;
    draft = data.files.slice();
    find = '';
    filter = 'all';
    draw();
  }

  function reload() {
    if (changed() && !confirm('重新读取将放弃还未发布的文件变更。继续吗？')) return;
    return run(async () => {
      report.textContent = '正在读取当前版本…';
      const data = await request({action:'status'});
      report.textContent = '';
      use(data);
    });
  }

  function restore(sequence) {
    if (changed() && !confirm('用历史版本替换当前草稿？')) return;
    run(async () => {
      const data = await request({action:'status',sequence});
      if (data.sequence !== current.sequence) throw Error('已有新版本，请先重新读取。');
      draft = validateDraft(data.files, current.limits);
      filter = 'all';
      find = '';
      draw();
      report.textContent = '已载入第 ' + sequence + ' 版。核对差异后，可将它重新发布为新版本。';
      summary.scrollIntoView({block:'center'});
    });
  }

  function select(files, target) {
    if (!files.length) return;
    run(async () => {
      if (target && (files.length !== 1 || files[0].name !== target.path.split('/').at(-1)))
        throw Error('更新 ' + target.module_id + ' 时请选择同名文件 ' + target.path.split('/').at(-1));
      const known = new Map();
      for (const {file} of current.inactive_modules ?? []) known.set(file.path.toLowerCase(),file);
      for (const file of [...current.files,...draft]) known.set(file.path.toLowerCase(),file);
      draft = await collectFiles(draft, files, current.limits, ctx.signal, [...known.values()]);
      find = '';
      filter = 'all';
      draw();
      report.textContent = changed() ? '文件已在本机核对，等待发布。' : '所选文件与当前版本一致。';
    });
  }

  function publish() {
    const changeset = diff();
    if (!changeset.size) return;
    const modules = new Map(moduleRows(current,draft).map(row => [row.file.path,row]));
    const edits = [...changeset].map(([path,label]) => {
      const row = modules.get(path);
      return row?.change ? row.change.slice(1) + '　' + row.file.module_id + '　' + path : label + '　' + path;
    });
    const preview = edits.slice(0,8);
    if (edits.length > preview.length) preview.push('另有 ' + (edits.length - preview.length) + ' 处变更');
    if (!confirm('向 ' + current.realm + ' / ' + current.channel + ' 签名发布第 ' +
      (current.sequence + 1) + ' 版？共 ' + edits.length + ' 处变更。\n\n' + preview.join('\n') +
      '\n\n' + rollout + '\n请确认所有 DLL 均来自可信作者。')) return;
    run(async () => {
      meter.hidden = false;
      meter.value = 0;
      const payload = publication(current,draft);
      if (new TextEncoder().encode(JSON.stringify(payload)).length > 65536)
        throw Error('文件表超过 64 KiB，请减少文件数量或缩短路径。');
      if (payload.action === 'publish') await sendObjects(request, current, draft, ctx.signal, (sent,total) => {
        meter.value = sent / total;
        report.textContent = '上传变更文件　' + sizeText(sent) + ' / ' + sizeText(total);
      });
      ctx.signal.throwIfAborted();
      report.textContent = '正在验签并切换版本…';
      const saved = await request(payload);
      use(saved);
      report.textContent = '已签发第 ' + saved.sequence + ' 版，资源服务会自动读取新清单。';
      notify(report.textContent);
    });
  }

  async function edit(next, id) {
    await run(() => {
      draft = validateDraft(next, current.limits);
      draw();
      report.textContent = changed() ? '草稿已更新。签名发布后才会更改服务器清单。' : '当前清单没有变更。';
    });
    if (!id || ctx.signal.aborted || !work.isConnected) return;
    const row = work.querySelector('[data-module="' + CSS.escape(id) + '"]:not([hidden])');
    const focus = row?.querySelector('.row-actions button:last-child') ?? work.querySelector('[aria-label="筛选清单"]');
    focus?.focus({preventScroll:true});
  }

  function moduleCard({file,live,sequence,version,enabled,change}) {
    const name = file.module_id;
    const title = moduleTitle(name);
    const info = [file.path, '加载顺序 ' + (file.priority ?? '默认'), sizeText(file.size)];
    if (sequence) info.push('第 ' + sequence + ' 版' + (version ? ' · ' + version : ''));
    const row = h('article', {class:'mod-item', dataset:{module:name, enabled:enabled ? 'yes' : 'no'}});
    const tools = h('div', 'row-actions');
    if (enabled && live) {
      const picker = h('input',{type:'file',accept:'.dll',hidden:true});
      picker.onchange = () => { select([...picker.files],file); picker.value = ''; };
      tools.append(picker,button('更新',()=>picker.click(),'ghost-btn xs'));
    }
    const without = () => draft.filter(f => f !== file);
    if (enabled && change) {
      const undo = live ? '撤销更新' : sequence ? '撤销启用' : '撤销新增';
      tools.append(button(undo,()=>edit(live ? [...without(),live] : without(), name),'ghost-btn xs'));
    } else {
      const toggle = button(enabled ? '停用' : live ? '撤销停用' : '启用',
        () => edit(enabled ? without() : [...draft,file], name), 'ghost-btn xs mod-toggle');
      toggle.setAttribute('aria-label', toggle.textContent + ' ' + name);
      tools.append(toggle);
    }
    if (change) tools.prepend(button('核对变更', review, 'ghost-btn xs mod-review'));
    row.append(h('div','world-row-main',
      h('div','world-row-title', h('strong',null,title),
        h('span',change ? 'tag accent' : enabled ? 'tag ok' : 'tag',change || (enabled ? '已启用' : '已停用'))),
      h('div','world-row-desc',info.join(' · ')),
      h('small',{class:'muted-note mono',title:file.sha256},name + ' · SHA-256 ' + file.sha256.slice(0,12))), tools);
    return row;
  }

  function review() {
    filter = 'changed';
    find = '';
    draw();
    summary.scrollIntoView({block:'center'});
    work.querySelector('[aria-label="筛选清单"]').focus({preventScroll:true});
  }

  function draw() {
    summary.replaceChildren(h('h2', null, current.enabled ?
      current.realm + ' / ' + current.channel + ' · 第 ' + current.sequence + ' 版' : '受管 Mod'),
      button('重新读取', reload));
    history.hidden = !current.enabled;
    if (!current.enabled) {
      work.replaceChildren(h('p', 'muted-note', '此区服尚未启用受管 Mod 发布。'));
      return;
    }
    log.replaceChildren(...current.history.map(row => h('div','world-row',
      h('div','world-row-main', h('strong',null,'第 ' + row.sequence + ' 版'),
        h('p','muted-note',fmtTime(row.issued_at) + ' · ' + row.file_count + ' 个文件')),
      row.sequence === current.sequence ? h('span','tag accent','当前') : button('载入此版', () => restore(row.sequence), 'ghost-btn xs'))));
    const changeset = diff();
    const send = button('签名并发布', publish, 'solid-btn sm');
    send.disabled = changeset.size === 0;
    const input = h('input',{type:'file',multiple:true,hidden:true});
    const folder = h('input',{type:'file',webkitdirectory:true,multiple:true,hidden:true});
    for (const picker of [input,folder]) picker.onchange = () => { select([...picker.files]); picker.value = ''; };
    const actions = h('div','row-actions',input,folder,button('选择文件',()=>input.click()),button('导入目录',()=>folder.click()),send);
    const modules = moduleRows(current,draft);
    const enabled = modules.filter(m => m.enabled).length;
    const catalog = h('div','mod-catalog');
    const search = h('input',{type:'search',value:find,placeholder:'查找模块、文件或摘要','aria-label':'搜索模块和文件'});
    const view = h('select',{'aria-label':'筛选清单'},
      ...[['all','全部内容'],['modules','可选模块'],['off','已停用'],['changed','仅看变更']]
        .map(([value,text]) => h('option',{value},text)));
    view.value = filter;
    const entries = [];
    for (const m of modules) {
      const node = moduleCard(m);
      catalog.append(node);
      entries.push({node,file:m.file,addon:true,off:!m.enabled,changed:!!m.change});
    }
    if (!modules.length) catalog.append(h('p','muted-note','还没有可选模块。可直接选择 OfSdk_包名.dll 或导入发布目录。'));
    const rows = h('div','world-rows');
    const merged = [...draft, ...current.files.filter(f => changeset.get(f.path) === '移除')];
    for (const file of merged) {
      if (isAddon(file)) continue;
      const label = changeset.get(file.path);
      const removed = label === '移除';
      function remove() {
        const next = draft.filter(f => f.path !== file.path);
        const old = current.files.find(f => f.path === file.path);
        if (label && old) next.push(old);
        edit(next);
      }
      const node = h('div','world-row',h('div','world-row-main',
        h('div','world-row-title', h('span','tag',kinds[file.type]),
          h('strong',null,file.path),label && h('span','tag accent',label)),
        h('small',{class:'muted-note mono',title:file.sha256},
          [file.module_id, sizeText(file.size), 'SHA-256 ' + file.sha256.slice(0,12)].filter(Boolean).join(' · '))),
        (label || !isCore(file)) && button(removed ? '恢复' : label ? '撤销变更' : '移除',remove,'ghost-btn xs'));
      rows.append(node);
      entries.push({node,file,changed:!!label});
    }
    const group = h('div','mod-group',h('h3',null,'可选模块　' + enabled + ' / ' + modules.length + ' 启用'),catalog);
    const shared = h('div','mod-group',h('h3',null,'核心组件与共享资源'),rows);
    const empty = h('p','muted-note','没有符合条件的内容，请更换关键词或筛选条件。');
    function applyFilter() {
      find = search.value;
      filter = view.value;
      const needle = find.trim().toLowerCase();
      let found = 0, addons = 0;
      for (const {node,file,addon,off,changed} of entries) {
        const match = [file.path,file.module_id,file.sha256,kinds[file.type],addon && moduleTitle(file.module_id)]
          .join(' ').toLowerCase().includes(needle);
        node.hidden = !match || !(filter==='all' || (filter==='modules' && addon) ||
          (filter==='off' && off) || (filter==='changed' && changed));
        if (!node.hidden) { found++; if (addon) addons++; }
      }
      group.hidden = !addons && (modules.length > 0 || !!needle || filter !== 'all');
      shared.hidden = found === addons;
      empty.hidden = found > 0;
    }
    search.oninput = view.onchange = applyFilter;
    applyFilter();
    work.replaceChildren(h('div','panel-head mod-actions',
      h('div',null,h('strong',null,'待发布清单 · ' + draft.length + ' 个文件'),
        h('p','muted-note',changeset.size + ' 处变更 · ' + sizeText(draft.reduce((n,f)=>n+f.size,0)))),actions),
      h('p','mod-rollout',rollout),
      ...(current.inactive_truncated ? [h('p','muted-note','已显示最近停用的 256 个模块。更早的模块可重新导入。')] : []),
      h('div','toolbar mod-search',search,view),empty,group,shared,
      ...(current.publisher_sha256 ? [h('details','mod-signer',h('summary',null,'签名与版本'),
        h('p','muted-note mono','公钥 SHA-256　'+current.publisher_sha256),
        h('p','muted-note mono','清单 SHA-256　'+current.digest))] : []),
      h('p','muted-note','可批选 SDK 模块、同名 DLL 和 PNG、JPG、JPEG 表情。导入多个作者的发布目录时，每份 spec.json 都需配套 source 文件夹。导入停用模块会将其加入待启用清单。停用模块会保留共享资源。'));
  }
  summary.replaceChildren(h('h2',null,'受管 Mod'),button('重新读取',reload));
  history.hidden = true;
  await reload();
}
