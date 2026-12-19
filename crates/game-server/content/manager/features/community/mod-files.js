// Prepare a complete manifest locally. Only changed object bytes cross the admin API.
export function sizeText(bytes) {
  if (bytes < 1024) return bytes + ' B';
  if (bytes < 1048576) return (bytes / 1024).toFixed(1) + ' KiB';
  return (bytes / 1048576).toFixed(2) + ' MiB';
}

export function changes(active, draft) {
  const previous = new Map(active.map(f => [f.path, f]));
  const diff = new Map();
  for (const item of draft) {
    const old = previous.get(item.path);
    if (!old) diff.set(item.path,'新增');
    else if (['type','sha256','module_id','priority'].some(key => item[key] !== old[key])) diff.set(item.path,'替换');
    previous.delete(item.path);
  }
  for (const path of previous.keys()) diff.set(path,'移除');
  return diff;
}

async function digest(bytes) {
  const buffer = await crypto.subtle.digest('SHA-256', bytes);
  return Array.from(new Uint8Array(buffer),x=>x.toString(16).padStart(2,'0')).join('');
}

const modulePath = /^ManagedModules\/([a-zA-Z0-9_.-]+\.dll)$/;
const packName = /^OfSdk_([a-z][a-z0-9_]{1,15})\.dll$/;
const key = s => s.toLowerCase();
const moduleKey = file => key(file.module_id);
export const isAddon = file => file.type === 'module' && moduleKey(file) !== 'logic_main';

// Keep the execution list in the signed v1 file table. History and UI flags
// are never sent as file metadata. An old server can omit inactive_modules.
export function moduleRows(current, draft) {
  const rows = new Map();
  for (const {file,sequence,version} of current.inactive_modules ?? []) {
    if (!isAddon(file)) continue;
    const id = moduleKey(file);
    if (!rows.has(id) || rows.get(id).sequence < sequence)
      rows.set(id,{file,sequence,version});
  }
  for (const file of current.files.filter(isAddon)) rows.set(moduleKey(file),{file,live:file});
  for (const file of draft.filter(isAddon)) {
    const id = moduleKey(file);
    rows.set(id,{...rows.get(id),file,enabled:true});
  }
  const edited = changes(current.files,draft);
  return [...rows.values()].map(row => {
    const {file,live,enabled,sequence} = row;
    const change = !enabled ? (live ? '待停用' : '') :
      !live ? (sequence ? '待启用' : '待新增') : edited.has(file.path) ? '待更新' : '';
    return {...row, change};
  // Sort on published state. Toggling a draft must not move the next row under the pointer.
  }).sort((a,b) => Number(!!a.sequence) - Number(!!b.sequence) ||
    a.file.module_id.localeCompare(b.file.module_id,'en'));
}

// A switch references only signed files. A rollback, new build or unrelated
// edit needs the full publish path, even when two DLLs share a module ID.
export function publication(current, draft) {
  const full = () => ({action:'publish', base_sequence:current.sequence,
    files:draft.map(({local,...meta})=>meta)});
  if (!current.set_modules) return full();
  const old = new Map(current.files.map(file=>[file.path,file]));
  const archived = new Map((current.inactive_modules ?? []).map(({file})=>[file.path,file]));
  const next = new Map(draft.map(file=>[file.path,file]));
  const modules = [];
  for (const path of changes(current.files,draft).keys()) {
    const enabled = next.has(path);
    const expected = enabled ? archived.get(path) : old.get(path);
    const file = enabled ? next.get(path) : expected;
    if (!expected || !isAddon(expected) || (enabled && old.has(path)) ||
        ['module_id','priority','sha256','size','type'].some(k=>file[k]!==expected[k])) return full();
    modules.push({module_id:file.module_id,sha256:file.sha256,enabled});
  }
  return modules.length ? {action:'set_modules',base_sequence:current.sequence,modules} : full();
}

function validLabel(name) {
  return typeof name === 'string' && /^[A-Za-z0-9_.-]{1,96}$/.test(name) &&
    !name.endsWith('.') && !/^(?:con|prn|aux|nul|com\d|lpt\d)(?:\.|$)/i.test(name);
}

