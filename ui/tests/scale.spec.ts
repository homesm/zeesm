import {test, expect, type Page} from '@playwright/test';
import {spawn, type ChildProcess} from 'node:child_process';
import {mkdtemp, writeFile, rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {randomBytes} from 'node:crypto';
import {stopChildren} from './processes';

const url = 'http://127.0.0.1:18807', token = randomBytes(32).toString('hex');
const children: ChildProcess[] = [];
let dir = '';
test.beforeAll(async () => {
  dir = await mkdtemp(join(tmpdir(), 'zeesm-scale-ui-'));
  await writeFile(join(dir, 'token'), token, {mode: 0o600});
  await writeFile(join(dir, 'config.toml'), `schema_version=1\ndata_dir=${JSON.stringify(join(dir, 'data'))}\n[api]\nunix_socket=""\nlisten="127.0.0.1:18807"\ntoken_file=${JSON.stringify(join(dir, 'token'))}\n[ui]\nenabled=true\nassets_dir=${JSON.stringify(resolve('dist'))}\n[[networks]]\nid="fdc49662-98a4-47ed-a3ed-8dbd045c3e2d"\nname="Large network"\nbackend="emulator"\ntransport="tcp:127.0.0.1:19108"\nmode="attach"\n`);
  children.push(spawn('../target/debug/zeesm-emulator', ['--listen', '127.0.0.1:19108', '--devices', '1000', '--workload', 'twelve-properties', '--reports-per-second', '200'], {stdio: 'inherit'}));
  children.push(spawn('../target/debug/zeesm', ['serve', '--config', join(dir, 'config.toml')], {stdio: 'inherit'}));
  await expect.poll(async () => {
    try { return (await (await fetch(`${url}/api/v1/networks`, {headers: {Authorization: `Bearer ${token}`}})).json()).items?.[0]?.state; }
    catch { return ''; }
  }, {timeout: 20000}).toBe('ready');
});
test.afterAll(async () => { await stopChildren(children); if (dir) await rm(dir, {recursive: true, force: true}); });

async function open(page: Page, credential = token) {
  const sent: any[] = [], received: any[] = [], requests: string[] = [], errors: string[] = [];
  let connection = 0;
  page.on('pageerror', error => errors.push(error.message));
  page.on('request', request => requests.push(new URL(request.url()).pathname));
  page.on('websocket', socket => {
    const generation = ++connection;
    socket.on('framesent', frame => sent.push({...JSON.parse(String(frame.payload)), connection: generation}));
    socket.on('framereceived', frame => { received.push({...JSON.parse(String(frame.payload)), connection: generation}); if (received.length > 5000) received.shift(); });
  });
  // Fault-injection handle for the real connection. Application bytes are unchanged.
  await page.addInitScript(() => {
    const Native = window.WebSocket;
    (window as any).testSockets = [];
    window.WebSocket = class extends Native { constructor(url: string | URL, protocols?: string | string[]) { super(url, protocols); (window as any).testSockets.push(this); } };
  });
  await page.goto(url); await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential').fill(credential); await page.getByRole('button', {name: 'Connect', exact: true}).click();
  await expect(page.getByText(/^1,000 devices(?: · .+)?$/)).toBeVisible();
  const subscribed = () => sent.filter(message => message.method === 'stream.subscribe');
  const states = () => subscribed().filter(message => message.params.filter.kinds.includes('state') && message.params.snapshot !== false);
  await expect.poll(() => states().length).toBeGreaterThan(0);
  return {sent, received, requests, errors, states, subscribed};
}

test('a thousand devices render a bounded viewport with keyboard, search, and live control', async ({page}) => {
  const trace = await open(page), list = page.getByRole('list', {name: 'Devices', exact: true});
  await expect.poll(() => list.getByRole('listitem').count()).toBeLessThanOrEqual(18);
  expect(trace.requests.filter(path => /^\/api\/v1\/(resources|groups|bindings|scenes|profiles|operations)$/.test(path))).toEqual([]);
  expect(trace.requests.some(path => /\/(DeviceDetails|Groups|Bindings|Scenes|Operations|Profiles)-/.test(path))).toBe(false);
  for (const message of trace.states()) expect(message.params.filter.resources.length).toBeLessThanOrEqual(18);
  const inventoryRequest = trace.subscribed().find(message => message.params.filter.kinds.includes('resource.upsert'));
  const inventoryId = trace.received.find(message => message.id === inventoryRequest.id)?.result.subscription_id;
  const pages = trace.received.filter(message => message.method === 'stream.snapshot.page' && message.params.subscription_id === inventoryId);
  expect(pages.reduce((total, page) => total + page.params.data.resources.length, 0)).toBe(1000);
  expect(pages.every(page => Object.keys(page.params.data.state).length === 0 && page.params.data.groups.length === 0)).toBe(true);

  await list.locator('.device-name').first().focus(); await page.keyboard.press('End');
  await expect(list.getByRole('listitem').last()).toHaveAttribute('aria-posinset', '1000');
  await expect(list.locator('[data-index="999"]')).toBeFocused();
  const finalResource = await list.getByRole('listitem').last().getAttribute('data-resource');
  await expect.poll(() => trace.states().at(-1)?.params.filter.resources.includes(finalResource)).toBe(true);
  await page.keyboard.press('Home'); await expect(list.locator('[data-index="0"]')).toBeFocused();
  await page.getByLabel('Search devices').fill('Emulated twelve-property device 999');
  await expect(page.getByText(/^1 device(?: · .+)?$/)).toBeVisible();
  const card = page.locator('article').filter({has: page.getByRole('button', {name: 'Emulated twelve-property device 999', exact: true})});
  await expect(card.getByRole('button', {name: 'Turn Emulated twelve-property device 999 on', exact: true})).toBeVisible();
  await card.getByRole('button', {name: 'Turn Emulated twelve-property device 999 on', exact: true}).click();
  await expect(card.getByRole('button', {name: 'Turn Emulated twelve-property device 999 off', exact: true})).toBeVisible();
  await page.getByRole('button', {name: 'Emulated twelve-property device 999', exact: true}).click();
  await expect(page.getByRole('heading', {name: 'Emulated twelve-property device 999', exact: true})).toBeFocused();
  await expect(page.getByRole('button', {name: 'Turn Emulated twelve-property device 999 off', exact: true})).toBeVisible();
  expect(trace.requests.some(path => /\/DeviceDetails-/.test(path))).toBe(true);
  await expect.poll(() => trace.states().at(-1)?.params.filter.resources.length).toBe(1);
  await page.getByRole('button', {name: '← All devices', exact: true}).click(); await page.getByLabel('Search devices').fill('');
  await page.setViewportSize({width: 390, height: 844});
  await expect(page.getByText(/^1,000 devices(?: · .+)?$/)).toBeVisible();
  await list.evaluate(element => { element.scrollTop = element.scrollHeight; });
  await expect(list.getByRole('listitem').last()).toHaveAttribute('aria-posinset', '1000');
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);
  await page.screenshot({path: 'test-results/scale-mobile.png', fullPage: true});
  expect(trace.errors).toEqual([]);
});

