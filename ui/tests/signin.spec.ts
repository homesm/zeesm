import {test, expect as baseExpect, type Page} from '@playwright/test';
import {spawn, execFile, type ChildProcess} from 'node:child_process';
import {mkdtemp, writeFile, readFile, rm, mkdir, access} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {randomBytes} from 'node:crypto';
import {promisify} from 'node:util';
import {stopChildren} from './processes';

// Debug daemons derive passwords (600,000 PBKDF2 rounds) much more slowly than release builds.
const expect = baseExpect.configure({timeout: 20000});
test.describe.configure({timeout: 120000});
const children: ChildProcess[] = [], token = randomBytes(32).toString('hex'), url = 'http://127.0.0.1:18871';
const shots = resolve('test-results/signin-screens');
let dir = '', socket = '';
const codeFile = () => join(dir, 'data', 'setup-code');
const exists = (path: string) => access(path).then(() => true, () => false);
const shot = (page: Page, name: string) => page.screenshot({path: join(shots, `${name}.png`), fullPage: true});

test.beforeAll(async () => {
  dir = await mkdtemp(join(tmpdir(), 'zeesm-signin-ui-'));
  socket = join(dir, 'api.sock');
  await mkdir(shots, {recursive: true});
  await writeFile(join(dir, 'token'), token, {mode: 0o600});
  await writeFile(join(dir, 'config.toml'), `schema_version=1\ndata_dir=${JSON.stringify(join(dir, 'data'))}\n[device_setup]\nenabled=false\n[backup]\nautomatic_refresh=false\n[api]\nunix_socket=${JSON.stringify(socket)}\nadministrator_uid=${process.getuid!()}\nlisten="127.0.0.1:18871"\ntoken_file=${JSON.stringify(join(dir, 'token'))}\n[ui]\nenabled=true\nassets_dir=${JSON.stringify(resolve('dist'))}\n[[networks]]\nid="fdc49662-98a4-47ed-a3ed-8dbd045c3e2d"\nname="Living room network"\nbackend="emulator"\ntransport="tcp:127.0.0.1:19171"\nmode="attach"\n`);
  children.push(spawn('../target/debug/zeesm-emulator', ['--listen', '127.0.0.1:19171'], {stdio: 'inherit'}));
  children.push(spawn('../target/debug/zeesm', ['serve', '--config', join(dir, 'config.toml')], {stdio: 'inherit'}));
  for (let i = 0; i < 100; i++) {
    try {const response = await fetch(`${url}/api/v1/resources`, {headers: {Authorization: `Bearer ${token}`}}); if ((await response.json()).items?.length === 2) return;} catch {}
    await new Promise(r => setTimeout(r, 50));
  }
  throw Error('Sign-in UI fixture did not become ready');
});
test.afterAll(async () => { await stopChildren(children); if (dir) await rm(dir, {recursive: true, force: true}); });