function checkEntry(meta) {
  const {path,type,module_id:id,priority} = meta;
  if (typeof path !== 'string' || path.length > 250 || !path.split('/').every(validLabel))
    throw Error('安装路径无效，请检查 ' + path);
  if (type === 'module') {
    if (!modulePath.test(path) || !validLabel(id) ||
        (priority !== undefined && (!Number.isInteger(priority) || priority < -2147483648 || priority > 2147483647)))
      throw Error('模块编号、DLL 路径或加载顺序无效，请检查 ' + path);
    return;
  }
  if (id !== undefined || priority !== undefined) throw Error('只有模块能指定编号和加载顺序。');
  if ((type === 'host' && path === 'Mods/mod.dll') || (type === 'data' && path === 'UserLibs/Chat.Client.dll')) return;
  const leaf = path.split('/').at(-1);
  if (!['media','data'].includes(type) || !path.startsWith('Resources/') ||
      /^(?:config|manifest|appsettings)\.json$/i.test(leaf) || /\.(?:exe|dll|bat|cmd|ps1|com)\./i.test(leaf) ||
      !/\.(?:png|jpe?g|gif|webp|ogg|mp3|wav|json|txt|bundle|bytes|dat|bin)$/i.test(leaf))
    throw Error('不支持此文件类型或安装路径，请检查 ' + path);
}

export function validateDraft(files, limits) {
  if (files.length > limits.files || files.reduce((n,f)=>n+f.size,0)>limits.total_bytes)
    throw Error('发布清单超限，最多 ' + limits.files + ' 个文件，总计 ' + sizeText(limits.total_bytes) + '。');
  const paths = new Set(), modules = new Set();
  for (const file of files) {
    checkEntry(file);
    const name = key(file.path);
    if (paths.has(name)) throw Error('安装路径冲突，请检查 ' + file.path);
    paths.add(name);
    if (file.type === 'module') {
      if (modules.has(moduleKey(file))) throw Error('模块编号重复，请检查 ' + file.module_id);
      modules.add(moduleKey(file));
    }
  }
  for (const path of paths) {
    for (let i=path.indexOf('/'); i>=0; i=path.indexOf('/', i+1))
      if (paths.has(path.slice(0,i))) throw Error('文件与目录同名，请检查 ' + path);
  }
  if (!files.some(f=>f.type==='host') || !files.some(f=>f.module_id==='logic_main') ||
      !files.some(f=>f.path==='UserLibs/Chat.Client.dll')) throw Error('发布清单必须保留宿主、主逻辑和聊天组件。');
  return files;
}

async function classify(name, existing) {
  if (existing) return existing;
  const pack = packName.exec(name);
  if (pack || name === 'OfSdkPack.dll') {
    return {path:'ManagedModules/'+name,type:'module',
      module_id:pack ? 'ofsdk_'+pack[1] : 'ofsf_sdk_pack', priority:210};
  }
  if (name === 'mod.dll') return {path:'Mods/mod.dll',type:'host'};
  if (name === 'Chat.Client.dll') return {path:'UserLibs/Chat.Client.dll',type:'data'};
  const image = /^(.+)\.(png|jpe?g)$/i.exec(name);
  if (image) {
    // The signed PC/Android path must be ASCII. Re-selecting a localized
    // filename replaces that same entry, even after its image has changed.
    const stem = /^[a-zA-Z0-9_][a-zA-Z0-9_.-]{0,63}$/.test(image[1]) ? image[1] :
      'img-' + (await digest(new TextEncoder().encode(image[1].normalize('NFC')))).slice(0,24);
    return {path:'Resources/emoji/'+stem+'.'+image[2].toLowerCase(),type:'media'};
  }
  throw Error('无法识别 ' + name + '。请选择 OfSdk_包名.dll，或导入含 spec.json 的发布目录。');
}

function inputs(selected, draft) {
  if (selected[0].webkitRelativePath) return fromFolder(selected,draft);
  return looseFiles(selected,draft);
}

function looseFiles(selected, draft) {
  return Promise.all(selected.map(async file => {
    const matches = draft.filter(f => f.path.split('/').at(-1) === file.name);
    if (matches.length > 1) throw Error('存在同名文件，请导入发布目录。');
    return [await classify(file.name, matches[0]), file];
  }));
}

