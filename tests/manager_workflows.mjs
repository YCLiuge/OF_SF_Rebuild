// Run with node --test tests/manager_workflows.mjs. No server or browser required.
import { readFile } from 'node:fs/promises';
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { canOpenTab } from '../crates/game-server/content/manager/app/routes.js';
import { operationTitles } from '../crates/game-server/content/manager/operation-labels.js';

globalThis.document = new EventTarget();
const { api, bindView, readScope, state } = await import('../crates/game-server/content/manager/api.js');
const { fieldLabel, fieldWire } = await import('../crates/game-server/content/manager/operation-fields.js');
const { confirmInventoryGrant } = await import('../crates/game-server/content/manager/features/players/inventory-grant.js');
const registry = JSON.parse(await readFile(new URL('../crates/game-server/content/manager-schemas.json', import.meta.url)));
state.operations = Object.fromEntries(Object.entries(registry).map(([name, entry]) =>
  [name, { ...entry, readOnly: 'read' in entry.handler }]));
const success = result => Response.json({ ok:true, result }, { headers:{ ETag:'"sample"' } });

test('every online operation and field in the native registry has an operator label', () => {
  for (const [name, spec] of Object.entries(registry)) {
    if (spec.availability === 'stopped') continue;
    assert.match(operationTitles[name], /\p{Script=Han}/u, name);
    for (const key of Object.keys(spec.inputSchema.properties)) {
      assert.notEqual(fieldLabel(name, key), key, name + '.' + key);
    }
  }
});

test('minimal delegated grants only open their own subpages', () => {
  for (const [route, tabs] of Object.entries({
    rewards: {mail:['mail.send'], history:['mail.list'], codes:['codes.list','codes.issue'], catalog:['rewards.catalog']},
    moderation: {photos:['photos.list'], reports:['reports.list']},
    players: {directory:['accounts.list','accounts.find'], gm:['gm.list']},
  })) {
    for (const name of Object.keys(registry)) {
      for (const [tab, grants] of Object.entries(tabs)) {
        assert.equal(canOpenTab({[name]:registry[name]}, route, tab), grants.includes(name), name + ' → ' + tab);
      }
    }
  }
});

test('the operation directory validates types while preserving exact integer text and Beijing time', () => {
  const integer = { type:'integer', minimum:1 };
  const input = value => ({ value, dataset:{} });
  const id = '9223372036854775807';
  assert.deepEqual(fieldWire(input(id), integer), { wire:id, query:id });
  for (const invalid of ['1.2','1e3','0','-1','{}','null']) assert.throws(() => fieldWire(input(invalid), integer));
  assert.throws(() => fieldWire(input('{}'), { type:'array' }));
  const date = { value:'2031-01-01T08:15', dataset:{clock:'epoch'} };
  assert.equal(fieldWire(date, integer).wire, String(Date.UTC(2031, 0, 1, 0, 15) / 1000));
});

test('inventory grant confirms the player and exact quantities before writing', async t => {
  const original = globalThis.window;
  t.after(() => {
    if (original === undefined) delete globalThis.window;
    else globalThis.window = original;
  });
  const account = { username:'test-account', nickname:'测试角色', uid:123, account_ref:'test-ref' };
  const items = [{item:101, quantity:7}, {item:102, quantity:11}];
  let approve = false;
  globalThis.window = { confirm(message) {
    for (const text of ['test-account', '测试角色', 'UID 123', '#101 × 7', '#102 × 11']) assert.ok(message.includes(text));
    return approve;
  } };
  const fetch = t.mock.method(globalThis, 'fetch', async (path, options) => {
    assert.equal(path, '/admin/v1/operations/accounts.items.mutate');
    assert.equal(options.method, 'POST');
    assert.deepEqual(JSON.parse(options.body), { account_ref:account.account_ref, action:'grant', items });
    return success({delivered_live:true});
  });
  assert.equal(await confirmInventoryGrant(account, items), null);
  assert.equal(fetch.mock.callCount(), 0);
  approve = true;
  assert.deepEqual(await confirmInventoryGrant(account, items), {delivered_live:true});
  assert.equal(fetch.mock.callCount(), 1);
});

test('concurrent reads share one transfer but editors cannot mutate another snapshot', async t => {
  bindView(new AbortController().signal);
  const fetch = t.mock.method(globalThis, 'fetch', async () => success({nested:[1]}));
  const read = () => api('gacha.get', undefined, {snapshot:true});
  const [left, right] = await Promise.all([read(), read()]);
  assert.equal(fetch.mock.callCount(), 1);
  assert.equal(left.tag, '"sample"');
  left.data.nested.push(2);
  assert.deepEqual(right.data.nested, [1]);
  await read();
  assert.equal(fetch.mock.callCount(), 2);
});

test('a write separates old and new reads, even while the old one is in flight', async t => {
  bindView(new AbortController().signal);
  let release;
  const fetch = t.mock.method(globalThis, 'fetch', async (_path, options) => {
    if (options.method === 'POST') return success('written');
    if (!release) return new Promise(resolve => { release = () => resolve(success('old')); });
    return success('new');
  });
  const first = api('capacity.get');
  await api('capacity.set', {limit:1234});
  assert.equal(await api('capacity.get'), 'new');
  release();
  assert.equal(await first, 'old');
  assert.equal(fetch.mock.callCount(), 3);
});

test('superseded and disposed reads cancel, submitted writes complete, old sessions cannot publish', async t => {
  const owner = new AbortController();
  bindView(owner.signal);
  const requests = [];
  t.mock.method(globalThis, 'fetch', async (path, options) => new Promise(resolve =>
    requests.push({ path, options, finish:() => resolve(success(42)) })));
  const reads = readScope();
  const first = api('accounts.list', {query:'陈 & 吕'}, {signal:reads.next()});
  const second = api('accounts.list', {query:'蓝'}, {signal:reads.next()});
  assert.equal(new URL(requests[0].path,'https://example.invalid').searchParams.get('query'), '陈 & 吕');
  assert.equal(requests[0].options.signal.aborted, true);
  assert.equal(requests[1].options.signal.aborted, false);
  const write = api('capacity.set', {limit:42});
  owner.abort();
  assert.equal(requests[1].options.signal.aborted, true);
  assert.equal(requests[2].options.signal, undefined);
  for (const item of requests) item.finish();
  await Promise.all([assert.rejects(first), assert.rejects(second)]);
  assert.equal(await write, 42);
  bindView(new AbortController().signal);
  const old = api('realm.status');
  state.session++;
  requests.at(-1).finish();
  await assert.rejects(old, /会话已结束/);
});

test('unavailable writes and wrong methods never reach transport, server errors are localized', async t => {
  const fetch = t.mock.method(globalThis, 'fetch', async () =>
    Response.json({ok:false,error:{code:'invalid_credentials',message:'invalid_credentials'}}, {status:401}));
  await assert.rejects(api('state.restore', {}), /权限/);
  await assert.rejects(api('realm.stop', {}), /权限/);
  await assert.rejects(api('/admin/v1/operations/realm.stop', {}), /权限/);
  await assert.rejects(api('missing.operation', {}), /权限/);
  await assert.rejects(api('/admin/v1/operations/missing.operation?q=1'), /权限/);
  await assert.rejects(api('mail.send', {}, {method:'GET'}), /操作方式/);
  assert.equal(fetch.mock.callCount(), 0);
  await assert.rejects(api('/admin/v1/auth/login', {}), /管理员账号或密码不正确/);
});
