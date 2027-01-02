import {test, expect, type Page} from '@playwright/test';
type Json = Record<string, unknown>;
import {spawn, spawnSync, type ChildProcess} from 'node:child_process';
import {mkdtemp, writeFile, rm, readFile, mkdir} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {randomBytes, createHash} from 'node:crypto';
import {stopChildren} from './processes';

const children: ChildProcess[] = [], token = randomBytes(32).toString('hex'), url = 'http://127.0.0.1:18810';
let dir = '', original = '';
test.beforeAll(async () => {
  dir = await mkdtemp(join(tmpdir(), 'zeesm-configuration-ui-'));
  await writeFile(join(dir, 'token'), token, {mode: 0o600});
  original = `schema_version=1\ndata_dir=${JSON.stringify(join(dir, 'data'))}\n[api]\nunix_socket=""\nlisten="127.0.0.1:18810"\ntoken_file=${JSON.stringify(join(dir, 'token'))}\n[ui]\nenabled=true\nassets_dir=${JSON.stringify(resolve('dist'))}\n[[networks]]\nid="fdc49662-98a4-47ed-a3ed-8dbd045c3e2d"\nname="Configuration test network"\nbackend="emulator"\ntransport="tcp:127.0.0.1:19100"\nmode="attach"\n`;
  await writeFile(join(dir, 'config.toml'), original);
  children.push(spawn('../target/debug/zeesm-emulator', ['--listen', '127.0.0.1:19100'], {stdio: 'inherit'}));
  children.push(spawn('../target/debug/zeesm', ['serve', '--config', join(dir, 'config.toml')], {stdio: 'inherit'}));
  for (let i = 0; i < 100; i++) {
    try {const response = await fetch(`${url}/api/v1/resources`, {headers: {Authorization: `Bearer ${token}`}}); if ((await response.json()).items?.length === 2) return;} catch {}
    await new Promise(r => setTimeout(r, 50));
  }
  throw Error('Configuration UI fixture did not become ready');
});
async function openToml(page: Page) {
  await page.getByRole('button', {name: 'Configuration', exact: true}).click();
  await page.getByRole('button', {name: 'Advanced (TOML)', exact: true}).click();
}
test.afterAll(async () => {await stopChildren(children); if (dir) await rm(dir, {recursive: true, force: true});});

test('configuration validation is lazy, private, mobile friendly and leaves effective settings unchanged', async ({page}) => {
  const paths: string[] = []; page.on('request', request => paths.push(new URL(request.url()).pathname));
  await page.goto(url); await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential', {exact: true}).fill(token);
  await page.getByRole('button', {name: 'Connect', exact: true}).click();
  await expect(page.getByRole('heading', {name: 'Devices', exact: true})).toBeVisible();
  expect(paths.filter(path => path.includes('/configuration'))).toEqual([]);
  await openToml(page);
  const editor = page.getByLabel('Configuration draft (TOML)'); await expect(editor).toHaveValue(/schema_version/);
  const source = await editor.inputValue(); expect(source).not.toContain(token);
  await page.getByRole('button', {name: 'Check changes', exact: true}).click();
  await expect(page.getByText('No effective settings changed.', {exact: true})).toBeVisible();
  await editor.fill(source.replace('Configuration test network', 'Browser draft'));
  await page.getByRole('button', {name: 'Check changes', exact: true}).click();
  await expect(page.getByRole('heading', {name: 'Draft passes preflight', exact: true})).toBeVisible();
  await expect(page.getByText('Live setting', {exact: false})).toBeVisible();
  await editor.fill(source.replace('administrator_uid = 0', 'administrator_uid = 1000'));
  await page.getByRole('button', {name: 'Check changes', exact: true}).click();
  await expect(page.getByText('These changes require a controlled restart.', {exact: true})).toBeVisible();
  await editor.fill(`unexpected_secret="USER_PASTED_MARKER"\n${source}`);
  await page.getByRole('button', {name: 'Check changes', exact: true}).click();
  await expect(page.getByRole('heading', {name: 'Draft needs changes', exact: true})).toBeVisible();
  await expect(page.getByRole('region', {name: 'Configuration validation result'})).not.toContainText('USER_PASTED_MARKER');
  await expect(page.getByRole('button', {name: /^Apply/})).toHaveCount(0);
  expect(await readFile(join(dir, 'config.toml'), 'utf8')).toBe(original);
  expect(await page.evaluate(() => JSON.stringify([localStorage, sessionStorage]))).not.toContain('USER_PASTED_MARKER');
  await page.setViewportSize({width: 390, height: 844});
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);
  await page.getByRole('button', {name: 'Devices', exact: true}).click();
  await openToml(page);
  await expect(editor).toHaveValue(source);
});

