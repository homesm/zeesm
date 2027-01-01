import {test, expect, type Page} from '@playwright/test';
import {spawn, type ChildProcess} from 'node:child_process';
import {mkdtemp, writeFile, rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {randomBytes, randomUUID} from 'node:crypto';
import {stopChildren} from './processes';
const children: ChildProcess[] = [], token = randomBytes(32).toString('hex'), url = 'http://127.0.0.1:18877';
const network = 'fdc49662-98a4-47ed-a3ed-8dbd045c3e2d';
const headers = {Authorization: 'Bearer ' + token, 'Content-Type': 'application/json'};
let directory = '';

async function operation(action: string, args: object) {
  const body = {request_id: randomUUID(), admit_before: new Date(Date.now() + 30000).toISOString(), target: {kind: 'network', id: network}, action, arguments: args, timeout_ms: 5000};
  const accepted = await (await fetch(url + '/api/v1/operations', {method: 'POST', headers, body: JSON.stringify(body)})).json();
  await expect.poll(async () => (await (await fetch(url + '/api/v1/operations/' + accepted.operation_id, {headers})).json()).status, {timeout: 15000}).toBe('succeeded');
}
async function signIn(page: Page) {
  await page.goto(url);
  await page.getByRole('button', {name: 'Sign in with an API credential'}).click();
  await page.getByLabel('API credential', {exact: true}).fill(token);
  await page.getByRole('button', {name: 'Connect', exact: true}).click();
  await page.getByRole('button', {name: 'Networks', exact: true}).click();
}

test.beforeAll(async () => {
  directory = await mkdtemp(join(tmpdir(), 'zeesm-pairing-ui-'));
  await writeFile(join(directory, 'token'), token, {mode: 0o600});
  const config = [
    'schema_version=1', 'data_dir=' + JSON.stringify(join(directory, 'data')),
    '[backup]', 'automatic_refresh=false', '[device_setup]', 'enabled=false',
    '[api]', 'unix_socket=""', 'listen="127.0.0.1:18877"', 'token_file=' + JSON.stringify(join(directory, 'token')),
    '[ui]', 'enabled=true', 'assets_dir=' + JSON.stringify(resolve('dist')),
    '[[networks]]', 'id="' + network + '"', 'name="Living room network"', 'backend="emulator"', 'transport="tcp:127.0.0.1:19187"', 'mode="attach"',
  ].join('\n');
  await writeFile(join(directory, 'config.toml'), config);
  // The first device reports a battery, so it cannot let other devices join.
  children.push(spawn('../target/debug/zeesm-emulator', ['--listen', '127.0.0.1:19187', '--network-id', network, '--devices', '12', '--extra-clusters', '0001'], {stdio: 'inherit'}));
  children.push(spawn('../target/debug/zeesm', ['serve', '--config', join(directory, 'config.toml')], {stdio: 'inherit'}));
  await expect.poll(async () => { try { return (await (await fetch(url + '/api/v1/networks', {headers})).json()).items?.[0]?.state; } catch { return ''; } }, {timeout: 20000}).toBe('ready');
  // The network map marks which mains-powered devices route for others.
  await operation('network.map.scan', {});
});
test.afterAll(async () => { await stopChildren(children); if (directory) await rm(directory, {recursive: true, force: true}); });

test('pairing opens on the whole network or through one chosen device', async ({page}) => {
  test.setTimeout(60000);
  const errors: string[] = []; page.on('pageerror', e => errors.push(e.message));
  await page.setViewportSize({width: 1440, height: 1050});
  await signIn(page);
  const living = page.getByRole('article', {name: 'Living room network'});
  await expect(living.locator('.badge')).toHaveText('Running');
  await expect(living.locator('dd').filter({hasText: /^Closed$/})).toBeVisible();
  await living.getByRole('button', {name: 'Pair through a specific device', exact: true}).click();
  const picker = living.locator('section[aria-label="Pair through a specific device"]');
  await expect(picker.getByText('New devices join through the nearest powered device', {exact: false})).toBeVisible();
  const options = picker.getByLabel('Device to pair through').locator('option');
  // Battery devices and the map's end devices are left out; routers are marked.
  await expect(options).toHaveCount(2);
  await expect(options.first()).toContainText('(router in the last network map)');
  await page.screenshot({path: 'test-results/pairing-picker.png', fullPage: true});
  const chosen = await picker.getByLabel('Device to pair through').inputValue();
  await picker.getByRole('button', {name: 'Open pairing through this device for 60 seconds'}).click();
  await expect(picker).toHaveCount(0);
  await expect(living.locator('dd').filter({hasText: /^Open through .+ until /})).toBeVisible();
  const record = await (await fetch(url + '/api/v1/networks/' + network, {headers})).json();
  expect(record.permit_join_scope).toBe('router');
  expect(record.permit_join_via).toBe(chosen);
  await page.screenshot({path: 'test-results/pairing-router-open.png', fullPage: true});
  await living.getByRole('button', {name: 'Open pairing for 1 minute', exact: true}).click();
  await expect(living.locator('dd').filter({hasText: /^Open on the whole network until /})).toBeVisible();
  await page.screenshot({path: 'test-results/pairing-network-open.png', fullPage: true});
  await living.getByRole('button', {name: 'Close pairing', exact: true}).click();
  await expect(living.locator('dd').filter({hasText: /^Closed$/})).toBeVisible();
  // The 2- and 4-minute buttons open the whole network for 120 and 240 seconds.
  for (const [name, seconds] of [['Open pairing for 2 minutes', 120], ['Open pairing for 4 minutes', 240]] as const) {
    const asked = Date.now();
    await living.getByRole('button', {name, exact: true}).click();
    await expect(living.locator('dd').filter({hasText: /^Open on the whole network until /})).toBeVisible();
    const open = await (await fetch(url + '/api/v1/networks/' + network, {headers})).json();
    const left = (Date.parse(open.permit_join_until) - asked) / 1000;
    expect(left, name).toBeGreaterThan(seconds - 5);
    expect(left, name).toBeLessThanOrEqual(seconds + 5);
    await living.getByRole('button', {name: 'Close pairing', exact: true}).click();
    await expect(living.locator('dd').filter({hasText: /^Closed$/})).toBeVisible();
  }
  await page.setViewportSize({width: 390, height: 844});
  await living.getByRole('button', {name: 'Pair through a specific device', exact: true}).click();
  await expect(picker.getByLabel('Device to pair through').locator('option')).toHaveCount(2);
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth)).toBe(true);
  await page.screenshot({path: 'test-results/pairing-picker-mobile.png', fullPage: true});
  expect(errors).toEqual([]);
});

