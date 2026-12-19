// Run with node --test tests/manager_mod_files.mjs. Only synthetic, inert files are used.
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { test } from 'node:test';
import {
  changes, collectFiles, moduleRows, sendObjects, validateDraft, publication,
} from '../crates/game-server/content/manager/features/community/mod-files.js';

const hash = data => createHash('sha256').update(data).digest('hex');
const limits = {files:256, file_bytes:64*1024*1024, total_bytes:256*1024*1024, chunk_bytes:32768};
const core = [
  {path:'Mods/mod.dll', type:'host'},
  {path:'ManagedModules/Logic.dll', type:'module', module_id:'logic_main', priority:10},
  {path:'UserLibs/Chat.Client.dll', type:'data'},
].map(file => ({...file,size:1,sha256:hash(file.path)}));
const signal = new AbortController().signal;
const importFiles = (files, draft=core) => collectFiles(draft, files, limits, signal);

function local(path, data) {
  const file = new File([data],path.split('/').at(-1));
  Object.defineProperty(file,'webkitRelativePath',{value:path.includes('/') ? path : ''});
  return file;
}

function pack(author, options={}) {
  const path = 'ManagedModules/OfSdk_' + author + '.dll';
  const file = {source:path, path, type:'module', priority:210, module_id:'ofsdk_'+author,
    size:author.length, sha256:hash(author), ...options};
  const root = 'bundle/' + author + '/';
  return [local(root+'spec.json', JSON.stringify({schema:1,files:[file]})),local(root+'source/'+path,author)];
}

test('multiple author directories, a single SDK update and signed metadata', async () => {
  const both = await importFiles([...pack('ivy'),...pack('ray',{priority:205})]);
  assert.equal(both.length,5);
  assert.equal(both[3].module_id,'ofsdk_ivy');
  assert.equal(both[4].priority,205);
  const updated = await importFiles([local('OfSdk_ray.dll','revision 2')],both);
  assert.equal(updated[4].priority,205);
  assert.equal(updated[4].sha256,hash('revision 2'));
  assert.deepEqual([...changes(both,updated)], [['ManagedModules/OfSdk_ray.dll','替换']]);
  assert.deepEqual(updated.slice(0,4),both.slice(0,4));
  const loose = await importFiles([local('mods/OfSdk_ivy.dll','ivy'),local('mods/readme.md','skip')]);
  assert.equal(loose[3].module_id,'ofsdk_ivy');
  const legacy = await importFiles([local('OfSdkPack.dll','mono')]);
  assert.equal(legacy[3].module_id,'ofsf_sdk_pack');
});

test('conflicting paths, mismatched IDs and damaged files fail the entire selection', async () => {
  await assert.rejects(importFiles([...pack('ivy'),...pack('ray',{module_id:'OFSDK_IVY'})]),/编号重复/);
  await assert.rejects(importFiles([...pack('ivy'),...pack('ray',{sha256:hash('wrong')})]),/摘要/);
  await assert.rejects(importFiles(pack('ivy',{module_id:'ofsdk_other'})),/不匹配/);
  await assert.rejects(importFiles(pack('ivy',{path:'ManagedModules/Logic.dll'})),/冲突/);
  await assert.rejects(importFiles(pack('ivy',{path:'ManagedModules/../unsafe.dll'})),/路径/);
  await assert.rejects(importFiles([local('OfSdk_Ivy.dll','bad')]),/无法识别/);
  assert.throws(()=>validateDraft(core.slice(1),limits),/保留/);
  assert.equal(core.length,3);
});

test('restoring one disabled author keeps live files and reuses signed objects', async () => {
  const files = (await importFiles([...pack('ivy'),...pack('ray')])).map(({local,...file})=>file);
  const live = {limits, files:[...core,files[4]], inactive_modules:[
    {sequence:8, version:'managed-8', file:files[3]},
    {sequence:7, version:'managed-7', file:{...files[3],sha256:hash('older')}},
  ]};
  const rows = moduleRows(live,live.files);
  assert.equal(rows.length,2);
  const off = rows.find(row=>!row.enabled);
  assert.equal(off.sequence,8);
  const next = validateDraft([...live.files,off.file],limits);
  const ids = rows => rows.map(row=>row.file.module_id);
  assert.deepEqual(ids(moduleRows(live,next)),ids(rows));
  assert.deepEqual(ids(moduleRows({files:next},live.files)),ids(moduleRows({files:next},next)));
  assert.equal(moduleRows(live,next).find(row=>row.change).change,'待启用');
  assert.equal(moduleRows({files:next},live.files).find(row=>row.change).change,'待停用');
  assert.deepEqual(next.slice(0,4),live.files);
  await sendObjects(()=>assert.fail('unexpected upload'),live,next,signal,()=>{});
});

test('a pure switch transmits only signed identities, mixed edits use full publish', async () => {
  const table = (await importFiles([...pack('one'),...pack('two')])).map(({local,...meta})=>meta);
  const [, , , one, two] = table;
  const current = {sequence:12, files:[...core,one], set_modules:true, inactive_modules:[{file:two,sequence:8}]};
  assert.deepEqual(publication(current, [...core,two]), {action:'set_modules',base_sequence:12,
    modules:[{module_id:'ofsdk_two',sha256:two.sha256,enabled:true},{module_id:'ofsdk_one',sha256:one.sha256,enabled:false}]});
  assert.equal(publication(current,[...core,{...two,priority:201}]).action,'publish');
  assert.equal(publication(current,[...core,{...two,sha256:hash('older')}]).action,'publish');
  assert.equal(publication({...current,set_modules:false},table).action,'publish');
  assert.equal(publication(current,[...core,{...one,sha256:hash('newer')}]).action,'publish');
  await assert.rejects(importFiles(pack('one',{path:'ManagedModules/OfSdkPack.dll'})),/不匹配/);
});