async function fromFolder(selected, draft) {
  const names = new Map(selected.map(file => [file.webkitRelativePath, file]));
  const specs = selected.filter(file => file.name === 'spec.json');
  if (!specs.length) {
    const packs = selected.filter(f => packName.test(f.name) || f.name === 'OfSdkPack.dll');
    if (!packs.length) throw Error('请选择含 spec.json 和 source 的发布目录，或包含 SDK 模块的目录。');
    return looseFiles(packs,draft);
  }
  const entries = [];
  for (const spec of specs) {
    const root = spec.webkitRelativePath.slice(0,-spec.name.length);
    if (spec.size > 262144) throw Error('清单超过 256 KiB，请检查 ' + root);
    let parsed;
    try { parsed = JSON.parse(await spec.text()); }
    catch { throw Error('无法读取清单，请检查 ' + root + 'spec.json'); }
    if (parsed?.schema !== 1 || !Array.isArray(parsed.files) || !parsed.files.length)
      throw Error('请检查发布目录的文件表 ' + root);
    for (const row of parsed.files) {
      const {source,path,type,module_id,priority,sha256,size} = row ?? {};
      const file = names.get(root + 'source/' + source);
      if (!file || typeof source !== 'string' || typeof path !== 'string' ||
          typeof sha256 !== 'string' || !/^[a-f0-9]{64}$/.test(sha256) ||
          (size !== undefined && size !== file.size))
        throw Error('清单的源文件、长度或摘要有误，请检查 ' + root + String(source));
      entries.push([{path,type,module_id,priority},file,sha256]);
    }
  }
  return entries;
}

export async function collectFiles(draft, selected, limits, signal, known = draft) {
  if (!globalThis.crypto?.subtle) throw Error('请用 HTTPS 或本机地址打开管理台，以校验文件摘要。');
  const merged = new Map(draft.map(f => [f.path.toLowerCase(), f]));
  const seen = new Set();
  const entries = await inputs(selected, known);
  const ids = new Set();
  if (entries.length > limits.files) throw Error('一次最多导入 ' + limits.files + ' 个文件。');
  for (const [meta, local, expected] of entries) {
    signal.throwIfAborted();
    checkEntry(meta);
    const key = meta.path.toLowerCase();
    if (seen.has(key)) throw Error('选择的文件路径重复，请每个模块只选择一个版本 ' + meta.path);
    seen.add(key);
    if (meta.type === 'module') {
      const id = moduleKey(meta);
      if (ids.has(id)) throw Error('模块编号重复，请检查 ' + meta.module_id);
      ids.add(id);
      const prior = known.find(f => f.type === 'module' && moduleKey(f) === id);
      const taken = merged.get(key);
      if ((prior && (prior.path !== meta.path || prior.module_id !== meta.module_id)) ||
          (taken && taken.module_id !== meta.module_id))
        throw Error('模块编号与已有路径冲突，请检查 ' + meta.module_id + ' 和 ' + meta.path);
      const leaf = meta.path.split('/').at(-1);
      const sdk = packName.exec(leaf);
      if ((sdk && meta.module_id !== 'ofsdk_' + sdk[1]) ||
          ((/^ofsdk_/i.test(meta.module_id) || /^ofsdk_/i.test(leaf)) && !sdk) ||
          ((/^ofsf_sdk_pack$/i.test(meta.module_id) || /^ofsdkpack\.dll$/i.test(leaf)) &&
           (leaf !== 'OfSdkPack.dll' || meta.module_id !== 'ofsf_sdk_pack')))
        throw Error('SDK 模块编号与 DLL 文件名不匹配，请检查 ' + meta.path);
    }
    if (!local.size || local.size > limits.file_bytes) throw Error(local.name + ' 为空或超过单文件限制。');
    const sha256 = await digest(await local.arrayBuffer());
    if (!expected && !merged.has(key) && meta.type === 'media' &&
        [...merged.values()].some(f => f.sha256 === sha256 && f.path.startsWith('Resources/emoji/'))) continue;
    if (expected && sha256 !== expected) throw Error('文件与清单的摘要不符，请检查 ' + meta.path);
    merged.set(key,{...meta,sha256,size:local.size,local});
  }
  return validateDraft([...merged.values()], limits);
}

export async function sendObjects(request, current, draft, signal, progress) {
  const known = new Set(current.files.map(f=>f.sha256));
  const objects = new Map(draft.filter(f => f.local && !known.has(f.sha256)).map(f => [f.sha256, f.local]));
  const total = [...objects.values()].reduce((n,f)=>n+f.size,0);
  let sent = 0;
  for (const [sha256,file] of objects) {
    const size = file.size;
    let offset = 0;
    while (offset < size) {
      signal.throwIfAborted();
      const bytes = new Uint8Array(await file.slice(offset, offset + current.limits.chunk_bytes).arrayBuffer());
      const data = btoa(String.fromCharCode(...bytes));
      signal.throwIfAborted();
      const ack = await request({action:'chunk',sha256,size,offset,data});
      if (ack.sha256 !== sha256 || !Number.isSafeInteger(ack.offset) || ack.offset <= offset || ack.offset > size)
        throw Error('上传进度未确认，请重试。');
      sent += ack.offset - offset;
      offset = ack.offset;
      progress(sent,total);
    }
  }
}