// Its own credential keeps the other tests on the default view.
test('the list and compact views of a thousand devices also render only the rows in view', async ({page, request}) => {
  const issued = await (await request.post(`${url}/api/v1/credentials`, {headers: {Authorization: `Bearer ${token}`}, data: {request_id: crypto.randomUUID(), admit_before: new Date(Date.now() + 30000).toISOString(), principal: 'scale-views', scopes: ['read', 'control']}})).json();
  const trace = await open(page, issued.token), choice = (name: string) => page.getByRole('group', {name: 'Layout', exact: true}).getByRole('button', {name, exact: true});
  await choice('List').click();
  const table = page.getByRole('table', {name: 'Devices', exact: true});
  await expect(table).toHaveAttribute('aria-rowcount', '1001');
  await expect(table.getByRole('columnheader')).toHaveCount(6);
  await expect.poll(() => table.getByRole('row').count()).toBeLessThanOrEqual(18);
  await table.locator('.device-name').first().focus(); await page.keyboard.press('End');
  await expect(table.getByRole('row').last()).toHaveAttribute('aria-rowindex', '1001');
  await expect(table.locator('[data-index="999"]')).toBeFocused();
  const last = await table.getByRole('row').last().getAttribute('data-resource');
  await expect.poll(() => trace.states().at(-1)?.params.filter.resources.includes(last)).toBe(true);
  for (const message of trace.states()) expect(message.params.filter.resources.length).toBeLessThanOrEqual(18);
  await choice('Compact').click();
  const list = page.getByRole('list', {name: 'Devices', exact: true});
  await expect.poll(() => list.getByRole('listitem').count()).toBeLessThanOrEqual(18);
  await expect(list.locator('.device-row.compact').first()).toBeVisible();
  await list.locator('.device-name').first().focus(); await page.keyboard.press('End');
  await expect(list.getByRole('listitem').last()).toHaveAttribute('aria-posinset', '1000');
  await page.setViewportSize({width: 390, height: 844});
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);
  await choice('List').click();
  await expect(table.getByRole('row').last()).toBeVisible();
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);
  // A phone-width row keeps room for the name and fits its value in the row's height.
  const rows = await table.locator('.virtual-devices [role=row]').evaluateAll(rows => rows.map(row => ({name: row.querySelector('.device-name')!.getBoundingClientRect().width, value: row.querySelector('.cell-value')!.scrollHeight, height: row.clientHeight})));
  expect(rows.length).toBeGreaterThan(5);
  for (const row of rows) { expect(row.name).toBeGreaterThan(110); expect(row.value).toBeLessThanOrEqual(row.height); }
  await page.screenshot({path: 'test-results/scale-list-mobile.png', fullPage: true});
  expect(trace.errors).toEqual([]);
});

