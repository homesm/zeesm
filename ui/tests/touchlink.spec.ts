import {test, expect, type Page} from '@playwright/test';
import {spawn, spawnSync, type ChildProcess} from 'node:child_process';
import {mkdtemp, writeFile, readFile, rm} from 'node:fs/promises';
import {createServer, type Server} from 'node:http';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {randomBytes} from 'node:crypto';
import {stopChildren} from './processes';

// Networks → Touchlink: scanning a running Ember network whose emulator has a Touchlink light on
// channel 20, identify, factory reset after an are-you-sure step, the Hue reset by serial number,
// a driver without Touchlink, a phone-sized screen and the German pack.
const children: ChildProcess[] = [], token = randomBytes(32).toString('hex'), url = 'http://127.0.0.1:18961';
const kitchen = '0c1d2e3f-4a5b-4c6d-8e7f-9a0b1c2d3e51', hall = '0c1d2e3f-4a5b-4c6d-8e7f-9a0b1c2d3e52';
const headers = {Authorization: `Bearer ${token}`};
let directory = '', source: Server;
test.beforeAll(async () => {
  test.setTimeout(60000);
  const generated = spawnSync(process.execPath, ['scripts/i18n.mjs', 'index'], {encoding: 'utf8'}); expect(generated.status, generated.stderr).toBe(0);
  source = createServer(async (request, response) => { const name = (request.url || '').replace(/^\/packs\//, ''); try { response.writeHead(200, {'content-type': 'application/json'}).end(await readFile(join('dist-languages', name))); } catch { response.writeHead(404).end(); } });
  await new Promise<void>(done => source.listen(19363, '127.0.0.1', done));
  directory = await mkdtemp(join(tmpdir(), 'zeesm-touchlink-ui-'));
  await writeFile(join(directory, 'token'), token, {mode: 0o600});
  const network = (id: string, name: string, backend: string, port: number) => ['[[networks]]', `id="${id}"`, `name="${name}"`, `backend="${backend}"`, `transport="tcp:127.0.0.1:${port}"`, 'mode="attach"'];
  await writeFile(join(directory, 'config.toml'), [
    'schema_version=1', 'data_dir=' + JSON.stringify(join(directory, 'data')), '[backup]', 'automatic_refresh=false', '[device_setup]', 'enabled=false',
    '[api]', 'unix_socket=""', 'listen="127.0.0.1:18961"', 'token_file=' + JSON.stringify(join(directory, 'token')),
    '[ui]', 'enabled=true', 'assets_dir=' + JSON.stringify(resolve('dist')), 'language_packs_url="http://127.0.0.1:19363/packs/"',
    ...network(kitchen, 'Kitchen network', 'ember', 19361), ...network(hall, 'Hall network', 'emulator', 19362),
  ].join('\n'));
  children.push(spawn('../target/debug/zeesm-ezsp-emulator', ['--listen', '127.0.0.1:19361', '--touchlink-target', '20'], {stdio: 'inherit'}));
  children.push(spawn('../target/debug/zeesm-emulator', ['--listen', '127.0.0.1:19362', '--network-id', hall], {stdio: 'inherit'}));
  children.push(spawn('../target/debug/zeesm', ['serve', '--config', join(directory, 'config.toml')], {stdio: 'inherit'}));
  await expect.poll(async () => { try { return (await (await fetch(`${url}/api/v1/networks`, {headers})).json()).items.map((n: any) => n.state).join(); } catch { return ''; } }, {timeout: 40000}).toBe('ready,ready');
});
test.afterAll(async () => { await stopChildren(children); source?.close(); if (directory) await rm(directory, {recursive: true, force: true}); });

async function open(page: Page) {
  await page.goto(url);
  await page.getByRole('button', {name: 'Sign in with an API credential'}).click();
  await page.getByLabel('API credential', {exact: true}).fill(token);
  await page.getByRole('button', {name: 'Connect', exact: true}).click();
  await page.getByRole('button', {name: 'Networks', exact: true}).click();
  await page.getByRole('button', {name: 'Touchlink', exact: true}).click();
  return page.getByRole('region', {name: 'Touchlink', exact: true});
}
const fits = (page: Page) => page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth);

test('scanning finds the light, identify and a confirmed factory reset reach it, and Hue reset takes serial numbers', async ({page}) => {
  test.setTimeout(150000);
  const errors: string[] = []; page.on('pageerror', error => errors.push(error.message));
  await page.setViewportSize({width: 1280, height: 1000});
  const view = await open(page);
  await expect(page).toHaveURL(/#\/networks\/touchlink$/);
  await expect(view.getByRole('combobox', {name: 'Coordinator', exact: true})).toHaveValue(kitchen);
  await expect(view.getByText('the coordinator leaves channel 15 for about ten seconds')).toBeVisible();
  await page.screenshot({path: 'test-results/touchlink-ready.png', fullPage: true});

  await view.getByRole('button', {name: 'Scan for Touchlink devices', exact: true}).click();
  await expect(view.getByRole('status').filter({hasText: 'Looking for Touchlink devices on channels 11 to 26'})).toBeVisible();
  await expect(view.getByRole('button', {name: 'Stop', exact: true})).toBeVisible();
  await page.screenshot({path: 'test-results/touchlink-scanning.png', fullPage: true});
  const found = view.getByRole('region', {name: 'Touchlink devices found', exact: true});
  const light = found.getByRole('listitem', {name: '0x0017880100abcdef', exact: true});
  await expect(light).toBeVisible({timeout: 30000});
  await expect(light).toContainText('On a network');
  await expect(light.locator('dd').first()).toHaveText('20');
  await expect(light).toContainText('PAN 0x5a5a, address 0x4b1d');
  await expect(view.getByRole('button', {name: 'Stop', exact: true})).toHaveCount(0);
  await page.screenshot({path: 'test-results/touchlink-found.png', fullPage: true});

  await light.getByRole('button', {name: 'Identify', exact: true}).click();
  await expect(view.getByRole('status').filter({hasText: '0x0017880100abcdef should blink or beep for about 10 seconds.'})).toBeVisible({timeout: 30000});

  // The reset is dangerous: it runs only after the are-you-sure step, and Cancel sends nothing.
  await light.getByRole('button', {name: 'Factory reset', exact: true}).click();
  const question = page.getByRole('alertdialog', {name: 'Reset 0x0017880100abcdef to factory settings?', exact: true});
  await expect(question).toContainText('Pair it again afterwards.');
  await page.screenshot({path: 'test-results/touchlink-reset-question.png', fullPage: true});
  await question.getByRole('button', {name: 'Cancel', exact: true}).click();
  await expect(question).toHaveCount(0);
  expect((await (await fetch(`${url}/api/v1/operations`, {headers})).json()).items.some((o: any) => o.action === 'network.touchlink.reset')).toBe(false);
  await light.getByRole('button', {name: 'Factory reset', exact: true}).click();
  await question.getByRole('button', {name: 'Reset to factory settings', exact: true}).click();
  await expect(view.getByRole('status').filter({hasText: '0x0017880100abcdef is factory new now.'})).toBeVisible({timeout: 30000});
  await page.screenshot({path: 'test-results/touchlink-reset-done.png', fullPage: true});

  // Hue reset by serial number: invalid input is explained and cannot be sent.
  await view.getByText('Reset Philips Hue lights by serial number', {exact: true}).click();
  const serials = view.getByRole('textbox', {name: 'Serial numbers', exact: true});
  await serials.fill('A1B2C3, XYZ');
  await expect(view.getByRole('alert')).toContainText('Each serial number has six characters');
  await expect(view.getByRole('button', {name: 'Reset Hue lights', exact: true})).toBeDisabled();
  await serials.fill('A1B2C3');
  await view.getByRole('button', {name: 'Reset Hue lights', exact: true}).click();
  const hue = page.getByRole('alertdialog', {name: 'Reset these Hue lights to factory settings?', exact: true});
  await expect(hue).toContainText('serial numbers a1b2c3');
  await hue.getByRole('button', {name: 'Reset to factory settings', exact: true}).click();
  await expect(view.getByRole('status').filter({hasText: 'The reset was sent on 16 channels.'})).toBeVisible({timeout: 40000});
  await page.screenshot({path: 'test-results/touchlink-hue.png', fullPage: true});

  // Phone width.
  await page.setViewportSize({width: 390, height: 844});
  expect(await fits(page)).toBe(true);
  await page.screenshot({path: 'test-results/touchlink-mobile.png', fullPage: true});
  expect(errors).toEqual([]);
});

test('a driver without Touchlink says so, a cancelled scan reports the radio back, and German applies', async ({page}) => {
  test.setTimeout(90000);
  const errors: string[] = []; page.on('pageerror', error => errors.push(error.message));
  await page.setViewportSize({width: 1280, height: 1000});
  const view = await open(page);
  await view.getByRole('combobox', {name: 'Coordinator', exact: true}).selectOption(hall);
  await expect(view.getByRole('status')).toContainText('This radio\'s driver or firmware cannot send Touchlink frames.');
  await expect(view.getByRole('button', {name: 'Scan for Touchlink devices', exact: true})).toBeDisabled();
  await page.screenshot({path: 'test-results/touchlink-unavailable.png', fullPage: true});

  await view.getByRole('combobox', {name: 'Coordinator', exact: true}).selectOption(kitchen);
  await view.getByRole('button', {name: 'Scan for Touchlink devices', exact: true}).click();
  await view.getByRole('button', {name: 'Stop', exact: true}).click();
  await expect(view.getByRole('status').filter({hasText: 'Stopped. The coordinator is back on channel 15.'})).toBeVisible({timeout: 30000});
  await page.screenshot({path: 'test-results/touchlink-stopped.png', fullPage: true});

  // German.
  const installed = await page.evaluate(async () => { const session = await (await fetch('/api/v1/session')).json(); return (await fetch('/api/v1/ui/languages/de', {method: 'PUT', headers: {'X-CSRF-Token': session.csrf_token}})).status; });
  expect(installed).toBe(200);
  await page.reload(); await page.getByLabel('Language', {exact: true}).selectOption('de');
  const german = page.getByRole('region', {name: 'Touchlink', exact: true});
  await expect(german.getByRole('button', {name: 'Nach Touchlink-Geräten suchen', exact: true})).toBeVisible();
  await expect(german.getByText('Philips-Hue-Leuchten per Seriennummer zurücksetzen', {exact: true})).toBeVisible();
  await page.screenshot({path: 'test-results/touchlink-german.png', fullPage: true});
  expect(errors).toEqual([]);
});
