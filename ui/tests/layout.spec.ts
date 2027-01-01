import {test, expect, type Page} from '@playwright/test';
import {spawn, type ChildProcess} from 'node:child_process';
import {mkdtemp, writeFile, rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {randomBytes} from 'node:crypto';
import {stopChildren} from './processes';
import {expectAccessible} from './axe';

// The layout of the main screens: the grouped menu, compact device cards, the grouped network
// card and a network that was never created, spacing, accordions, the High contrast menu and
// the footer build. An emulator network with three devices, and a blank Z-Stack radio.
const children: ChildProcess[] = [], token = randomBytes(32).toString('hex'), url = 'http://127.0.0.1:18931';
const bin = process.env.ZEESM_BIN || '../target/debug';
const home = '3f0c7e2a-1b5d-4c8e-9a6f-2d4b8e1c7a01', attic = '3f0c7e2a-1b5d-4c8e-9a6f-2d4b8e1c7a02';
const headers = {Authorization: 'Bearer ' + token};
let directory = '';
const state = async (id: string) => { try { return (await (await fetch(`${url}/api/v1/networks/${id}`, {headers})).json()).state; } catch { return ''; } };

test.beforeAll(async () => {
  test.setTimeout(60000);
  directory = await mkdtemp(join(tmpdir(), 'zeesm-layout-ui-'));
  await writeFile(join(directory, 'token'), token, {mode: 0o600});
  await writeFile(join(directory, 'config.toml'), [
    'schema_version=1',  'data_dir=' + JSON.stringify(join(directory, 'data')),
    '[api]', 'unix_socket=""', 'listen="127.0.0.1:18931"', 'token_file=' + JSON.stringify(join(directory, 'token')),
    '[ui]', 'enabled=true', 'assets_dir=' + JSON.stringify(resolve('dist')),
    '[[networks]]', `id="${home}"`, 'name="Home"', 'backend="emulator"', 'transport="tcp:127.0.0.1:19331"', 'mode="attach"',
    '[[networks]]', `id="${attic}"`, 'name="Attic"', 'backend="znp"', 'transport="tcp:127.0.0.1:19332"', 'mode="attach"', 'autostart=false',
  ].join('\n'));
  // Battery levels in half-percent units: the switch at 90 %, the temperature sensor at 45 %.
  children.push(spawn(bin + '/zeesm-emulator', ['--listen', '127.0.0.1:19331', '--network-id', home, '--devices', '3', '--battery-levels', '180,90'], {stdio: 'inherit'}));
  children.push(spawn(bin + '/zeesm-znp-emulator', ['--listen', '127.0.0.1:19332', '--formation', 'blank'], {stdio: 'inherit'}));
  children.push(spawn(bin + '/zeesm', ['serve', '--config', join(directory, 'config.toml')], {stdio: 'inherit'}));
  await expect.poll(async () => [await state(home), await state(attic)].join(), {timeout: 30000}).toBe('ready,stopped');
});
test.afterAll(async () => { await stopChildren(children); if (directory) await rm(directory, {recursive: true, force: true}); });

async function signIn(page: Page, credential = token) {
  await page.goto(url);
  await page.getByRole('button', {name: 'Sign in with an API credential'}).click();
  await page.getByLabel('API credential', {exact: true}).fill(credential);
  await page.getByRole('button', {name: 'Connect', exact: true}).click();
  await expect(page.getByRole('heading', {level: 1, name: 'Devices', exact: true})).toBeVisible();
}
const fits = (page: Page) => page.evaluate(() => document.documentElement.scrollWidth <= innerWidth);

// Default cards, a table row or a compact card per device: one choice for every device list, kept
// with the signed-in person's settings. Its own credential leaves the administrator's settings as
// they are.
test('the device lists show cards, a table or compact cards, and the choice follows the person', async ({page, request}) => {
  test.setTimeout(90000);
  const errors: string[] = []; page.on('pageerror', e => errors.push(e.message));
  const issued = await (await request.post(`${url}/api/v1/credentials`, {headers, data: {request_id: crypto.randomUUID(), admit_before: new Date(Date.now() + 30000).toISOString(), principal: 'device-views', scopes: ['read', 'control']}})).json();
  const own = {Authorization: 'Bearer ' + issued.token};
  await page.setViewportSize({width: 1280, height: 900});
  await signIn(page, issued.token);
  const views = page.getByRole('group', {name: 'Layout', exact: true}), choice = (name: string) => views.getByRole('button', {name, exact: true});
  await expect(views.getByRole('button')).toHaveText(['Default', 'List', 'Compact']);
  await expect(choice('Default')).toHaveAttribute('aria-pressed', 'true');
  const names = ['Emulated switch', 'Emulated temperature', 'Emulated switch 3'];
  const card = (name: string) => page.locator('article.device').filter({has: page.getByRole('button', {name, exact: true})});
  await expect(card('Emulated temperature').getByLabel('temperature reading for Emulated temperature', {exact: true})).toContainText('°C');
  const cards = await Promise.all(names.map(async name => (await card(name).boundingBox())!));

  // List: a table row per device with its state, readings or switch, battery, last report and signal.
  await choice('List').click();
  await expect(choice('List')).toHaveAttribute('aria-pressed', 'true');
  const table = page.getByRole('table', {name: 'Devices', exact: true});
  await expect(table.getByRole('columnheader')).toHaveText(['Device', 'Status', 'Value', 'Battery', 'Last seen', 'Signal']);
  await expect(table.getByRole('row')).toHaveCount(4);
  await expect(page.locator('article.device')).toHaveCount(0);
  const row = (name: string) => table.getByRole('row').filter({has: page.getByRole('button', {name, exact: true})});
  const sensorRow = row('Emulated temperature');
  await expect(sensorRow.getByLabel('temperature reading for Emulated temperature', {exact: true})).toContainText('°C');
  await expect(sensorRow.getByLabel('battery reading for Emulated temperature', {exact: true})).toHaveText(/^(45 %|Waiting for a report)$/);
  await expect(sensorRow.getByRole('cell').nth(1)).toHaveText('online');
  await expect(sensorRow.getByRole('cell').nth(4)).toHaveText(/ago$|^now$/);
  await expect(row('Emulated switch 3').getByRole('cell').nth(3)).toHaveText('');
  for (const name of names) expect((await row(name).boundingBox())!.height).toBeLessThan(80);
  const plugRow = row('Emulated switch');
  await plugRow.getByRole('button', {name: 'Turn Emulated switch on', exact: true}).click();
  await expect(plugRow.getByRole('button', {name: 'Turn Emulated switch off', exact: true})).toBeVisible();
  await expectAccessible(page, 'device list');
  await page.screenshot({path: 'test-results/layout-device-views-list.png', fullPage: true});

  // Compact: the same readings, switch and facts in less room, with the name opening the device.
  await choice('Compact').click();
  const compact = (name: string) => page.locator('article.device.compact').filter({has: page.getByRole('button', {name, exact: true})});
  await expect(page.locator('article.device.compact')).toHaveCount(3);
  const sensor = compact('Emulated temperature');
  await expect(sensor.getByLabel('temperature reading for Emulated temperature', {exact: true})).toContainText('°C');
  await expect(sensor.getByLabel('battery reading for Emulated temperature', {exact: true})).toHaveText(/^Battery: (45 %|Waiting for a report)$/);
  await expect(sensor.getByLabel(/^Last seen /)).toBeVisible();
  await expect(sensor.locator('.badge').first()).toHaveText('online');
  await expect(page.getByRole('button', {name: /^Details and settings/})).toHaveCount(0);
  for (const [index, name] of names.entries()) {
    const box = (await compact(name).boundingBox())!;
    expect(box.width * box.height, name).toBeLessThan(cards[index].width * cards[index].height * 0.6);
  }
  const plug = compact('Emulated switch');
  await plug.getByRole('button', {name: 'Turn Emulated switch off', exact: true}).click();
  await expect(plug.getByRole('button', {name: 'Turn Emulated switch on', exact: true})).toBeVisible();
  await expectAccessible(page, 'compact devices');
  await page.screenshot({path: 'test-results/layout-device-views-compact.png', fullPage: true});

  // The choice is the person's: stored on the gateway, back after a reload, on every device list.
  await expect.poll(async () => (await (await request.get(`${url}/api/v1/ui/settings`, {headers: own})).json()).settings.layouts.devices).toBe('compact');
  expect((await (await request.get(`${url}/api/v1/ui/settings`, {headers})).json()).settings.layouts.devices).toBe('default');
  await page.reload();
  await expect(choice('Compact')).toHaveAttribute('aria-pressed', 'true');
  await expect(page.locator('article.device.compact')).toHaveCount(3);
  const sections = page.getByRole('group', {name: 'Views in Devices'});
  for (const view of [/^Left the network/, /^Interview failed/, /^Removed devices$/]) {
    await sections.getByRole('button', {name: view}).click();
    await expect(choice('Compact')).toHaveAttribute('aria-pressed', 'true');
  }
  await choice('List').click();
  await sections.getByRole('button', {name: 'All devices', exact: true}).click();
  await expect(table.getByRole('row')).toHaveCount(4);

  // At phone width the list labels each value instead of the column headings, and nothing scrolls sideways.
  await page.setViewportSize({width: 390, height: 844});
  await expect(table.getByRole('columnheader').first()).toBeHidden();
  await expect(sensorRow.getByText('Battery:', {exact: true})).toBeVisible();
  expect(await fits(page)).toBe(true);
  await page.screenshot({path: 'test-results/layout-device-views-list-mobile.png', fullPage: true});
  await choice('Compact').click();
  await expect(page.locator('article.device.compact')).toHaveCount(3);
  expect(await fits(page)).toBe(true);
  await page.screenshot({path: 'test-results/layout-device-views-compact-mobile.png', fullPage: true});
  expect(errors).toEqual([]);
});

// A choice made before the person's settings arrive is saved on top of them, not refused.
test('a view chosen while the settings still load is kept', async ({page, request}) => {
  const issued = await (await request.post(`${url}/api/v1/credentials`, {headers, data: {request_id: crypto.randomUUID(), admit_before: new Date(Date.now() + 30000).toISOString(), principal: 'early-views', scopes: ['read']}})).json();
  const own = {Authorization: 'Bearer ' + issued.token};
  let release = () => {};
  const held = new Promise<void>(done => { release = done; });
  await page.route('**/api/v1/ui/settings', async route => { if (route.request().method() === 'GET') await held; await route.continue(); });
  await signIn(page, issued.token);
  const choice = (name: string) => page.getByRole('group', {name: 'Layout', exact: true}).getByRole('button', {name, exact: true});
  await choice('List').click();
  await expect(choice('List')).toHaveAttribute('aria-pressed', 'true');
  expect((await (await request.get(`${url}/api/v1/ui/settings`, {headers: own})).json()).revision).toBe(0);
  release();
  await expect.poll(async () => (await (await request.get(`${url}/api/v1/ui/settings`, {headers: own})).json()).settings.layouts.devices).toBe('list');
  await expect(choice('List')).toHaveAttribute('aria-pressed', 'true');
  await expect(page.getByRole('table', {name: 'Devices', exact: true})).toBeVisible();
  await expect(page.getByText('Your settings are not loaded, so this change applies to this page only.', {exact: true})).toHaveCount(0);
});

test('the menu groups views, device cards are compact and the footer names the build', async ({page}) => {
  test.setTimeout(90000);
  const errors: string[] = []; page.on('pageerror', e => errors.push(e.message));
  await page.setViewportSize({width: 1280, height: 900});
  await signIn(page);
  const menu = page.getByRole('navigation', {name: 'Main navigation'});
  // Host stack is listed in builds with the host stack for credentials that may change the configuration.
  await expect(menu.getByRole('button')).toHaveText(['Devices', 'Networks', 'Host stack', 'Groups & scenes', 'Supported devices', 'Diagnostics', 'Configuration', 'User settings']);
  await expect(page.getByText('1 of 2 Zigbee networks running', {exact: true})).toBeVisible();

  // A compact card: name, manufacturer and model, state, main readings or switch, battery, last seen.
  const card = (name: string) => page.locator('article.device').filter({has: page.getByRole('button', {name, exact: true})});
  const sensor = card('Emulated temperature'), plug = card('Emulated switch');
  await expect(sensor.getByLabel('temperature reading for Emulated temperature', {exact: true})).toContainText('°C');
  await expect(sensor.getByLabel('battery reading for Emulated temperature', {exact: true})).toHaveText(/^Battery: (45 %|Waiting for a report)$/);
  await expect(sensor.getByText(/^Last seen /)).toBeVisible();
  await expect(sensor.locator('.badge').first()).toHaveText('online');
  await expect(plug.getByRole('button', {name: /^Turn Emulated switch o(n|ff)$/}).first()).toBeVisible();
  await expect(plug.getByLabel('battery reading for Emulated switch', {exact: true})).toHaveText(/^Battery: (90 %|Waiting for a report)$/);
  await expect(card('Emulated switch 3').getByText(/^Battery/)).toHaveCount(0);
  // Details stay on the device page.
  for (const name of ['Re-interview', 'Read current state', 'Identify']) await expect(page.locator('article.device').getByRole('button', {name, exact: true})).toHaveCount(0);
  for (const item of ['Emulated switch', 'Emulated temperature', 'Emulated switch 3']) expect((await card(item).boundingBox())!.height).toBeLessThan(260);
  await page.screenshot({path: 'test-results/layout-devices.png', fullPage: true});
  await page.setViewportSize({width: 390, height: 844});
  expect(await fits(page)).toBe(true);
  await page.screenshot({path: 'test-results/layout-devices-mobile.png', fullPage: true});
  await page.setViewportSize({width: 1280, height: 900});
  await sensor.getByRole('button', {name: 'Details and settings for Emulated temperature', exact: true}).click();
  await expect(page.getByRole('heading', {level: 1, name: 'Emulated temperature', exact: true})).toBeVisible();
  // The device page has its own views; re-interview is under Maintenance.
  const deviceViews = page.getByRole('group', {name: 'Views of Emulated temperature'});
  await expect(deviceViews.getByRole('button')).toHaveText(['Overview', 'Settings', 'Maintenance', 'Advanced', 'Device support']);
  await deviceViews.getByRole('button', {name: 'Maintenance', exact: true}).click();
  await expect(page.getByRole('region', {name: 'Device interview'}).getByRole('button', {name: 'Re-interview', exact: true})).toBeVisible();
  await expect(page.getByRole('group', {name: 'Views in Devices'})).toHaveCount(0);
  await page.getByRole('button', {name: '← All devices', exact: true}).click();

  // Batteries, devices that left and removed devices are views inside Devices.
  const views = page.getByRole('group', {name: 'Views in Devices'});
  await expect(views.getByRole('button')).toHaveText(['All devices', 'Batteries', /^Left the network/, /^Interview failed/, 'Removed devices']);
  await views.getByRole('button', {name: 'Batteries', exact: true}).click();
  await expect(page.getByRole('region', {name: 'Batteries'})).toBeVisible();
  await expect(page.getByRole('heading', {level: 1})).toHaveText('Devices');
  await expect(page.locator('header .eyebrow')).toHaveText('Gateway / Devices / Batteries');
  await expect(menu.getByRole('button', {name: 'Devices', exact: true})).toHaveAttribute('aria-current', 'page');
  await expect(views.getByRole('button', {name: 'Batteries', exact: true})).toHaveAttribute('aria-current', 'page');
  await page.screenshot({path: 'test-results/layout-batteries.png', fullPage: true});
  await views.getByRole('button', {name: 'Removed devices', exact: true}).click();
  await expect(page.getByText('No removed devices.', {exact: true})).toBeVisible();
  await views.getByRole('button', {name: 'All devices', exact: true}).click();
  await expect(card('Emulated switch')).toBeVisible();

  // Profiles is a view inside Supported devices.
  await menu.getByRole('button', {name: 'Supported devices', exact: true}).click();
  const supported = page.getByRole('group', {name: 'Views in Supported devices'});
  await expect(supported.getByRole('button')).toHaveText(['Device models', 'Profiles']);
  await expect(page.getByRole('heading', {name: 'Supported devices', exact: true})).toHaveCount(1);
  await supported.getByRole('button', {name: 'Profiles', exact: true}).click();
  await expect(page.getByRole('heading', {name: 'Active interpretation profiles', exact: true})).toBeVisible();
  await expect(page.locator('header .eyebrow')).toHaveText('Gateway / Supported devices / Profiles');

  // No device limit on Diagnostics; Scenes asks for the Zigbee network.
  await menu.getByRole('button', {name: 'Diagnostics', exact: true}).click();
  await expect(page.getByRole('region', {name: 'Application'}).getByText('Paired devices', {exact: true})).toBeVisible();
  await expect(page.getByText(/^Limit /)).toHaveCount(0);
  // The runtime summary, the live feed, the operation outcomes, the logs and the traffic statistics are views inside Diagnostics.
  const diagnostics = page.getByRole('group', {name: 'Views in Diagnostics'});
  await expect(diagnostics.getByRole('button')).toHaveText(['Runtime', 'Live feed', 'Operations', 'Logs', 'Traffic']);
  await expect(diagnostics.getByRole('button', {name: 'Runtime', exact: true})).toHaveAttribute('aria-current', 'page');
  await expect(page.locator('header .eyebrow')).toHaveText('Gateway / Diagnostics');
  await diagnostics.getByRole('button', {name: 'Logs', exact: true}).click();
  await expect(page.locator('header .eyebrow')).toHaveText('Gateway / Diagnostics / Logs');
  await expect(page.getByRole('heading', {level: 1})).toHaveText('Diagnostics');
  await expect(menu.getByRole('button', {name: 'Diagnostics', exact: true})).toHaveAttribute('aria-current', 'page');
  await diagnostics.getByRole('button', {name: 'Live feed', exact: true}).click();
  await expect(page.locator('header .eyebrow')).toHaveText('Gateway / Diagnostics / Live feed');
  await expect(page).toHaveURL(/#\/diagnostics\/live$/);
  await diagnostics.getByRole('button', {name: 'Operations', exact: true}).click();
  await expect(page.locator('header .eyebrow')).toHaveText('Gateway / Diagnostics / Operations');
  await expect(page.getByRole('heading', {level: 1})).toHaveText('Diagnostics');
  await expect(page).toHaveURL(/#\/diagnostics\/operations$/);
  // Earlier addresses of these views still open them.
  for (const [address, view] of [['operations', 'Operations'], ['activity/operations', 'Operations'], ['activity', 'Live feed']]) {
    await page.goto(`${url}/#/${address}`);
    await expect(page.locator('header .eyebrow')).toHaveText(`Gateway / Diagnostics / ${view}`);
  }
  // Groups, scenes and bindings (direct control) are views inside Groups & scenes; earlier
  // addresses still open them. Scenes asks for the Zigbee network.
  await menu.getByRole('button', {name: 'Groups & scenes', exact: true}).click();
  const together = page.getByRole('group', {name: 'Views in Groups & scenes'});
  await expect(together.getByRole('button')).toHaveText(['Groups', 'Scenes', 'Direct control']);
  await expect(together.getByRole('button', {name: 'Groups', exact: true})).toHaveAttribute('aria-current', 'page');
  await expect(page.locator('header .eyebrow')).toHaveText('Gateway / Groups & scenes');
  await together.getByRole('button', {name: 'Direct control', exact: true}).click();
  await expect(page.locator('header .eyebrow')).toHaveText('Gateway / Groups & scenes / Direct control');
  await expect(page).toHaveURL(/#\/groups\/direct-control$/);
  for (const [address, view] of [['bindings', 'Direct control'], ['scenes', 'Scenes']]) {
    await page.goto(`${url}/#/${address}`);
    await expect(page.locator('header .eyebrow')).toHaveText(`Gateway / Groups & scenes / ${view}`);
  }
  await expect(page.getByRole('heading', {level: 1})).toHaveText('Groups & scenes');
  await expect(menu.getByRole('button', {name: 'Groups & scenes', exact: true})).toHaveAttribute('aria-current', 'page');
  await expect(page.getByLabel('Zigbee network', {exact: true})).toBeVisible();
  // The gateway settings and the connectors are views inside Configuration; the earlier address still opens Connectors.
  await menu.getByRole('button', {name: 'Configuration', exact: true}).click();
  const configuration = page.getByRole('group', {name: 'Views in Configuration'});
  await expect(configuration.getByRole('button')).toHaveText(['Gateway', 'Connectors']);
  await expect(page.locator('header .eyebrow')).toHaveText('Gateway / Configuration');
  await configuration.getByRole('button', {name: 'Connectors', exact: true}).click();
  await expect(page.locator('header .eyebrow')).toHaveText('Gateway / Configuration / Connectors');
  await expect(page).toHaveURL(/#\/configuration\/connectors$/);
  await page.goto(`${url}/#/connectors`);
  await expect(page.locator('header .eyebrow')).toHaveText('Gateway / Configuration / Connectors');

  // The footer names the daemon version, its build when known, and the API version.
  const info = await (await fetch(`${url}/api/v1/info`, {headers})).json();
  const footer = page.locator('footer');
  await expect(footer).toContainText(`Version ${info.version}`);
  await expect(footer).toContainText('API v1');
  if (info.build?.source_commit) await expect(footer).toContainText(`Build ${String(info.build.source_commit).slice(0, 12)}`);
  else if (info.build?.profile === 'debug') await expect(footer).toContainText('Development build');
  // A Windows program build also reports when it was built, in UTC as in its file name.
  await page.route('**/api/v1/info', async route => {
    const response = await route.fetch(), json = await response.json();
    await route.fulfill({response, json: {...json, build: {...json.build, source_commit: 'c5a58fa6d1e2f3a4b5c6d7e8f9a0b1c2d3e4f5a6', built_at: '2026-10-07T11:42:00Z'}}});
  });
  await page.reload();
  await expect(footer).toContainText('Build c5a58fa6d1e2');
  await expect(footer.locator('time')).toHaveText('2026-10-07 11:42 UTC');
  await expect(footer.locator('time')).toHaveAttribute('datetime', '2026-10-07T11:42:00Z');
  await page.unroute('**/api/v1/info');
  await menu.getByRole('button', {name: 'User settings', exact: true}).click();
  await expect(page.getByRole('heading', {level: 1, name: 'User settings', exact: true})).toBeVisible();
  await page.screenshot({path: 'test-results/layout-user-settings.png', fullPage: true});
  expect(errors).toEqual([]);
});

test('network cards group their buttons, keep rows apart and lead with creation for a new network', async ({page}) => {
  test.setTimeout(90000);
  const errors: string[] = []; page.on('pageerror', e => errors.push(e.message));
  await page.setViewportSize({width: 1440, height: 1000});
  await signIn(page);
  await page.getByRole('button', {name: 'Networks', exact: true}).click();
  const running = page.getByRole('article', {name: 'Home', exact: true}), fresh = page.getByRole('article', {name: 'Attic', exact: true});
  for (const group of ['Run', 'Pairing', 'Tools', 'Manage']) await expect(running.getByRole('group', {name: group, exact: true})).toBeVisible();
  const open = running.getByRole('group', {name: 'Open pairing', exact: true});
  await expect(open).toHaveText('Open pairing1m2m4m');
  await expect(open.getByRole('button')).toHaveText(['1m', '2m', '4m']);
  for (const minutes of ['1 minute', '2 minutes', '4 minutes']) await expect(open.getByRole('button', {name: `Open pairing for ${minutes}`, exact: true})).toHaveClass(/primary/);
  // Stacked rows and the accordion above them keep visible space between them.
  const gaps = await running.evaluate(card => {
    const boxes = [card.querySelector('details')!, ...card.querySelectorAll('.action-row')].map(item => item.getBoundingClientRect());
    return boxes.slice(1).map((box, index) => box.top - boxes[index].bottom);
  });
  for (const gap of gaps) expect(gap).toBeGreaterThanOrEqual(8);

  // Accordions share a bordered, chevron style that turns when opened.
  const summary = running.getByText('Coordinator capabilities', {exact: true});
  const look = () => summary.evaluate(item => ({border: getComputedStyle(item.parentElement!).borderTopWidth, chevron: getComputedStyle(item, '::before').transform}));
  const closed = await look();
  expect(parseFloat(closed.border)).toBeGreaterThanOrEqual(1);
  await summary.click();
  await expect(running.getByText('Network creation', {exact: true})).toBeVisible();
  // The chevron turns over a short transition.
  await expect.poll(async () => (await look()).chevron).not.toBe(closed.chevron);
  await page.screenshot({path: 'test-results/layout-networks.png', fullPage: true});

  // A network that was never created leads with Create network and hides what cannot work yet.
  await expect(fresh.getByRole('note')).toHaveText('This network has not been created yet. Create it on its coordinator, or restore a backup. Start only takes over a network the coordinator already holds.');
  await expect(fresh.getByRole('button', {name: 'Create network', exact: true})).toHaveClass(/primary/);
  for (const name of ['Check network health', 'View network map', 'Open pairing for 1 minute', 'Restart network', 'Check all devices for updates'])
    await expect(fresh.getByRole('button', {name, exact: true})).toHaveCount(0);
  await expect(fresh.getByRole('button', {name: 'Edit network', exact: true})).toBeVisible();
  await fresh.screenshot({path: 'test-results/layout-network-new.png'});
  // Starting it says plainly that it has to be created first.
  await fresh.getByRole('button', {name: 'Start network', exact: true}).click();
  await expect(fresh.getByRole('alert')).toContainText('The coordinator holds no network to use. Create the network first, or restore a backup.', {timeout: 30000});
  // The gateway's own wording stays behind Technical details, on the card only.
  await expect(fresh.getByRole('alert').getByText('Technical details', {exact: true})).toBeVisible();
  await expect(page.locator('.feedback')).not.toContainText('coordinator session');
  // A start attempt in progress is not an unfinished creation.
  await expect(fresh.getByRole('button', {name: 'Create network', exact: true})).toBeVisible();
  await fresh.screenshot({path: 'test-results/layout-network-new-start.png'});
  const stop = fresh.getByRole('button', {name: 'Stop network', exact: true});
  if (await stop.count() && await stop.isEnabled()) await stop.click();

  // A label sits above its field with space between them.
  await running.getByRole('button', {name: 'Edit network', exact: true}).click();
  // The label wraps its select, so its accessible name also carries the chosen option.
  const level = page.locator('label', {hasText: 'Network log level'}).locator('select');
  const spacing = await level.evaluate(select => {
    const label = select.closest('label')!, text = document.createRange();
    text.selectNodeContents(label.firstChild!);
    return select.getBoundingClientRect().top - text.getBoundingClientRect().bottom;
  });
  expect(spacing).toBeGreaterThanOrEqual(4);
  await level.scrollIntoViewIfNeeded();
  await page.screenshot({path: 'test-results/layout-network-editor.png'});
  await page.getByRole('button', {name: 'Close editor', exact: true}).click();

  await page.setViewportSize({width: 390, height: 844});
  expect(await fits(page)).toBe(true);
  await page.screenshot({path: 'test-results/layout-networks-mobile.png', fullPage: true});
  expect(errors).toEqual([]);
});

test('the active menu item keeps all four borders in High contrast', async ({page}) => {
  await page.setViewportSize({width: 1280, height: 900});
  await signIn(page);
  await page.getByRole('button', {name: 'User settings', exact: true}).click();
  const appearance = page.getByRole('region', {name: 'Appearance'});
  for (const theme of ['Dark', 'Light']) {
    await appearance.getByRole('radio', {name: theme}).check();
    await appearance.getByLabel('Style').selectOption('contrast');
    await expect(page.locator('html')).toHaveAttribute('data-style', 'contrast');
    await page.getByRole('button', {name: 'Configuration', exact: true}).click();
    const active = page.getByRole('navigation').getByRole('button', {name: 'Configuration', exact: true});
    await expect(active).toHaveAttribute('aria-current', 'page');
    // The indicator is drawn inside the button, so the scrolling menu cannot clip its sides.
    expect(await active.evaluate(button => getComputedStyle(button).boxShadow)).toMatch(/inset/);
    await page.getByRole('navigation').screenshot({path: `test-results/layout-contrast-menu-${theme.toLowerCase()}.png`});
    await page.getByRole('button', {name: 'User settings', exact: true}).click();
  }
});