test('navigation releases readings and loads only the selected management view', async ({page}) => {
  const trace = await open(page);
  await page.getByRole('button', {name: 'Networks', exact: true}).click();
  await expect(page.getByRole('heading', {name: 'Large network', exact: true})).toBeVisible();
  await expect.poll(() => trace.sent.filter(message => message.method === 'stream.unsubscribe').length).toBeGreaterThanOrEqual(2);
  const request = trace.subscribed().at(-1), sid = trace.received.find(message => message.id === request.id)?.result.subscription_id;
  expect(request.params.filter.kinds).toEqual(['network', 'network.removed', 'operation', 'radio_check']);
  const pageMessages = trace.received.filter(message => message.method === 'stream.snapshot.page' && message.params.subscription_id === sid);
  expect(pageMessages.length).toBeGreaterThan(0);
  expect(pageMessages.every(message => message.params.data.resources.length === 0 && Object.keys(message.params.data.state).length === 0)).toBe(true);
  const before = trace.received.length;
  // A protocol barrier proves subsequent changes come only from the active subscriptions.
  await page.getByRole('button', {name: 'Open pairing for 1 minute', exact: true}).click();
  await expect(page.getByText(/^Open on the whole network until /)).toBeVisible();
  const notifications = new Set(trace.subscribed().filter(message => message.params.snapshot === false).map(message => trace.received.find(reply => reply.id === message.id)?.result?.subscription_id));
  expect(trace.received.slice(before).some(message => message.method === 'stream.change' && message.params.change.kind === 'state' && !notifications.has(message.params.subscription_id))).toBe(false);
  await page.getByRole('button', {name: 'Diagnostics', exact: true}).click(); await page.getByRole('button', {name: 'Operations', exact: true}).click();
  await expect(page.getByRole('cell', {name: 'network.permit_join', exact: true})).toBeVisible();
  expect(trace.requests.some(path => path === '/api/v1/operations')).toBe(true);
  expect(trace.requests.some(path => path === '/api/v1/profiles')).toBe(false);
  await page.getByRole('button', {name: 'Supported devices', exact: true}).click(); await page.getByRole('button', {name: 'Profiles', exact: true}).click(); await expect(page.getByText('standard.on_off', {exact: true})).toBeVisible();
  expect(trace.requests.some(path => path === '/api/v1/profiles')).toBe(true);
  await page.getByRole('button', {name: 'Devices', exact: true}).click(); await expect(page.getByText(/^1,000 devices(?: · .+)?$/)).toBeVisible();
  await expect.poll(() => trace.states().length).toBeGreaterThan(1);
  expect(trace.errors).toEqual([]);
});

test('reconnection replaces snapshots and rapid scrolling keeps two active subscriptions', async ({page}) => {
  const trace = await open(page), list = page.getByRole('list', {name: 'Devices', exact: true});
  for (const fraction of [.8, .1, .9, .3, .6]) await list.evaluate((element, fraction) => { element.scrollTop = (element.scrollHeight - element.clientHeight) * fraction; }, fraction);
  await expect.poll(() => trace.states().length).toBeGreaterThan(1);
  await page.evaluate(() => (window as any).testSockets.at(-1).close());
  await expect(page.getByLabel('Live updates from zeesm')).toHaveText('Reconnecting to zeesm…');
  await expect(page.getByLabel('Live updates from zeesm')).toHaveText('Live updates on', {timeout: 10000});
  await expect(page.getByText(/^1,000 devices(?: · .+)?$/)).toBeVisible();
  await expect.poll(() => page.locator('.device-row').count()).toBeLessThanOrEqual(18);
  const live = new Set<string>(); let maximum = 0, generation = 0;
  for (const message of trace.sent) {
    if (message.connection !== generation) { live.clear(); generation = message.connection; }
    if (message.method === 'stream.unsubscribe') live.delete(message.params.subscription_id);
    if (message.method === 'stream.subscribe' && message.params.snapshot !== false) {
      const response = trace.received.find(reply => reply.id === message.id && reply.connection === generation);
      if (response?.result?.subscription_id) live.add(response.result.subscription_id);
      maximum = Math.max(maximum, live.size);
    }
  }
  expect(maximum).toBeLessThanOrEqual(2);
  expect(trace.received.some(message => message.error)).toBe(false);
  expect(trace.errors).toEqual([]);
});
