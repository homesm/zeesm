import {test, expect, type Page} from '@playwright/test';
import {spawn, spawnSync, type ChildProcess} from 'node:child_process';
import {mkdtemp, writeFile, readFile, rm} from 'node:fs/promises';
import {createServer, type Server} from 'node:http';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {randomBytes} from 'node:crypto';
import {stopChildren} from './processes';

// The Activity view: live reports, button events, commands with their outcome and network
// status, filtered by type, network and device; pause and resume with replay or a marked gap;
// a bounded number of entries; a phone-sized screen and the German pack. The emulated remote
// sends 3,000 button presses, 50 a second; a switch reports only when commanded.
const children: ChildProcess[] = [], token = randomBytes(32).toString('hex'), url = 'http://127.0.0.1:18951';
const network = 'fdc49662-98a4-47ed-a3ed-8dbd045c3e2d', headers = {Authorization: `Bearer ${token}`};
let directory = '', source: Server;
test.beforeAll(async () => {
  test.setTimeout(60000);
  const generated = spawnSync(process.execPath, ['scripts/i18n.mjs', 'index'], {encoding: 'utf8'}); expect(generated.status, generated.stderr).toBe(0);
  source = createServer(async (request, response) => { const name = (request.url || '').replace(/^\/packs\//, ''); try { response.writeHead(200, {'content-type': 'application/json'}).end(await readFile(join('dist-languages', name))); } catch { response.writeHead(404).end(); } });
  await new Promise<void>(done => source.listen(19353, '127.0.0.1', done));
  directory = await mkdtemp(join(tmpdir(), 'zeesm-activity-ui-'));
  await writeFile(join(directory, 'token'), token, {mode: 0o600});
  await writeFile(join(directory, 'config.toml'), `schema_version=1\ndata_dir=${JSON.stringify(join(directory, 'data'))}\n[api]\nunix_socket=""\nlisten="127.0.0.1:18951"\ntoken_file=${JSON.stringify(join(directory, 'token'))}\n[ui]\nenabled=true\nassets_dir=${JSON.stringify(resolve('dist'))}\nlanguage_packs_url="http://127.0.0.1:19353/packs/"\n[[networks]]\nid="${network}"\nname="Activity network"\nbackend="emulator"\ntransport="tcp:127.0.0.1:19351"\nmode="attach"\n`);
  children.push(spawn('../target/debug/zeesm-emulator', ['--listen', '127.0.0.1:19351', '--network-id', network, '--devices', '3', '--button-events', '3000', '--button-interval-ms', '20'], {stdio: 'inherit'}));
  children.push(spawn('../target/debug/zeesm', ['serve', '--config', join(directory, 'config.toml')], {stdio: 'inherit'}));
  await expect.poll(async () => { try { return (await (await fetch(`${url}/api/v1/resources`, {headers})).json()).items?.length; } catch { return 0; } }, {timeout: 30000}).toBe(3);
  // The Activity view's own feed is the subject: this person's notifications are off.
  const stored = await (await fetch(`${url}/api/v1/ui/settings`, {headers})).json();
  const off = await fetch(`${url}/api/v1/ui/settings`, {method: 'PUT', headers: {...headers, 'content-type': 'application/json'}, body: JSON.stringify({expected_revision: stored.revision, settings: {...stored.settings, notifications: {...stored.settings.notifications, presentation: 'off'}}})});
  expect(off.status).toBe(200);
});
test.afterAll(async () => { await stopChildren(children); source?.close(); if (directory) await rm(directory, {recursive: true, force: true}); });

async function submit(target: {kind: string; id: string}, action: string, args: object) {
  const response = await fetch(`${url}/api/v1/operations`, {method: 'POST', headers: {...headers, 'content-type': 'application/json'}, body: JSON.stringify({request_id: crypto.randomUUID(), admit_before: new Date(Date.now() + 30000).toISOString(), target, action, arguments: args, timeout_ms: 5000})});
  expect(response.status).toBe(202);
  const id = (await response.json()).operation_id as string;
  await expect.poll(async () => (await (await fetch(`${url}/api/v1/operations/${id}`, {headers})).json()).status).toBe('succeeded');
  return id;
}
async function switchComponent() {
  const resources = (await (await fetch(`${url}/api/v1/resources`, {headers})).json()).items;
  const resource = resources.find((r: any) => r.profile_id === 'standard.on_off');
  return {name: resource.name as string, component: resource.components[0].id as string};
}
const fits = (page: Page) => page.evaluate(() => document.documentElement.scrollWidth <= innerWidth);

test('activity shows live reports, events, commands and network status with bounded, filtered, pausable rows', async ({page}) => {
  test.setTimeout(120000);
  const errors: string[] = []; page.on('pageerror', error => errors.push(error.message));
  const sent: any[] = [], received: any[] = [];
  page.on('websocket', socket => {
    socket.on('framesent', frame => sent.push(JSON.parse(String(frame.payload))));
    socket.on('framereceived', frame => { const value = JSON.parse(String(frame.payload)); if (value.method !== 'stream.change' || value.params.change.kind !== 'event') received.push(value); else received.push({method: 'event'}); if (received.length > 20000) received.shift(); });
  });
  // Transport fault injection: when set, the next resume sends a cursor of an earlier gateway
  // process, as after a restart. The gateway's reply is not altered.
  await page.addInitScript(() => {
    const send = WebSocket.prototype.send;
    WebSocket.prototype.send = function (data: any) {
      if ((window as any).staleResume && typeof data === 'string') {
        const value = JSON.parse(data);
        if (value.method === 'stream.subscribe' && value.params?.snapshot === false && value.params.after) {
          value.params.after.epoch = '00000000-0000-4000-8000-000000000000';
          (window as any).staleResume = false;
          return send.call(this, JSON.stringify(value));
        }
      }
      return send.call(this, data);
    };
  });
  await page.setViewportSize({width: 1280, height: 900});
  await page.goto(url); await page.getByRole('button', {name: 'Sign in with an API credential'}).click();
  await page.getByLabel('API credential', {exact: true}).fill(token); await page.getByRole('button', {name: 'Connect', exact: true}).click();
  await expect(page.getByRole('heading', {level: 1, name: 'Devices', exact: true})).toBeVisible();
  // The feed exists only on its own view.
  expect(sent.filter(message => message.method === 'stream.subscribe' && message.params.snapshot === false)).toEqual([]);
  await page.getByRole('navigation', {name: 'Main navigation'}).getByRole('button', {name: 'Diagnostics', exact: true}).click();
  await page.getByRole('group', {name: 'Views in Diagnostics'}).getByRole('button', {name: 'Live feed', exact: true}).click();
  await expect(page).toHaveURL(/#\/diagnostics\/live$/);
  const feed = page.getByRole('region', {name: 'Activity'}), rows = feed.getByRole('list', {name: 'Activity entries'}).getByRole('listitem');
  await expect.poll(() => sent.filter(message => message.method === 'stream.subscribe' && message.params.snapshot === false).length).toBe(1);
  const live = sent.find(message => message.params?.snapshot === false);
  expect(live.params.filter.kinds).toEqual(['event', 'network', 'operation', 'state']);
  expect(live.params.after).toBeUndefined();
  const reply = () => received.find(message => message.id === live.id);
  await expect.poll(() => reply()?.result?.mode).toBe('live');
  expect(received.some(message => message.method === 'stream.snapshot.begin' && message.params.subscription_id === reply().result.subscription_id)).toBe(false);
  // Button presses of the remote, newest first.
  await expect(rows.filter({hasText: /Event: on$/}).first()).toContainText('Emulated standard remote');
  // Bounded: once more than 500 presses arrived the view keeps 500, and renders only a window.
  await expect.poll(() => received.filter(message => message.method === 'event').length, {timeout: 30000}).toBeGreaterThan(520);
  await expect(feed.getByRole('status')).toHaveText('Live, newest first: 500 entries. Up to 500 are kept in this view.');
  expect(await rows.count()).toBeLessThanOrEqual(30);
  const ids = await rows.evaluateAll(nodes => nodes.map(node => node.getAttribute('data-activity-id')));
  expect(new Set(ids).size).toBe(ids.length);
  await page.screenshot({path: 'test-results/activity-live.png', fullPage: true});

  // One device: the switch. Its commands show their outcome and evidence; its reports follow.
  const target = await switchComponent();
  await feed.getByLabel('Device').selectOption({label: target.name});
  await expect(feed.getByText('Waiting for activity…', {exact: true})).toBeVisible();
  const first = await submit({kind: 'component', id: target.component}, 'switch.set', {on: true});
  const command = rows.filter({hasText: 'switch.set: succeeded'});
  await expect(command.first()).toContainText(target.name);
  await expect(command.first()).toContainText('Sent to coordinator');
  await expect(rows.filter({hasText: 'Turned on'}).first()).toContainText(target.name);
  await expect(rows.filter({hasText: 'Emulated standard remote'})).toHaveCount(0);
  const deviceFilter = sent.filter(message => message.params?.snapshot === false).at(-1);
  expect(deviceFilter.params.filter.resources).toHaveLength(1);
  await page.screenshot({path: 'test-results/activity-device.png', fullPage: true});

  // Pause: nothing new shows; resume replays what happened in between.
  // The feed's current subscription, and whether the page has released it.
  const current = () => received.find(message => message.id === sent.filter(request => request.params?.snapshot === false).at(-1).id)?.result?.subscription_id;
  const released = (sid: string) => sent.some(message => message.method === 'stream.unsubscribe' && message.params.subscription_id === sid);
  let sid = current();
  await feed.getByRole('button', {name: 'Pause', exact: true}).click();
  await expect(feed.getByRole('status')).toContainText('Paused.');
  await expect.poll(() => released(sid)).toBe(true);
  const paused = await rows.count();
  await submit({kind: 'component', id: target.component}, 'switch.set', {on: false});
  await expect(rows.filter({hasText: 'Turned off'})).toHaveCount(0);
  expect(await rows.count()).toBe(paused);
  await feed.getByRole('button', {name: 'Resume', exact: true}).click();
  await expect(rows.filter({hasText: 'Turned off'}).first()).toBeVisible();
  const resumed = sent.filter(message => message.params?.snapshot === false).at(-1);
  expect(resumed.params.after).toBeDefined();
  await expect.poll(() => received.find(message => message.id === resumed.id)?.result?.mode).toBe('replay');
  await expect(feed.locator('.activity-row.kind-gap')).toHaveCount(0);

  // A resume the gateway cannot replay, as after a restart, is marked as missing activity.
  sid = current();
  await feed.getByRole('button', {name: 'Pause', exact: true}).click();
  await expect.poll(() => released(sid)).toBe(true);
  await page.evaluate(() => { (window as any).staleResume = true; });
  const missed = await submit({kind: 'component', id: target.component}, 'switch.set', {on: true});
  await feed.getByRole('button', {name: 'Resume', exact: true}).click();
  const gap = feed.locator('.activity-row.kind-gap');
  await expect(gap).toHaveCount(1);
  await expect(gap).toContainText('Activity may be missing here');
  await expect(gap.locator('.badge')).toHaveText('Missing');
  const stale = sent.filter(message => message.params?.snapshot === false).at(-1);
  await expect.poll(() => received.find(message => message.id === stale.id)?.result?.mode).toBe('live');
  // The command sent while paused is not shown; later ones are, above the marker.
  await submit({kind: 'component', id: target.component}, 'switch.set', {on: false});
  await expect(rows.first()).toContainText(target.name);
  expect(missed).not.toBe(first);
  await page.screenshot({path: 'test-results/activity-gap.png', fullPage: true});

  // Type: network status only, all devices. A pairing window changes the network.
  await feed.getByLabel('Device').selectOption('');
  for (const kind of ['Reports', 'Events', 'Commands']) await feed.getByRole('checkbox', {name: kind, exact: true}).uncheck();
  await expect.poll(() => sent.filter(message => message.params?.snapshot === false).at(-1).params.filter.kinds).toEqual(['network']);
  await submit({kind: 'network', id: network}, 'network.permit_join', {seconds: 60});
  const status = rows.filter({hasText: 'Activity network'}).first();
  await expect(status).toContainText('Running');
  await expect(status.locator('.badge')).toHaveText('Network');
  await expect(rows.filter({hasText: 'switch.set'})).toHaveCount(0);
  await expect(rows.filter({hasText: 'Emulated standard remote'})).toHaveCount(0);
  await feed.getByRole('checkbox', {name: 'Network status', exact: true}).uncheck();
  await expect(feed.getByRole('status')).toHaveText('Choose at least one kind of activity.');
  await submit({kind: 'network', id: network}, 'network.permit_join', {seconds: 0});

  await page.setViewportSize({width: 390, height: 844});
  for (const kind of ['Reports', 'Events', 'Commands', 'Network status']) await feed.getByRole('checkbox', {name: kind, exact: true}).check();
  await expect(rows.first()).toBeVisible();
  expect(await fits(page)).toBe(true);
  await page.screenshot({path: 'test-results/activity-mobile.png', fullPage: true});
  await page.setViewportSize({width: 1280, height: 900});

  // Leaving the view releases the feed.
  sid = current();
  await page.getByRole('navigation', {name: 'Main navigation'}).getByRole('button', {name: 'Networks', exact: true}).click();
  await expect.poll(() => released(sid)).toBe(true);
  await expect(feed).toHaveCount(0);

  // German.
  const installed = await page.evaluate(async () => { const session = await (await fetch('/api/v1/session')).json(); return (await fetch('/api/v1/ui/languages/de', {method: 'PUT', headers: {'X-CSRF-Token': session.csrf_token}})).status; });
  expect(installed).toBe(200);
  await page.reload(); await page.getByLabel('Language', {exact: true}).selectOption('de');
  await page.getByRole('navigation').getByRole('button', {name: 'Diagnose', exact: true}).click();
  await page.getByRole('group', {name: 'Ansichten in Diagnose'}).getByRole('button', {name: 'Live-Verlauf', exact: true}).click();
  await expect(page.getByRole('heading', {level: 1, name: 'Diagnose', exact: true})).toBeVisible();
  await expect(page.getByRole('button', {name: 'Anhalten', exact: true})).toBeVisible();
  await expect(page.getByRole('checkbox', {name: 'Befehle', exact: true})).toBeChecked();
  await page.screenshot({path: 'test-results/activity-german.png', fullPage: true});
  expect(errors).toEqual([]);
});
