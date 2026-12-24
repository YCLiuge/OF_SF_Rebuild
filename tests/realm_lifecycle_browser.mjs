// Called only by realm_lifecycle.py --browser. No external account or server.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
const { chromium } = createRequire(import.meta.url)('playwright');
const [port, password] = JSON.parse(readFileSync(0, 'utf8'));
assert(Number.isInteger(port) && port > 0 && port <= 65535);
const origin = 'http://127.0.0.1:' + port;
const browser = await chromium.launch({
  headless:true, executablePath:process.env.MANAGER_BROWSER,
  args:['--disable-background-networking', '--disable-component-update'],
});
try {
  const page = await browser.newPage({serviceWorkers:'block', viewport:{width:1320,height:850}});
  const writes = [], errors = [];
  page.setDefaultTimeout(45000);
  page.on('dialog', dialog => dialog.accept());
  page.on('pageerror', error => errors.push(error.name));
  await page.route('**/*', route => {
    const request = route.request(), url = new URL(request.url());
    if (url.origin !== origin || !url.pathname.startsWith('/admin/')) return route.abort();
    if (request.method() === 'POST' && url.pathname.includes('/operations/')) {
      writes.push([url.pathname.split('/').at(-1), request.postDataJSON()]);
    }
    return route.continue();
  });
  await page.goto(origin + '/admin/#settings');
  await page.locator('body[data-ready="1"]').waitFor();
  await page.locator('#admin-username').fill('root');
  await page.locator('#admin-password').fill(password);
  await page.locator('#login [type=submit]').click();
  const stop = page.locator('[data-standby]');
  await stop.click();
  await page.locator('#realm-control[data-phase="standby"]').waitFor();
  await page.reload();
  await page.locator('#realm-start').click();
  await stop.waitFor();
  assert.equal(new URL(page.url()).hash, '#settings');
  assert.deepEqual(writes, [['realm.standby', {}], ['realm.start', {}]]);
  assert.deepEqual(errors, []);
  console.log('PASS');
} finally {
  await browser.close();
}