test('pairing with a code opens the network for that device without showing the code', async ({page}) => {
  test.setTimeout(60000);
  const errors: string[] = []; page.on('pageerror', e => errors.push(e.message));
  await page.setViewportSize({width: 1440, height: 1050});
  await signIn(page);
  const living = page.getByRole('article', {name: 'Living room network'});
  await expect(living.locator('.badge')).toHaveText('Running');
  await living.getByRole('button', {name: 'Pair with a code', exact: true}).click();
  const form = living.locator('section[aria-label="Pair with a code"]');
  await expect(form.getByText('Some devices only join with the code printed on them or on their box.')).toBeVisible();
  const code = form.getByLabel('Code', {exact: true});
  const ieee = form.getByLabel('Device address (IEEE)');
  await expect(code).toHaveAttribute('type', 'password');
  // The camera button appears only where the browser can read QR codes.
  const scanner = await page.evaluate(() => 'BarcodeDetector' in globalThis && typeof navigator.mediaDevices?.getUserMedia === 'function');
  await expect(form.getByRole('button', {name: 'Scan QR code'})).toHaveCount(scanner ? 1 : 0);
  await page.screenshot({path: 'test-results/pairing-code-form.png', fullPage: true});
  // Wrong check characters are refused in plain words; the code field is cleared.
  await code.fill('83FED3407A939723A5C639B26916D505C3B4');
  await ieee.fill('00124b00aabbccdd');
  await form.getByRole('button', {name: 'Pair this device'}).click();
  await expect(page.locator('.feedback [role="alert"]')).toContainText("check characters don't match");
  await expect(code).toHaveValue('');
  await expect(form).toBeVisible();
  await page.screenshot({path: 'test-results/pairing-code-rejected.png', fullPage: true});
  // The text under a QR code names the device itself.
  await ieee.fill('');
  await code.fill('Z:00124B00AABBCCDD$I:83FED3407A939723A5C639B26916D505C3B5');
  await form.getByRole('button', {name: 'Pair this device'}).click();
  await expect(form).toHaveCount(0);
  const window = living.locator('dd').filter({hasText: /^Open on the whole network until /});
  await expect(window).toBeVisible();
  // The time left counts down beside the time it ends.
  const left = window.getByRole('timer');
  await expect(left).toHaveText(/^\((3:00|2:[45]\d) left\)$/);
  const before = await left.textContent();
  await expect(left).not.toHaveText(before!);
  await page.screenshot({path: 'test-results/pairing-code-open.png', fullPage: true});
  // The operation names only the device; neither it nor the page holds the code.
  const operations = await (await fetch(url + '/api/v1/operations', {headers})).json();
  const opened = operations.items.find((op: {result?: {install_code?: object}}) => op.result?.install_code);
  expect(opened.result.install_code).toEqual({ieee: '0x00124b00aabbccdd'});
  expect(JSON.stringify(operations).toUpperCase()).not.toContain('83FED340');
  expect((await page.content()).toUpperCase()).not.toContain('83FED340');
  await living.getByRole('button', {name: 'Close pairing', exact: true}).click();
  await expect(living.locator('dd').filter({hasText: /^Closed$/})).toBeVisible();
  // The form on a phone.
  await page.setViewportSize({width: 390, height: 844});
  await living.getByRole('button', {name: 'Pair with a code', exact: true}).click();
  await expect(form.getByLabel('Code', {exact: true})).toBeVisible();
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth)).toBe(true);
  await page.screenshot({path: 'test-results/pairing-code-form-mobile.png', fullPage: true});
  expect(errors).toEqual([]);
});