test('read-only browser cannot open global configuration', async ({page, request}) => {
  const issued = await (await request.post(`${url}/api/v1/credentials`, {headers: {Authorization: `Bearer ${token}`}, data: {request_id: crypto.randomUUID(), admit_before: new Date(Date.now() + 30000).toISOString(), principal: 'configuration-reader', scopes: ['read']}})).json();
  await page.goto(url); await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential', {exact: true}).fill(issued.token);
  await page.getByRole('button', {name: 'Connect', exact: true}).click();
  await expect(page.getByRole('heading', {name: 'Devices', exact: true})).toBeVisible();
  await expect(page.getByRole('button', {name: 'Configuration', exact: true})).toHaveCount(0);
  expect((await request.get(`${url}/api/v1/configuration`, {headers: {Authorization: `Bearer ${issued.token}`}})).status()).toBe(403);
  expect((await request.get(`${url}/api/v1/configuration/previous`, {headers: {Authorization: `Bearer ${issued.token}`}})).status()).toBe(403);
});

test('durable history survives restart and previous settings load as a private draft after reauthentication', async ({page}) => {
  await page.goto(url); await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential', {exact: true}).fill(token);
  await page.getByRole('button', {name: 'Connect', exact: true}).click();
  await openToml(page);
  const editor = page.getByLabel('Configuration draft (TOML)');
  await expect(page.getByText('Configuration revision 1', {exact: true})).toBeVisible();
  await expect(page.getByRole('button', {name: 'Load previous settings'})).toHaveCount(0);
  const source = await editor.inputValue();
  const daemon = children.pop()!; await stopChildren([daemon]);
  const changed = original.replace('Configuration test network', 'Persisted second configuration');
  await writeFile(join(dir, 'config.toml'), changed);
  children.push(spawn('../target/debug/zeesm', ['serve', '--config', join(dir, 'config.toml')], {stdio: 'inherit'}));
  await expect.poll(async () => {
    try {return (await (await fetch(`${url}/api/v1/configuration`, {headers: {Authorization: `Bearer ${token}`}})).json()).revision;} catch {return '';}
  }).toBe('2');
  await expect(page.getByRole('heading', {name: 'Set up your gateway', exact: true})).toBeVisible();
  await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential', {exact: true}).fill(token);
  await page.getByRole('button', {name: 'Connect', exact: true}).click();
  await openToml(page);
  await expect(page.getByText('Configuration revision 2', {exact: true})).toBeVisible();
  await expect(editor).toHaveValue(/Persisted second configuration/);
  await page.getByRole('button', {name: 'Load previous settings', exact: true}).click();
  await expect(editor).toHaveValue(source);
  const sent = page.waitForRequest(request => request.url().endsWith('/configuration/validate'));
  await page.getByRole('button', {name: 'Check changes', exact: true}).click();
  expect((await sent).postDataJSON().base_revision).toBe('2');
  await expect(page.getByRole('heading', {name: 'Draft passes preflight', exact: true})).toBeVisible();
  expect(await readFile(join(dir, 'config.toml'), 'utf8')).toBe(changed);
  await page.getByRole('button', {name: 'Discard changes', exact: true}).click();
  await expect(editor).toHaveValue(/Persisted second configuration/);
  await page.setViewportSize({width: 390, height: 844});
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);
});

