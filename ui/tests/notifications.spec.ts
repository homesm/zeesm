import {test, expect, type Page} from '@playwright/test';
import {spawn, type ChildProcess} from 'node:child_process';
import {mkdtemp, writeFile, rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {randomBytes} from 'node:crypto';
import {stopChildren} from './processes';

// Live notifications and the person's saved settings. Forty emulated devices (twenty switches and
// twenty temperature sensors) report at a rate this test sets through the emulator's rate file;
// their reports repeat each switch's state and change each sensor's temperature every round. A
// switch is commanded through the API, as an automation would; the emulator drops the reply to
// the first toggle, so that command's outcome stays unknown.
const children: ChildProcess[] = [], token = randomBytes(32).toString('hex'), url = 'http://127.0.0.1:18967';
const network = 'fdc49662-98a4-47ed-a3ed-8dbd045c3e2d', headers = {Authorization: `Bearer ${token}`};
let directory = '', rate = '';
test.beforeAll(async () => {
  test.setTimeout(90000);
  directory = await mkdtemp(join(tmpdir(), 'zeesm-notifications-ui-'));
  rate = join(directory, 'rate');
  await writeFile(rate, '0');
  await writeFile(join(directory, 'token'), token, {mode: 0o600});
  await writeFile(join(directory, 'config.toml'), `schema_version=1\ndata_dir=${JSON.stringify(join(directory, 'data'))}\n[device_setup]\nenabled=false\n[api]\nunix_socket=""\nlisten="127.0.0.1:18967"\ntoken_file=${JSON.stringify(join(directory, 'token'))}\n[ui]\nenabled=true\nassets_dir=${JSON.stringify(resolve('dist'))}\n[[networks]]\nid="${network}"\nname="Notification network"\nbackend="emulator"\ntransport="tcp:127.0.0.1:19667"\nmode="attach"\n`);
  children.push(spawn('../target/debug/zeesm-emulator', ['--listen', '127.0.0.1:19667', '--network-id', network, '--devices', '40', '--rate-file', rate, '--drop-first-toggle-reply'], {stdio: 'inherit'}));
  children.push(spawn('../target/debug/zeesm', ['serve', '--config', join(directory, 'config.toml')], {stdio: 'inherit'}));
  await expect.poll(async () => { try { return (await (await fetch(`${url}/api/v1/resources?limit=100`, {headers})).json()).items?.length; } catch { return 0; } }, {timeout: 60000}).toBe(40);
});
test.afterAll(async () => { await stopChildren(children); if (directory) await rm(directory, {recursive: true, force: true}); });

async function submit(target: {kind: string; id: string}, action: string, args: object) {
  const response = await fetch(`${url}/api/v1/operations`, {method: 'POST', headers: {...headers, 'content-type': 'application/json'}, body: JSON.stringify({request_id: crypto.randomUUID(), admit_before: new Date(Date.now() + 30000).toISOString(), target, action, arguments: args, timeout_ms: 5000})});
  expect(response.status).toBe(202);
  const id = (await response.json()).operation_id as string;
  let status = 'queued';
  await expect.poll(async () => (status = (await (await fetch(`${url}/api/v1/operations/${id}`, {headers})).json()).status), {timeout: 15000}).not.toMatch(/^(queued|running)$/);
  return status;
}
async function theSwitch() {
  const resources = (await (await fetch(`${url}/api/v1/resources?limit=100`, {headers})).json()).items;
  const resource = resources.find((r: any) => r.profile_id === 'standard.on_off');
  return {id: resource.id as string, name: resource.name as string, component: resource.components[0].id as string};
}
async function signIn(page: Page) {
  await page.goto(url);
  await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential', {exact: true}).fill(token);
  await page.getByRole('button', {name: 'Connect', exact: true}).click();
  await expect(page.getByRole('heading', {name: 'Devices', exact: true})).toBeVisible();
}
async function presentation(page: Page, label: string) {
  await page.getByRole('button', {name: 'User settings', exact: true}).click();
  const section = page.getByRole('region', {name: 'Notifications'}).filter({has: page.getByRole('heading', {name: 'Notifications'})});
  await section.getByRole('radio', {name: label}).check();
  await expect(section.getByRole('radio', {name: label})).toBeChecked();
}
const lane = (page: Page) => page.locator('div.notification-lane');
const bell = (page: Page) => page.locator('button.notification-bell');

test('important changes slide in as cards, the rest light up and count on the bell, bursts fold into a summary, and the settings follow the person', async ({page, browser}) => {
  test.setTimeout(150000);
  const errors: string[] = []; page.on('pageerror', error => errors.push(error.message));
  const sent: any[] = [];
  page.on('websocket', socket => socket.on('framesent', frame => sent.push(JSON.parse(String(frame.payload)))));
  await signIn(page);
  const device = await theSwitch();

  // The default shows switches as cards. The page knows no earlier value for the switch, so its
  // first change only records the value; the next change is announced and the switch's row lights
  // up in the device list.
  await expect(bell(page)).toHaveAccessibleName('Notifications');
  await expect.poll(() => sent.some(m => m.method === 'stream.subscribe' && m.params.snapshot === false && m.params.filter.kinds.includes('state'))).toBe(true);
  await page.getByLabel('Search devices').fill(device.name);
  const row = page.locator(`[data-resource="${device.id}"]`).first();
  await expect(row).toBeVisible();
  expect(await submit({kind: 'component', id: device.component}, 'switch.set', {on: true})).toBe('succeeded');
  await expect(page.getByRole('button', {name: `Turn ${device.name} off`})).toBeVisible();
  const card = lane(page).locator('.notification-card').filter({hasText: device.name});
  await expect(card).toHaveCount(0);
  expect(await submit({kind: 'component', id: device.component}, 'switch.set', {on: false})).toBe('succeeded');
  await expect(card).toContainText('Switched off');
  await expect.poll(() => row.evaluate(element => element.getAnimations().length)).toBeGreaterThan(0);
  await page.screenshot({path: 'test-results/notifications-card.png'});
  // A card opens its device.
  await card.getByRole('button', {name: new RegExp(device.name)}).click();
  await expect(page.getByRole('heading', {level: 1})).toHaveText(device.name);
  await page.getByRole('button', {name: 'Devices', exact: true}).click();

  // Sensor readings are normal: they light up and count on the bell, but slide nothing in. The
  // switches' reports only repeat their state, so none of them is announced.
  await writeFile(rate, '20');
  await expect(bell(page)).toHaveAccessibleName(/^\d+ new notifications?$/, {timeout: 15000});
  await writeFile(rate, '0');
  const cards = await lane(page).locator('.notification-card').allTextContents();
  expect(cards.filter(text => /Temperature|Switched/.test(text) && !text.includes(device.name))).toEqual([]);
  await bell(page).click();
  const panel = page.getByRole('complementary', {name: 'Live notifications'});
  await expect(panel.locator('li').first()).toBeVisible();
  await expect(bell(page)).toHaveAccessibleName('Notifications');
  await page.waitForFunction(() => document.getAnimations().every(animation => animation.playState !== 'running'));
  await page.screenshot({path: 'test-results/notifications-panel.png'});
  await page.keyboard.press('Escape');
  await expect(panel).toHaveCount(0);

  // A command an automation gives whose outcome stays unknown is a card until dismissed.
  expect(await submit({kind: 'component', id: device.component}, 'switch.toggle', {})).toBe('unknown');
  const failure = lane(page).locator('.notification-card.danger').filter({hasText: device.name});
  await expect(failure).toContainText('Sent, but the device did not confirm it');
  await expect(failure).toHaveAttribute('role', 'alert');
  await failure.getByRole('button', {name: 'Dismiss'}).click();
  await expect(failure).toHaveCount(0);

  // Cards for every change: a burst from forty devices never shows more than four cards and
  // folds what does not fit into one summary. The page records the most cards it ever showed.
  await presentation(page, 'Cards for every change');
  await page.evaluate(() => {
    const record = window as unknown as {mostCards: number}; record.mostCards = 0;
    new MutationObserver(() => { record.mostCards = Math.max(record.mostCards, document.querySelectorAll('div.notification-lane .notification-card').length); }).observe(document.body, {childList: true, subtree: true});
  });
  await writeFile(rate, '200');
  await expect(lane(page).locator('.notification-card.summary')).toContainText(/\d+ more updates?/, {timeout: 20000});
  await expect.poll(() => page.evaluate(() => (window as unknown as {mostCards: number}).mostCards)).toBe(4);
  await page.screenshot({path: 'test-results/notifications-burst.png'});
  await writeFile(rate, '0');
  expect(await page.evaluate(() => (window as unknown as {mostCards: number}).mostCards)).toBe(4);

  // The choice is saved on the gateway for this credential and follows it to another browser.
  await expect.poll(async () => (await (await fetch(`${url}/api/v1/ui/settings`, {headers})).json()).settings.notifications.presentation).toBe('cards');
  const other = await browser.newContext(); const second = await other.newPage();
  await signIn(second); await second.getByRole('button', {name: 'User settings', exact: true}).click();
  await expect(second.getByRole('radio', {name: 'Cards for every change'})).toBeChecked();
  await other.close();

  // Off: the page stops following changes for notifications; the switch turned on and off shows no card.
  await presentation(page, 'Off');
  await expect(bell(page)).toHaveCount(0);
  await page.getByRole('button', {name: 'Devices', exact: true}).click();
  await page.getByLabel('Search devices').fill(device.name);
  for (const [on, shown] of [[true, 'off'], [false, 'on']] as const) {
    expect(await submit({kind: 'component', id: device.component}, 'switch.set', {on})).toBe('succeeded');
    await expect(page.getByRole('button', {name: `Turn ${device.name} ${shown}`})).toBeVisible();
  }
  await expect(lane(page)).toHaveCount(0);

  // The settings screen fits a phone.
  await presentation(page, 'Cards for important changes, highlights for the rest');
  await page.setViewportSize({width: 390, height: 844});
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);
  await page.screenshot({path: 'test-results/notifications-settings-mobile.png', fullPage: true});
  expect(errors).toEqual([]);
});
