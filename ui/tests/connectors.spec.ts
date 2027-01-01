import {test, expect} from '@playwright/test';
import {spawn, type ChildProcess} from 'node:child_process';
import {mkdtemp, writeFile, rm, readFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {randomBytes} from 'node:crypto';
import {stopChildren} from './processes';

const children: ChildProcess[] = [], token = randomBytes(32).toString('hex'), url = 'http://127.0.0.1:18850';
let dir = '';
test.beforeAll(async () => {
  dir = await mkdtemp(join(tmpdir(), 'zeesm-connectors-ui-'));
  await writeFile(join(dir, 'token'), token, {mode: 0o600});
  await writeFile(join(dir, 'config.toml'), `schema_version=1\ndata_dir=${JSON.stringify(join(dir, 'data'))}\n[api]\nunix_socket=""\nlisten="127.0.0.1:18850"\ntoken_file=${JSON.stringify(join(dir, 'token'))}\n[ui]\nenabled=true\nassets_dir=${JSON.stringify(resolve('dist'))}\n[mqtt]\nbroker="127.0.0.1:19151"\n[[networks]]\nid="7c0a7f43-2f55-4e4f-9d43-3f2b8a1c5e10"\nname="Connector test network"\nbackend="emulator"\ntransport="tcp:127.0.0.1:19150"\nmode="attach"\n`);
  children.push(spawn('../target/debug/zeesm-emulator', ['--listen', '127.0.0.1:19150', '--network-id', '7c0a7f43-2f55-4e4f-9d43-3f2b8a1c5e10'], {stdio: 'inherit'}));
  children.push(spawn('../target/debug/zeesm', ['serve', '--config', join(dir, 'config.toml')], {stdio: 'inherit'}));
  for (let i = 0; i < 100; i++) {
    try {const response = await fetch(`${url}/api/v1/resources`, {headers: {Authorization: `Bearer ${token}`}}); if ((await response.json()).items?.length === 2) return;} catch {}
    await new Promise(r => setTimeout(r, 50));
  }
  throw Error('Connectors UI fixture did not become ready');
});
test.afterAll(async () => {await stopChildren(children); if (dir) await rm(dir, {recursive: true, force: true});});

async function signIn(page: import('@playwright/test').Page, credential = token) {
  await page.goto(url); await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential', {exact: true}).fill(credential);
  await page.getByRole('button', {name: 'Connect', exact: true}).click();
  await expect(page.getByRole('heading', {name: 'Devices', exact: true})).toBeVisible();
}

test('connectors page shows live status and switches MQTT and MCP without a restart', async ({page}) => {
  const errors: string[] = []; page.on('pageerror', error => errors.push(error.message));
  const runtime: string[] = []; page.on('request', request => {if (new URL(request.url()).pathname === '/api/v1/runtime') runtime.push(request.url());});
  await signIn(page);
  const epoch = (await (await fetch(`${url}/api/v1/info`, {headers: {Authorization: `Bearer ${token}`}})).json()).epoch;
  await page.getByRole('button', {name: 'Configuration', exact: true}).click(); await page.getByRole('group', {name: 'Views in Configuration'}).getByRole('button', {name: 'Connectors', exact: true}).click();
  await expect(page.getByRole('heading', {name: 'Ways to connect to zeesm'})).toBeVisible({timeout: 15000});
  const card = (name: string) => page.getByRole('article', {name, exact: true});
  await expect(card('Native API')).toContainText('Live');
  await expect(card('Native API')).toContainText(/\d+ apps? connected/);
  await expect(card('Web interface')).toContainText('Live');await expect(card('Web interface').locator('.badge')).toHaveClass('badge status success');
  await expect(card('Web interface').getByRole('switch')).toHaveCount(0);
  await expect(card('Web interface')).toContainText('enabled = false under [ui]');
  await expect(card('MQTT')).toContainText('Off');
  await expect(card('Home Assistant ZHA')).toContainText(/Off|Not included in this build/);
  await page.screenshot({path: 'test-results/connectors-ready.png', fullPage: true});

  // Status is read on open and on request, never polled.
  const opened = runtime.length; await page.waitForTimeout(1500); expect(runtime.length).toBe(opened);
  await page.getByRole('button', {name: 'Refresh status'}).click();
  await expect.poll(() => runtime.length).toBe(opened + 1);

  // No broker listens on the configured port, so MQTT reports that it is still connecting.
  await card('MQTT').getByRole('switch', {name: 'Use MQTT'}).check();
  await expect(page.getByText('Saved. The change is already in effect; no restart was needed.')).toBeVisible();
  await page.getByRole('button', {name: 'Refresh status'}).click();
  await expect(card('MQTT')).toContainText('Connecting to broker');await expect(card('MQTT').locator('.connector-status .badge')).toHaveClass('badge status warning');
  await expect(card('MQTT')).toContainText('0 of 1 Zigbee networks connected');
  await page.screenshot({path: 'test-results/connectors-mqtt-connecting.png', fullPage: true});
  expect(await readFile(join(dir, 'config.toml'), 'utf8')).toMatch(/\[mqtt\][^[]*enabled = true/);

  // Home Assistant prefix, retained state and device removal: removal is allowed by default.
  await expect(card('MQTT')).toContainText('Device removal over MQTTAllowed');
  await expect(card('MQTT')).toContainText('Health reportsOff');
  await card('MQTT').getByRole('button', {name: 'Change settings'}).click();
  const health = card('MQTT').getByLabel('Health report interval in minutes (0 = off)');
  await expect(health).toHaveValue('0');
  const prefix = card('MQTT').getByLabel('Home Assistant discovery prefix');
  await expect(prefix).toHaveValue('homeassistant');
  const removal = card('MQTT').getByRole('checkbox', {name: 'Allow removing devices over MQTT'});
  await expect(removal).toBeChecked();
  await expect(card('MQTT').getByRole('checkbox', {name: "Keep each device's last state on the broker"})).not.toBeChecked();
  await expect(card('MQTT')).toContainText('can remove devices, as with Zigbee2MQTT');
  await page.screenshot({path: 'test-results/connectors-mqtt-settings.png', fullPage: true});
  // A prefix outside the topic alphabet is refused by the gateway, with its reason.
  await prefix.fill('home assistant');
  await card('MQTT').getByRole('button', {name: 'Save changes'}).click();
  await expect(page.getByText('Settings need changes')).toBeVisible();
  await expect(page.getByText('MQTT discovery prefix must be 1 to 64 letters, digits, underscores or hyphens')).toBeVisible();
  await page.screenshot({path: 'test-results/connectors-mqtt-prefix-refused.png', fullPage: true});
  await prefix.fill('ha_test');
  await card('MQTT').getByRole('checkbox', {name: "Keep each device's last state on the broker"}).check();
  await removal.uncheck();
  await health.fill('15');
  await card('MQTT').getByRole('button', {name: 'Save changes'}).click();
  await expect(page.getByText('Saved. The change is already in effect; no restart was needed.')).toBeVisible();
  await expect(card('MQTT')).toContainText('Device removal over MQTTNot allowed');
  await expect(card('MQTT')).toContainText('Health reports15 min');
  const mqttSaved = await readFile(join(dir, 'config.toml'), 'utf8');
  expect(mqttSaved).toContain('discovery_prefix = "ha_test"');
  expect(mqttSaved).toContain('retain_state = true');
  expect(mqttSaved).toContain('destructive_requests = false');
  expect(mqttSaved).toContain('health_interval_minutes = 15');
  await page.screenshot({path: 'test-results/connectors-mqtt-saved.png', fullPage: true});

  // Per-network sharing: MQTT can skip this network; a switched-off connector cannot be chosen.
  const sharing = page.getByRole('region', {name: 'Sharing per Zigbee network'});
  const network = sharing.getByRole('group', {name: 'Connector test network'});
  await expect(network.getByRole('checkbox', {name: /AI assistants \(MCP\)/})).toBeDisabled();
  await expect(network).toContainText('switched off above');
  await network.getByRole('checkbox', {name: 'MQTT', exact: true}).uncheck();
  await sharing.getByRole('button', {name: 'Save sharing'}).click();
  await expect(card('MQTT')).toContainText('No Zigbee network to publish');
  expect(await readFile(join(dir, 'config.toml'), 'utf8')).toContain('excluded_networks = ["7c0a7f43-2f55-4e4f-9d43-3f2b8a1c5e10"]');
  await network.getByRole('button', {name: 'Share with all'}).click();
  await network.getByLabel('MQTT topic prefix').fill('home/zigbee');
  await page.screenshot({path: 'test-results/connectors-sharing.png', fullPage: true});
  await sharing.getByRole('button', {name: 'Save sharing'}).click();
  await expect(card('MQTT')).toContainText('Connecting to broker');
  const saved = await readFile(join(dir, 'config.toml'), 'utf8');
  expect(saved).toContain('"home/zigbee"'); expect(saved).not.toContain('excluded_networks');

  // MCP needs an identity provider and users; the page opens its settings and explains.
  await card('AI assistants (MCP)').getByRole('switch', {name: 'Use MCP'}).check();
  await expect(page.getByText('Settings need changes')).toBeVisible();
  await expect(page.getByText('To turn on AI assistants, fill in the public address')).toBeVisible();
  await page.screenshot({path: 'test-results/connectors-mcp-needs-settings.png', fullPage: true});
  const mcp = card('AI assistants (MCP)');
  await mcp.getByLabel('Public address of this gateway, ending in /mcp').fill('http://127.0.0.1:18850/mcp');
  await mcp.getByLabel('Identity provider (issuer)').fill('http://127.0.0.1:19152/');
  await mcp.getByLabel('Identity provider keys (JWKS address)').fill('http://127.0.0.1:19152/jwks');
  await mcp.getByRole('button', {name: 'Add user'}).click();
  await mcp.getByLabel('User ID from the identity provider').fill('assistant-user');
  await mcp.getByLabel('Access').selectOption('control');
  await mcp.getByRole('button', {name: 'Save changes'}).click();
  await expect(page.getByText('Saved. The change is already in effect; no restart was needed.')).toBeVisible();
  await expect(mcp).toContainText('Live');
  expect((await fetch(`${url}/.well-known/oauth-protected-resource/mcp`)).status).toBe(200);

  // Switching both off removes the MCP endpoint and the broker session right away.
  await mcp.getByRole('switch', {name: 'Use MCP'}).uncheck();
  await expect(mcp).toContainText('Off');
  await card('MQTT').getByRole('switch', {name: 'Use MQTT'}).uncheck();
  await expect(card('MQTT')).toContainText('Off');
  expect((await fetch(`${url}/.well-known/oauth-protected-resource/mcp`)).status).toBe(404);
  // Aborted broker sessions release their count as the runtime drops them.
  await expect.poll(async () => (await (await fetch(`${url}/api/v1/runtime`, {headers: {Authorization: `Bearer ${token}`}})).json()).connector_status.mqtt.sessions, {timeout: 5000}).toBe(0);
  expect((await (await fetch(`${url}/api/v1/info`, {headers: {Authorization: `Bearer ${token}`}})).json()).epoch).toBe(epoch);
  // Settings stay in place while a connector is off.
  await expect(mcp).toContainText('http://127.0.0.1:18850/mcp');
  await page.screenshot({path: 'test-results/connectors-off.png', fullPage: true});

  await page.setViewportSize({width: 390, height: 844});
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);
  await page.screenshot({path: 'test-results/connectors-mobile.png', fullPage: true});
  expect(errors).toEqual([]);
});

test('connectors page is hidden from a principal without configuration authority', async ({page, request}) => {
  const issued = await (await request.post(`${url}/api/v1/credentials`, {headers: {Authorization: `Bearer ${token}`}, data: {request_id: crypto.randomUUID(), admit_before: new Date(Date.now() + 30000).toISOString(), principal: 'connectors-reader', scopes: ['read', 'control']}})).json();
  await signIn(page, issued.token);
  await expect(page.getByRole('button', {name: 'Connectors', exact: true})).toHaveCount(0);
  const denied = await request.post(`${url}/api/v1/operations`, {headers: {Authorization: `Bearer ${issued.token}`}, data: {request_id: crypto.randomUUID(), admit_before: new Date(Date.now() + 30000).toISOString(), target: {kind: 'service', id: 'daemon'}, action: 'configuration.connectors.set', arguments: {settings: {mqtt: {enabled: true}, mcp: {}, zha: {}}}, timeout_ms: 30000, expected_revision: '1'}});
  expect(denied.status()).toBe(403);
});