test('first visit from the local network chooses a password, then sign-in, a settings change and code recovery', async ({page, browser}) => {
  await page.goto(url);
  await expect(page.getByRole('heading', {name: 'Set up your gateway'})).toBeVisible();
  // A local first visit needs no code; the code still exists for other cases.
  await expect(page.getByLabel('Setup code')).toHaveCount(0);
  await expect(page.getByLabel('API credential', {exact: true})).toHaveCount(0);
  await shot(page, '1-setup');
  const code = (await readFile(codeFile(), 'utf8')).trim();
  expect(code).toMatch(/^[A-Z2-9]{4}-[A-Z2-9]{4}-[A-Z2-9]{4}$/);

  await page.getByLabel('New password').fill('kitchen lights 42');
  await page.getByLabel('Confirm password').fill('kitchen lights 43');
  await page.getByRole('button', {name: 'Set password and sign in'}).click();
  await expect(page.getByRole('alert')).toHaveText('The passwords do not match.');
  await page.getByLabel('Open access without a password').check();
  await expect(page.getByRole('note')).toContainText('Anyone who can reach this gateway');
  await expect(page.getByLabel('New password')).toHaveCount(0);
  await shot(page, '2b-setup-open-access-choice');
  await page.getByLabel('Open access without a password').uncheck();
  await page.getByLabel('New password').fill('kitchen lights 42');
  await page.getByLabel('Confirm password').fill('kitchen lights 42');
  await page.getByRole('button', {name: 'Set password and sign in'}).click();
  await expect(page.getByRole('heading', {name: 'Devices', exact: true})).toBeVisible();
  expect(await exists(codeFile())).toBe(false);
  expect(await page.evaluate(() => JSON.stringify([localStorage, sessionStorage]))).not.toContain('kitchen');

  await page.getByRole('button', {name: 'Sign out'}).click();
  await expect(page.getByRole('heading', {name: 'Sign in to your gateway'})).toBeVisible();
  await page.getByLabel('Password', {exact: true}).fill('not my password');
  await page.getByRole('button', {name: 'Sign in', exact: true}).click();
  await expect(page.getByRole('alert')).toHaveText('The password is incorrect.');
  await shot(page, '3-password-wrong');
  await page.getByLabel('Password', {exact: true}).fill('kitchen lights 42');
  await page.getByRole('button', {name: 'Sign in', exact: true}).click();
  await expect(page.getByRole('heading', {name: 'Devices', exact: true})).toBeVisible();

  // A second browser signed in with the same password loses access after a change.
  const other = await browser.newContext(), second = await other.newPage();
  await second.goto(url);
  await second.getByLabel('Password', {exact: true}).fill('kitchen lights 42');
  await second.getByRole('button', {name: 'Sign in', exact: true}).click();
  await expect(second.getByRole('heading', {name: 'Devices', exact: true})).toBeVisible();

  await page.getByRole('button', {name: 'User settings', exact: true}).click();
  await expect(page.getByRole('heading', {name: 'Administrator password'})).toBeVisible();
  await expect(page.getByRole('heading', {name: 'Integrations'})).toBeVisible();
  await expect(page.getByRole('article', {name: 'Credential admin'})).toBeVisible();
  await shot(page, '4-settings');
  await page.getByLabel('Current password').fill('kitchen lights 42');
  await page.getByLabel('New password').fill('garden sensors 77');
  await page.getByLabel('Confirm password').fill('garden sensors 77');
  await page.getByRole('button', {name: 'Change password'}).click();
  await expect(page.getByRole('status').filter({hasText: 'Password changed.'})).toBeVisible();
  await shot(page, '5-settings-changed');
  // This browser keeps working with its replaced session.
  await page.getByRole('button', {name: 'Devices', exact: true}).click();
  await expect(page.getByRole('heading', {name: 'Devices', exact: true})).toBeVisible();
  await page.getByRole('button', {name: 'User settings', exact: true}).click();
  await expect(page.getByRole('article', {name: 'Credential admin'})).toBeVisible();

  // Its next request (or WebSocket recheck) finds the old session gone.
  await second.reload();
  await expect(second.getByRole('heading', {name: 'Sign in to your gateway'})).toBeVisible();

  // Lockout recovery: a local command prints a short-lived setup code.
  const {stdout} = await promisify(execFile)('../target/debug/zeesm', ['admin', '--socket', socket, 'setup-code']);
  const recovery = JSON.parse(stdout).setup_code;
  await second.getByRole('button', {name: 'I have a setup code'}).click();
  await expect(second.getByRole('heading', {name: 'Choose a new password'})).toBeVisible();
  await second.getByLabel('Setup code').fill('AAAA-AAAA-AAAA');
  await second.getByLabel('New password').fill('recovered passphrase');
  await second.getByLabel('Confirm password').fill('recovered passphrase');
  await second.getByRole('button', {name: 'Set password and sign in'}).click();
  await expect(second.getByRole('alert')).toHaveText('The setup code is invalid or has expired.');
  await shot(second, '6-recovery');
  await second.getByLabel('Setup code').fill(recovery);
  await second.getByLabel('New password').fill('recovered passphrase');
  await second.getByLabel('Confirm password').fill('recovered passphrase');
  await second.getByRole('button', {name: 'Set password and sign in'}).click();
  await expect(second.getByRole('heading', {name: 'Devices', exact: true})).toBeVisible();
  await other.close();

  // Scoped clients still sign in with an API credential.
  await page.reload();
  await expect(page.getByRole('heading', {name: 'Sign in to your gateway'})).toBeVisible();
  await page.getByRole('button', {name: 'Sign in with an API credential'}).click();
  await page.getByLabel('API credential', {exact: true}).fill(token);
  await page.getByRole('button', {name: 'Connect', exact: true}).click();
  // Sign-in reopens the view the address names, here the settings changed above.
  await expect(page.getByRole('heading', {name: 'User settings', exact: true})).toBeVisible();
  await page.getByRole('button', {name: 'Sign out'}).click();

  await page.setViewportSize({width: 390, height: 844});
  await expect(page.getByRole('heading', {name: 'Sign in to your gateway'})).toBeVisible();
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);
  await shot(page, '7-mobile-sign-in');
});

test('the administrator can switch to open access and back from Settings', async ({page, browser}) => {
  await page.goto(url);
  await page.getByLabel('Password', {exact: true}).fill('recovered passphrase');
  await page.getByRole('button', {name: 'Sign in', exact: true}).click();
  await page.getByRole('button', {name: 'User settings', exact: true}).click();
  await page.getByLabel('Turn off password sign-in').check();
  await page.getByLabel('Current password').fill('recovered passphrase');
  await expect(page.getByRole('note')).toContainText('Anyone who can reach this gateway');
  await shot(page, '8-settings-open-access-choice');
  await page.getByRole('button', {name: 'Turn on open access'}).click();
  await expect(page.getByRole('status').filter({hasText: 'Open access is on.'})).toBeVisible();
  await expect(page.getByRole('button', {name: 'Sign out'})).toHaveCount(0);

  // A new visitor goes straight in; there is no sign-in step to leave.
  const other = await browser.newContext(), visitor = await other.newPage();
  await visitor.goto(url);
  await expect(visitor.getByRole('heading', {name: 'Devices', exact: true})).toBeVisible();
  await expect(visitor.getByRole('button', {name: 'Sign out'})).toHaveCount(0);
  await visitor.getByRole('button', {name: 'User settings', exact: true}).click();
  await expect(visitor.getByText('Password sign-in is off. Anyone who can reach this gateway has full control.')).toBeVisible();
  await shot(visitor, '9-settings-open-access-on');
  await visitor.getByLabel('New password').fill('protected again 1');
  await visitor.getByLabel('Confirm password').fill('protected again 1');
  await visitor.getByRole('button', {name: 'Turn on password sign-in'}).click();
  await expect(visitor.getByRole('status').filter({hasText: 'Password sign-in is on.'})).toBeVisible();
  await expect(visitor.getByRole('button', {name: 'Sign out'})).toBeVisible();
  await other.close();

  // The first browser's open session ended with the change.
  await page.reload();
  await expect(page.getByRole('heading', {name: 'Sign in to your gateway'})).toBeVisible();
});