test('reviewed configuration applies live and failed referenced inputs leave settings usable', async ({page}) => {
  await page.goto(url); await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential', {exact: true}).fill(token);
  await page.getByRole('button', {name: 'Connect', exact: true}).click();
  await openToml(page);
  const editor = page.getByLabel('Configuration draft (TOML)');
  await expect(editor).toHaveValue(/Persisted second configuration/);
  const source = await editor.inputValue();
  await editor.fill(source.replace('Persisted second configuration', 'Applied from browser'));
  await page.getByRole('button', {name: 'Check changes', exact: true}).click();
  await page.getByRole('button', {name: 'Apply configuration', exact: true}).click();
  await expect(page.getByRole('main').getByRole('status')).toContainText('succeeded');
  await expect(page.getByText('Configuration revision 3', {exact: true})).toBeVisible();
  await expect(editor).toHaveValue(/Applied from browser/);
  expect(await readFile(join(dir, 'config.toml'), 'utf8')).toContain('Applied from browser');
  const applied = await editor.inputValue();
  await editor.fill(applied.replace(join(dir, 'token'), join(dir, 'missing-token')));
  await page.getByRole('button', {name: 'Check changes', exact: true}).click();
  await page.getByRole('button', {name: 'Apply configuration', exact: true}).click();
  await expect(page.getByRole('main').getByRole('status')).toContainText('failed');
  expect(await readFile(join(dir, 'config.toml'), 'utf8')).not.toContain('missing-token');
  await page.getByRole('button', {name: 'Discard changes', exact: true}).click();
  await expect(editor).toHaveValue(applied);
  await page.getByRole('button', {name: 'Devices', exact: true}).click();
  await expect(page.getByRole('heading', {name: 'Devices', exact: true})).toBeVisible();
});

test('lost configuration receipt retries the same operation and refreshes its completed revision', async ({page}) => {
  await page.goto(url); await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential', {exact: true}).fill(token);
  await page.getByRole('button', {name: 'Connect', exact: true}).click();
  await openToml(page);
  const editor = page.getByLabel('Configuration draft (TOML)');
  await expect(editor).toHaveValue(/Applied from browser/);
  await editor.fill((await editor.inputValue()).replace('Applied from browser', 'Recovered browser receipt'));
  await page.getByRole('button', {name: 'Check changes', exact: true}).click();
  const envelopes: string[] = [];
  await page.route('**/api/v1/operations', async route => {
    if (route.request().method() !== 'POST') {await route.continue(); return;}
    envelopes.push(route.request().postData()!);
    const response = await route.fetch(); expect(response.status()).toBe(202);
    if (envelopes.length === 1) await route.abort('failed'); else await route.fulfill({response});
  });
  await page.getByRole('button', {name: 'Apply configuration', exact: true}).click();
  await expect(page.getByRole('alert')).toContainText('did not confirm receipt');
  await page.getByRole('button', {name: 'Apply configuration', exact: true}).click();
  await expect(page.getByRole('main').getByRole('status')).toContainText('succeeded');
  await expect(page.getByText('Configuration revision 4', {exact: true})).toBeVisible();
  expect(envelopes).toHaveLength(2); expect(envelopes[0]).toBe(envelopes[1]);
  expect(await readFile(join(dir, 'config.toml'), 'utf8')).toContain('Recovered browser receipt');
});

test('catalog preparation failure preserves active device support and the editable draft', async ({page}) => {
  const sources = join(dir, 'incomplete-catalog-source'), catalog = join(dir, 'incomplete.cbor');
  await mkdir(sources);
  await writeFile(join(sources, 'temperature.toml'), await readFile('../profiles/standard-temperature.toml'));
  const compiled = spawnSync('../target/debug/zeesm', ['catalog-compile', '--source', sources, '--output', catalog], {encoding: 'utf8'});
  expect(compiled.status, compiled.stderr).toBe(0);
  const before = await readFile(join(dir, 'config.toml'), 'utf8');
  const headers = {Authorization: `Bearer ${token}`};
  const epoch = (await (await fetch(`${url}/api/v1/info`, {headers})).json()).epoch;
  await page.goto(url); await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential', {exact: true}).fill(token);
  await page.getByRole('button', {name: 'Connect', exact: true}).click();
  await openToml(page);
  const editor = page.getByLabel('Configuration draft (TOML)');
  await expect(editor).toHaveValue(/schema_version/);
  const draft = `development_catalog=${JSON.stringify(catalog)}\n${await editor.inputValue()}`;
  await editor.fill(draft); await page.getByRole('button', {name: 'Check changes', exact: true}).click();
  await expect(page.getByRole('heading', {name: 'Draft passes preflight', exact: true})).toBeVisible();
  await page.getByRole('button', {name: 'Apply and restart gateway', exact: true}).click();
  await expect(page.getByRole('main').getByRole('status')).toContainText('failed');
  await expect(editor).toBeEnabled(); await expect(editor).toHaveValue(draft);
  expect(await readFile(join(dir, 'config.toml'), 'utf8')).toBe(before);
  expect((await (await fetch(`${url}/api/v1/info`, {headers})).json()).epoch).toBe(epoch);
  // Generic standard-cluster plans keep every interviewed device supported, so the refusal comes from
  // the automatic coordinator binding that uses a component the candidate catalog changes.
  await expect(page.getByRole('main').getByRole('status')).toContainText('Reconcile those records');
  await page.getByRole('button', {name: 'Devices', exact: true}).click();
  await expect(page.getByRole('heading', {name: 'Devices', exact: true})).toBeVisible();
  const resources = await (await fetch(`${url}/api/v1/resources`, {headers})).json();
  expect(resources.items.some((r: {profile_id: string}) => r.profile_id === 'standard.on_off')).toBe(true);
});