test('the device list opens pairing per network and counts down until it is closed', async ({page}) => {
  const errors: string[] = []; page.on('pageerror', e => errors.push(e.message));
  await page.setViewportSize({width: 1440, height: 1050});
  await signIn(page);
  await page.getByRole('button', {name: 'Devices', exact: true}).click();
  const pairing = page.getByRole('group', {name: 'Pairing', exact: true});
  const buttons = pairing.getByRole('group', {name: 'Open pairing on Living room network', exact: true});
  await buttons.getByRole('button', {name: 'Open pairing for 1 minute', exact: true}).click();
  const timer = pairing.getByRole('timer', {name: /^Pairing on Living room network is open for /});
  await expect(timer).toHaveText(/^Open, (1:00|0:[45]\d) left$/);
  await expect(buttons).toHaveCount(0);
  const record = await (await fetch(url + '/api/v1/networks/' + network, {headers})).json();
  expect(record.permit_join_scope).not.toBe('router');
  expect(Date.parse(record.permit_join_until) - Date.now()).toBeGreaterThan(40000);
  // The countdown moves on its own.
  const shown = await timer.textContent();
  await expect(timer).not.toHaveText(shown!);
  // Open again is a fresh window of the length chosen, pressed by the person; it ends later.
  await pairing.getByRole('button', {name: 'Open pairing on Living room network again', exact: true}).click();
  await expect.poll(async () => Date.parse((await (await fetch(url + '/api/v1/networks/' + network, {headers})).json()).permit_join_until))
    .toBeGreaterThan(Date.parse(record.permit_join_until));
  await expect(timer).toHaveText(/^Open, (1:00|0:5\d) left$/);
  await page.screenshot({path: 'test-results/pairing-open-again.png', fullPage: true});
  await pairing.getByRole('button', {name: 'Close pairing on Living room network', exact: true}).click();
  await expect(pairing.getByRole('timer')).toHaveCount(0);
  await expect(buttons.getByRole('button', {name: 'Open pairing for 4 minutes', exact: true})).toBeEnabled();
  await expect.poll(async () => (await (await fetch(url + '/api/v1/networks/' + network, {headers})).json()).permit_join_until ?? null).toBeNull();
  await page.setViewportSize({width: 390, height: 844});
  await expect(buttons).toBeVisible();
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth)).toBe(true);
  expect(errors).toEqual([]);
});
