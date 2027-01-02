import {test, expect, type Page} from '@playwright/test';
import {spawn, spawnSync, type ChildProcess} from 'node:child_process';
import {mkdtemp, writeFile, readFile, rm} from 'node:fs/promises';
import {createServer, type Server} from 'node:http';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {randomBytes} from 'node:crypto';
import {stopChildren} from './processes';

// Diagnostics → Logs: recent daemon lines, level and network filters, following new lines over
// the live connection, the text download, a credential without diagnostics, a phone-sized
// screen and the German pack. The radio queue logs at debug level, so every command adds a
// line scoped to its network.
const children: ChildProcess[] = [], token = randomBytes(32).toString('hex'), reader = randomBytes(32).toString('hex');
const url = 'http://127.0.0.1:18941', network = 'fdc49662-98a4-47ed-a3ed-8dbd045c3e2d';
const headers = {Authorization: `Bearer ${token}`};
let directory = '', source: Server;
test.beforeAll(async () => {
  test.setTimeout(60000);
  const generated = spawnSync(process.execPath, ['scripts/i18n.mjs', 'index'], {encoding: 'utf8'}); expect(generated.status, generated.stderr).toBe(0);
  source = createServer(async (request, response) => { const name = (request.url || '').replace(/^\/packs\//, ''); try { response.writeHead(200, {'content-type': 'application/json'}).end(await readFile(join('dist-languages', name))); } catch { response.writeHead(404).end(); } });
  await new Promise<void>(done => source.listen(19343, '127.0.0.1', done));
  directory = await mkdtemp(join(tmpdir(), 'zeesm-logs-ui-'));
  await writeFile(join(directory, 'token'), token, {mode: 0o600});
  await writeFile(join(directory, 'reader'), reader, {mode: 0o600});
  await writeFile(join(directory, 'config.toml'), [
    'schema_version=1', 'data_dir=' + JSON.stringify(join(directory, 'data')),
    '[api]', 'unix_socket=""', 'listen="127.0.0.1:18941"', 'token_file=' + JSON.stringify(join(directory, 'token')),
    '[[api.credentials]]', 'principal="reader"', 'token_file=' + JSON.stringify(join(directory, 'reader')), 'scopes=["read"]',
    '[ui]', 'enabled=true', 'assets_dir=' + JSON.stringify(resolve('dist')), 'language_packs_url="http://127.0.0.1:19343/packs/"',
    '[[networks]]', `id="${network}"`, 'name="Living room network"', 'backend="emulator"', 'transport="tcp:127.0.0.1:19341"', 'mode="attach"',
  ].join('\n'));
  children.push(spawn('../target/debug/zeesm-emulator', ['--listen', '127.0.0.1:19341', '--network-id', network], {stdio: 'inherit'}));
  children.push(spawn('../target/debug/zeesm', ['serve', '--config', join(directory, 'config.toml')], {stdio: 'inherit', env: {...process.env, RUST_LOG: 'zeesm=info,zeesm::radio::queue=debug'}}));
  await expect.poll(async () => { try { return (await (await fetch(`${url}/api/v1/networks/${network}`, {headers})).json()).state; } catch { return ''; } }, {timeout: 30000}).toBe('ready');
});
test.afterAll(async () => { await stopChildren(children); source?.close(); if (directory) await rm(directory, {recursive: true, force: true}); });

async function signIn(page: Page, credential = token) {
  await page.goto(url);
  await page.getByRole('button', {name: 'Sign in with an API credential'}).click();
  await page.getByLabel('API credential', {exact: true}).fill(credential);
  await page.getByRole('button', {name: 'Connect', exact: true}).click();
  await expect(page.getByRole('heading', {level: 1, name: 'Devices', exact: true})).toBeVisible();
}
// One switch command through the API; returns its operation ID once it finished.
async function toggle(on: boolean) {
  const resources = (await (await fetch(`${url}/api/v1/resources`, {headers})).json()).items;
  const component = resources.find((r: any) => r.profile_id === 'standard.on_off').components[0].id;
  const response = await fetch(`${url}/api/v1/operations`, {method: 'POST', headers: {...headers, 'content-type': 'application/json'}, body: JSON.stringify({request_id: crypto.randomUUID(), admit_before: new Date(Date.now() + 30000).toISOString(), target: {kind: 'component', id: component}, action: 'switch.set', arguments: {on}, timeout_ms: 5000})});
  expect(response.status).toBe(202);
  const id = (await response.json()).operation_id as string;
  await expect.poll(async () => (await (await fetch(`${url}/api/v1/operations/${id}`, {headers})).json()).status).toBe('succeeded');
  return id;
}
const fits = (page: Page) => page.evaluate(() => document.documentElement.scrollWidth <= innerWidth);

test('the logs view filters recent lines, follows new ones and downloads them', async ({page}) => {
  test.setTimeout(90000);
  const errors: string[] = []; page.on('pageerror', error => errors.push(error.message));
  const reads: string[] = []; page.on('request', request => { const address = new URL(request.url()); if (address.pathname === '/api/v1/logs') reads.push(address.search); });
  // While `holdLogs` is set, log follow requests wait in the page until `releaseLogs()`.
  await page.addInitScript(() => {
    const Native = window.WebSocket, w = window as any; w.holdLogs = false; w.heldLogs = [];
    window.WebSocket = class extends Native {
      send(data: string | ArrayBufferLike | Blob | ArrayBufferView) { if (w.holdLogs && typeof data === 'string' && JSON.parse(data).method === 'logs.follow') { w.heldLogs.push([this, data]); return; } super.send(data); }
    };
    w.releaseLogs = () => { w.holdLogs = false; for (const [socket, data] of w.heldLogs.splice(0)) socket.send(data); };
  });
  await page.setViewportSize({width: 1280, height: 900});
  await signIn(page);
  await page.getByRole('navigation', {name: 'Main navigation'}).getByRole('button', {name: 'Diagnostics', exact: true}).click();
  const views = page.getByRole('group', {name: 'Views in Diagnostics'});
  await expect(views.getByRole('button')).toHaveText(['Runtime', 'Live feed', 'Operations', 'Logs', 'Traffic']);
  await expect(views.getByRole('button', {name: 'Runtime', exact: true})).toHaveAttribute('aria-current', 'page');
  await expect(page.getByRole('region', {name: 'Application'})).toBeVisible();
  await views.getByRole('button', {name: 'Logs', exact: true}).click();
  await expect(page.locator('header .eyebrow')).toHaveText('Gateway / Diagnostics / Logs');
  await expect(page).toHaveURL(/#\/diagnostics\/logs$/);
  // The controls share one row: the follow switch and the download link sit level with the filters.
  const controls = page.locator('.log-controls'), middle = async (selector: string) => { const box = (await controls.locator(selector).first().boundingBox())!; return box.y + box.height / 2; };
  const filter = await middle('select');
  for (const selector of ['.check', '.download-link']) expect(Math.abs(await middle(selector) - filter), selector).toBeLessThanOrEqual(3);
  const log = page.getByRole('region', {name: 'Daemon log'}), lines = log.getByRole('list', {name: 'Log lines'});
  // Information and above by default: the API start is there, debug lines are not.
  await expect(lines.getByText(/^zeesm API ready address=/)).toBeVisible();
  await expect(lines.getByText(/^coordinator command dequeued/)).toHaveCount(0);
  await expect(log.getByRole('status')).toContainText('following new lines');
  expect(reads).toEqual(['?limit=250&level=info']);

  // Debug and above: a new command's line arrives while following, without another read.
  await log.getByLabel('Level').selectOption('debug');
  await expect.poll(() => reads.length).toBe(2);
  const operation = await toggle(true);
  const pattern = new RegExp(`coordinator command dequeued .*operation=${operation}`), dequeued = lines.getByText(pattern);
  await expect(dequeued).toBeVisible({timeout: 10000});
  await expect(lines.getByRole('listitem').filter({hasText: pattern})).toContainText('Living room network');
  const second = await toggle(false);
  await expect(lines.getByText(new RegExp(`operation=${second}`)).first()).toBeVisible({timeout: 10000});
  expect(reads).toHaveLength(2);
  // The rendered rows stay a window over the list.
  expect(await lines.getByRole('listitem').count()).toBeLessThanOrEqual(30);
  // A selected line shows its full text.
  await lines.getByRole('button').filter({hasText: pattern}).click();
  await expect(log.getByLabel('Selected log line')).toContainText(`operation=${operation}`);
  await page.screenshot({path: 'test-results/logs-debug.png', fullPage: true});

  // Errors only: neither the start nor the command lines, and no line of another level.
  await log.getByLabel('Level').selectOption('error');
  await expect(lines.getByText(/^zeesm API ready/)).toHaveCount(0);
  await expect(lines.getByText(/^coordinator command dequeued/)).toHaveCount(0);
  await expect.poll(() => reads.at(-1)).toBe('?limit=250&level=error');
  await expect(lines.locator('.log-row:not(.level-error)')).toHaveCount(0);

  // One network's lines: the command lines, not the gateway's own.
  await log.getByLabel('Level').selectOption('debug');
  await log.getByLabel('Zigbee network').selectOption(network);
  await expect(lines.getByText(new RegExp(`operation=${second}`)).first()).toBeVisible();
  await expect(lines.getByText(/^zeesm API ready/)).toHaveCount(0);

  // Following off: no new lines and no reads.
  await log.getByLabel('Follow live').uncheck();
  await expect(log.getByRole('status')).toContainText('Following is off.');
  const count = reads.length, third = await toggle(true);
  await expect(log.getByRole('status')).toContainText('Following is off.');
  await expect(lines.getByText(new RegExp(`operation=${third}`))).toHaveCount(0);
  // Turning it on again catches up from the last line shown.
  await log.getByLabel('Follow live').check();
  await expect(lines.getByText(new RegExp(`operation=${third}`)).first()).toBeVisible({timeout: 10000});
  expect(reads).toHaveLength(count);
  // Switched off and on again before the gateway answered: the abandoned follow is ended
  // before the next one is asked for, so the gateway takes it and the log keeps following.
  await log.getByLabel('Follow live').uncheck();
  await page.evaluate(() => { (window as any).holdLogs = true; });
  await log.getByLabel('Follow live').check();
  await log.getByLabel('Follow live').uncheck();
  await log.getByLabel('Follow live').check();
  // Only the abandoned request went out; the next one waits for its answer.
  await expect.poll(() => page.evaluate(() => (window as any).heldLogs.length)).toBe(1);
  await page.evaluate(() => (window as any).releaseLogs());
  const fourth = await toggle(false);
  await expect(lines.getByText(new RegExp(`operation=${fourth}`)).first()).toBeVisible({timeout: 10000});
  await expect(log.getByRole('alert')).toHaveCount(0);
  await expect(log.getByLabel('Follow live')).toBeChecked();

  // The download holds the filtered lines as text.
  const [download] = await Promise.all([page.waitForEvent('download'), log.getByRole('link', {name: 'Download', exact: true}).click()]);
  expect(download.suggestedFilename()).toMatch(/^zeesm-log-\d{8}T\d{6}Z\.txt$/);
  const text = await readFile(await download.path(), 'utf8');
  expect(text).toContain(`operation=${third}`);
  expect(text).toContain(` network=${network}: `);
  expect(text).not.toContain('zeesm API ready');

  // The level, network and following are the person's settings: a reload shows them again.
  await log.getByLabel('Follow live').uncheck();
  await expect.poll(() => page.evaluate(async () => (await (await fetch('/api/v1/ui/settings')).json()).settings.logs)).toEqual({level: 'debug', network, follow: false});
  await page.reload();
  await expect(log.getByLabel('Level')).toHaveValue('debug');
  await expect(log.getByLabel('Zigbee network')).toHaveValue(network);
  await expect(log.getByLabel('Follow live')).not.toBeChecked();
  await expect(log.getByRole('status')).toContainText('Following is off.');
  await log.getByLabel('Follow live').check();

  await page.setViewportSize({width: 390, height: 844});
  expect(await fits(page)).toBe(true);
  await page.screenshot({path: 'test-results/logs-mobile.png', fullPage: true});
  await page.setViewportSize({width: 1280, height: 900});

  // German.
  const installed = await page.evaluate(async () => { const session = await (await fetch('/api/v1/session')).json(); return (await fetch('/api/v1/ui/languages/de', {method: 'PUT', headers: {'X-CSRF-Token': session.csrf_token}})).status; });
  expect(installed).toBe(200);
  await page.reload(); await page.getByLabel('Language', {exact: true}).selectOption('de');
  await expect(page.getByRole('group', {name: 'Ansichten in Diagnose'}).getByRole('button')).toHaveText(['Laufzeit', 'Live-Verlauf', 'Vorgänge', 'Protokoll', 'Datenverkehr']);
  await expect(page.getByRole('checkbox', {name: 'Live mitverfolgen'})).toBeVisible();
  await expect(page.getByRole('link', {name: 'Herunterladen', exact: true})).toBeVisible();
  await page.screenshot({path: 'test-results/logs-german.png', fullPage: true});
  expect(errors).toEqual([]);
});

test('a credential without diagnostics sees the runtime summary but no logs', async ({page}) => {
  const errors: string[] = []; page.on('pageerror', error => errors.push(error.message));
  await signIn(page, reader);
  await page.getByRole('navigation', {name: 'Main navigation'}).getByRole('button', {name: 'Diagnostics', exact: true}).click();
  await expect(page.getByRole('region', {name: 'Application'})).toBeVisible();
  await expect(page.getByRole('group', {name: 'Views in Diagnostics'}).getByRole('button')).toHaveText(['Runtime', 'Live feed', 'Operations', 'Traffic']);
  await page.goto(`${url}/#/diagnostics/logs`);
  await expect(page.getByText('Reading the gateway log needs the diagnostics permission.', {exact: true})).toBeVisible();
  const refused = await page.evaluate(async () => (await fetch('/api/v1/logs')).status);
  expect(refused).toBe(403);
  expect(errors).toEqual([]);
});