test('settings form edits the same draft as TOML, checks limits inline and applies through the shared review', async ({page}) => {
  const validations: Json[] = [];
  page.on('request', request => {if (request.url().endsWith('/configuration/validate')) validations.push(request.postDataJSON());});
  await page.goto(url); await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential', {exact: true}).fill(token);
  await page.getByRole('button', {name: 'Connect', exact: true}).click();
  await page.getByRole('button', {name: 'Configuration', exact: true}).click();
  await expect(page.getByRole('button', {name: 'Settings form', exact: true})).toHaveAttribute('aria-pressed', 'true');
  await expect(page.getByLabel('Configuration draft (TOML)')).toHaveCount(0);
  for (const section of ['General', 'Devices', 'Backups', 'Device support updates']) await expect(page.getByRole('group', {name: section, exact: true})).toBeVisible();
  await expect(page.getByLabel(/^Data folder/)).toBeVisible();
  await expect(page.getByLabel(/^Gateway size/)).toHaveCount(0);
  await expect(page.getByText('Restart needed').first()).toBeVisible();
  await page.screenshot({path: 'test-results/configuration-form-ready.png', fullPage: true});
  // The form never shows or asks for a secret value: only file locations.
  expect(await page.locator('.settings-form').innerText()).not.toContain(token);
  const mains = page.getByLabel('Offline after (mains-powered)', {exact: true});
  await expect(mains).toHaveValue('600'); await expect(page.getByText('· 10 minutes')).toBeVisible();
  await mains.fill('30');
  await expect(page.getByText('Choose from 1 minute to 1 day.', {exact: true})).toBeVisible();
  await expect(mains).toHaveAttribute('aria-invalid', 'true');
  await page.getByRole('button', {name: 'Check changes', exact: true}).click();
  await expect(page.getByRole('alert')).toHaveText('Fix the highlighted settings first.');
  expect(validations).toHaveLength(0);
  await page.getByRole('button', {name: 'Advanced (TOML)', exact: true}).click();
  await expect(page.getByLabel('Configuration draft (TOML)')).toHaveCount(0);
  const restore = page.getByLabel('Restore key file', {exact: true});
  await restore.fill('keys/restore.txt');
  await expect(page.getByText('Enter the full location, starting from the top folder.', {exact: true})).toBeVisible();
  await page.screenshot({path: 'test-results/configuration-form-invalid.png', fullPage: true});
  await restore.fill('');
  await mains.fill('1200'); await expect(page.getByText('· 20 minutes')).toBeVisible();
  await page.getByRole('switch', {name: 'Check on mains-powered devices'}).uncheck();
  await page.getByRole('switch', {name: 'Receive device support updates'}).check();
  await expect(page.getByLabel('Update address', {exact: true})).toBeVisible();
  await expect(page.getByText('This setting is required.').first()).toBeVisible();
  await page.getByRole('switch', {name: 'Receive device support updates'}).uncheck();
  await expect(page.getByLabel('Update address', {exact: true})).toHaveCount(0);
  await page.getByRole('button', {name: 'Check changes', exact: true}).click();
  await expect(page.getByRole('heading', {name: 'Draft passes preflight', exact: true})).toBeVisible();
  const review = page.getByRole('region', {name: 'Configuration validation result'});
  await expect(review).toContainText('Device availability'); await expect(review).toContainText('Live setting');
  expect(validations.at(-1)).toMatchObject({configuration: {availability: {active_timeout_seconds: 1200, ping: false}}});
  expect(validations.at(-1)).not.toHaveProperty('document');
  await page.screenshot({path: 'test-results/configuration-form-review.png', fullPage: true});
  await page.evaluate(() => {document.documentElement.dataset.theme = 'dark';});
  await page.screenshot({path: 'test-results/configuration-form-dark.png', fullPage: true});
  await page.evaluate(() => {document.documentElement.dataset.theme = 'light';});
  // Switching views keeps the draft; the gateway converts it with the same parser.
  await page.getByRole('button', {name: 'Advanced (TOML)', exact: true}).click();
  const editor = page.getByLabel('Configuration draft (TOML)');
  await expect(editor).toHaveValue(/active_timeout_seconds = 1200/); await expect(editor).toHaveValue(/ping = false/);
  await editor.fill((await editor.inputValue()).replace('active_timeout_seconds = 1200', 'active_timeout_seconds = 1800'));
  await page.getByRole('button', {name: 'Settings form', exact: true}).click();
  await expect(mains).toHaveValue('1800'); await expect(page.getByRole('switch', {name: 'Check on mains-powered devices'})).not.toBeChecked();
  await page.getByRole('button', {name: 'Advanced (TOML)', exact: true}).click();
  await editor.fill(`${await editor.inputValue()}\nnot valid = = toml`);
  await page.getByRole('button', {name: 'Settings form', exact: true}).click();
  await expect(page.getByRole('heading', {name: 'Draft needs changes', exact: true})).toBeVisible();
  await expect(editor).toBeVisible();
  await editor.fill((await editor.inputValue()).replace('\nnot valid = = toml', ''));
  await page.getByRole('button', {name: 'Settings form', exact: true}).click();
  await page.getByRole('button', {name: 'Check changes', exact: true}).click();
  await page.getByRole('button', {name: 'Apply configuration', exact: true}).click();
  await expect(page.getByRole('main').getByRole('status')).toContainText('succeeded');
  await expect(mains).toHaveValue('1800');
  const saved = await readFile(join(dir, 'config.toml'), 'utf8');
  expect(saved).toContain('active_timeout_seconds = 1800'); expect(saved).toContain('ping = false');
  const current = await (await fetch(`${url}/api/v1/configuration`, {headers: {Authorization: `Bearer ${token}`}})).json();
  expect(current.configuration.availability).toMatchObject({active_timeout_seconds: 1800, ping: false});
  await expect(page.getByRole('button', {name: 'Use default (10 minutes)', exact: true})).toBeVisible();
  await page.setViewportSize({width: 390, height: 844});
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);
  await page.screenshot({path: 'test-results/configuration-form-mobile.png', fullPage: true});
  await page.getByRole('button', {name: 'Open Networks', exact: true}).click();
  await expect(page.getByRole('heading', {name: 'Networks', exact: true})).toBeVisible();
});

