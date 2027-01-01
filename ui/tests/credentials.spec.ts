import {test, expect} from '@playwright/test';
import {spawn, type ChildProcess} from 'node:child_process';
import {mkdtemp, writeFile, rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {randomBytes} from 'node:crypto';
import {stopChildren} from './processes';

const children: ChildProcess[] = [], token = randomBytes(32).toString('hex'), url = 'http://127.0.0.1:18809';
let dir = '';
test.beforeAll(async () => {
  dir = await mkdtemp(join(tmpdir(), 'zeesm-credentials-ui-'));
  await writeFile(join(dir, 'token'), token, {mode: 0o600});
  await writeFile(join(dir, 'config.toml'), `schema_version=1\ndata_dir=${JSON.stringify(join(dir, 'data'))}\n[api]\nunix_socket=""\nlisten="127.0.0.1:18809"\ntoken_file=${JSON.stringify(join(dir, 'token'))}\n[ui]\nenabled=true\nassets_dir=${JSON.stringify(resolve('dist'))}\n[[networks]]\nid="fdc49662-98a4-47ed-a3ed-8dbd045c3e2d"\nname="Credential test network"\nbackend="emulator"\ntransport="tcp:127.0.0.1:19099"\nmode="attach"\n`);
  children.push(spawn('../target/debug/zeesm-emulator', ['--listen', '127.0.0.1:19099'], {stdio: 'inherit'}));
  children.push(spawn('../target/debug/zeesm', ['serve', '--config', join(dir, 'config.toml')], {stdio: 'inherit'}));
  for (let i = 0; i < 100; i++) {
    try {const response = await fetch(`${url}/api/v1/resources`, {headers: {Authorization: `Bearer ${token}`}}); if ((await response.json()).items?.length === 2) return;} catch {}
    await new Promise(r => setTimeout(r, 50));
  }
  throw Error('Credential UI fixture did not become ready');
});
test.afterAll(async () => { await stopChildren(children); if (dir) await rm(dir, {recursive: true, force: true}); });

test('administrator issues rotates and revokes scoped credentials with secrets cleared on navigation', async ({page, request}) => {
  await page.goto(url);
  await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential', {exact: true}).fill(token);
  await page.getByRole('button', {name: 'Connect', exact: true}).click();
  await page.getByRole('button', {name: 'User settings', exact: true}).click();
  // The scopes a credential can hold; there is no separate confirmation scope.
  await expect(page.getByRole('group', {name: 'Permissions', exact: true}).locator('label')).toHaveText(['read', 'control', 'network.manage', 'profiles.manage', 'configuration.manage', 'backup.manage', 'diagnostics']);
  await page.getByLabel('Client name').fill('wall-display');
  await page.getByRole('button', {name: 'Create credential', exact: true}).click();
  const secret = page.getByLabel('New API credential', {exact: true});
  await expect(secret).toHaveValue(/^[0-9a-f]{64}$/);
  const first = await secret.inputValue();
  expect((await request.get(`${url}/api/v1/resources`, {headers: {Authorization: `Bearer ${first}`}})).status()).toBe(200);
  await page.getByRole('button', {name: 'I have saved it'}).click();
  await expect(secret).toHaveCount(0);
  const card = page.getByRole('article', {name: 'Credential wall-display', exact: true});
  await card.getByRole('button', {name: 'Rotate wall-display'}).click();
  await page.getByRole('button', {name: 'Confirm rotation'}).click();
  await expect(secret).toHaveValue(/^[0-9a-f]{64}$/);
  const second = await secret.inputValue(); expect(first).not.toBe(second);
  expect((await request.get(`${url}/api/v1/resources`, {headers: {Authorization: `Bearer ${first}`}})).status()).toBe(401);
  await page.getByRole('button', {name: 'Devices', exact: true}).click();
  await page.getByRole('button', {name: 'User settings', exact: true}).click();
  await expect(secret).toHaveCount(0);
  expect(await page.evaluate(() => JSON.stringify([localStorage, sessionStorage]))).not.toContain(second);
  await card.getByRole('button', {name: 'Revoke wall-display'}).click();
  await page.getByRole('button', {name: 'Confirm revocation'}).click();
  await expect(card.getByText('Revoked', {exact: true})).toBeVisible();
  expect((await request.get(`${url}/api/v1/resources`, {headers: {Authorization: `Bearer ${second}`}})).status()).toBe(401);
  await page.setViewportSize({width: 390, height: 844});
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);
});

test('rotation expires an open browser session and a scoped client cannot see credential administration', async ({page, request}) => {
  const issued = await (await request.post(`${url}/api/v1/credentials`, {headers: {Authorization: `Bearer ${token}`}, data: {request_id: crypto.randomUUID(), admit_before: new Date(Date.now() + 30000).toISOString(), principal: 'ui-reader', scopes: ['read']}})).json();
  await page.goto(url); await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential', {exact: true}).fill(issued.token);
  await page.getByRole('button', {name: 'Connect', exact: true}).click();
  await expect(page.getByRole('heading', {name: 'Devices', exact: true})).toBeVisible();
  // Settings holds this browser's appearance for everyone; credential administration stays admin-only.
  await page.getByRole('button', {name: 'User settings', exact: true}).click();
  await expect(page.getByRole('heading', {name: 'Appearance', exact: true})).toBeVisible();
  await expect(page.getByRole('heading', {name: 'Integrations', exact: true})).toHaveCount(0);
  await expect(page.getByRole('heading', {name: 'Administrator password', exact: true})).toHaveCount(0);
  expect((await request.post(`${url}/api/v1/credentials/ui-reader/rotate`, {headers: {Authorization: `Bearer ${token}`}, data: {request_id: crypto.randomUUID(), admit_before: new Date(Date.now() + 30000).toISOString(), expected_revision: '1'}})).status()).toBe(200);
  await expect(page.getByRole('heading', {name: 'Set up your gateway'})).toBeVisible();
  await expect(page.getByRole('alert')).toContainText('credential changed');
});