test('settings saved while a network is starting wait for it and then apply', async ({page}) => {
  await page.goto(url); await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential', {exact: true}).fill(token);
  await page.getByRole('button', {name: 'Connect', exact: true}).click();
  // The gateway refuses settings while a network starts or stops; the first two submissions
  // meet that answer, as right after a restart that applied settings.
  let refused = 0, submitted = 0;
  await page.route('**/api/v1/operations', async route => {
    const body = route.request().method() === 'POST' ? route.request().postDataJSON() : null;
    if (body?.action !== 'configuration.apply') return route.continue();
    submitted++;
    if (refused < 2) {
      refused++;
      return route.fulfill({status: 409, contentType: 'application/json', body: JSON.stringify({code: 'network_transition_conflict', message: 'A network is starting or stopping; change settings or catalogs when it has finished.', request_id: null})});
    }
    return route.continue();
  });
  await openToml(page);
  const editor = page.getByLabel('Configuration draft (TOML)');
  await expect(editor).toHaveValue(/schema_version/);
  await editor.fill((await editor.inputValue()).replace(/name = "[^"]*"/, 'name = "Saved after a start"'));
  await page.getByRole('button', {name: 'Check changes', exact: true}).click();
  await page.getByRole('button', {name: 'Apply configuration', exact: true}).click();
  await expect(page.getByRole('main').getByRole('status')).toContainText('succeeded', {timeout: 15000});
  expect(refused).toBe(2); expect(submitted).toBe(3);
  await expect(page.getByText('A network is starting or stopping', {exact: false})).toHaveCount(0);
  expect(await readFile(join(dir, 'config.toml'), 'utf8')).toContain('Saved after a start');
  await page.unroute('**/api/v1/operations');
});
