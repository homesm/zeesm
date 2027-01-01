import {test, expect, type Page} from '@playwright/test';
import {spawn, ChildProcess} from 'node:child_process';
import {mkdtemp, writeFile, appendFile, rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {randomBytes} from 'node:crypto';
import {DatabaseSync} from 'node:sqlite';

// The battery planner with seeded daily history: a low battery, two estimates, a device
// with too little history and one without a reading, then the empty and failure states.
test('battery planner lists the soonest replacement first with plain estimates', async ({page, browser}) => {
  test.setTimeout(120000);
  const dir = await mkdtemp(join(tmpdir(), 'zeesm-batteries-ui-')), children: ChildProcess[] = [];
  const token = randomBytes(32).toString('hex'), viewerToken = randomBytes(32).toString('hex'), url = 'http://127.0.0.1:18891';
  const auth = {headers: {Authorization: `Bearer ${token}`}};
  const stop = async (child: ChildProcess) => new Promise<void>(done => { if (child.exitCode !== null) { done(); return; } child.once('exit', () => done()); child.kill('SIGTERM'); });
  const start = () => spawn('../target/debug/zeesm', ['serve', '--config', join(dir, 'config.toml')], {stdio: 'inherit'});
  const ready = async () => { for (let i = 0; i < 100; i++) { try { const r = await fetch(`${url}/api/v1/resources`, auth); if ((await r.json()).items?.length === 6) return; } catch {} await new Promise(r => setTimeout(r, 100)); } throw Error('daemon did not become ready'); };
  const login = async (p: Page, credential: string) => {
    await p.goto(url);
    await p.getByRole('button', {name: 'Sign in with an API credential'}).click();
    await p.getByLabel('API credential').fill(credential);
    await p.getByRole('button', {name: 'Connect', exact: true}).click();
    await p.getByRole('button', {name: 'Batteries', exact: true}).click();
  };
  try {
    await writeFile(join(dir, 'token'), token, {mode: 0o600});
    await writeFile(join(dir, 'config.toml'), `schema_version=1\ndata_dir=${JSON.stringify(join(dir, 'data'))}\n[api]\nunix_socket=""\nlisten="127.0.0.1:18891"\ntoken_file=${JSON.stringify(join(dir, 'token'))}\n[ui]\nenabled=true\nassets_dir=${JSON.stringify(resolve('dist'))}\n[[networks]]\nid="fdc49662-98a4-47ed-a3ed-8dbd045c3e2d"\nname="Home"\nbackend="emulator"\ntransport="tcp:127.0.0.1:19231"\nmode="attach"\n`);
    // Battery levels in half-percent units: 12 %, 40 %, 70 %, 95 % and no reading (255).
    children.push(spawn('../target/debug/zeesm-emulator', ['--listen', '127.0.0.1:19231', '--devices', '6', '--battery-levels', '24,80,140,190,255'], {stdio: 'inherit'}));
    children.push(start()); await ready();
    // The first request stores today's first readings as samples.
    const first = await (await fetch(`${url}/api/v1/batteries`, auth)).json();
    expect(first.items).toHaveLength(5);
    const resources = (await (await fetch(`${url}/api/v1/resources?limit=250`, auth)).json()).items;
    const id = (n: number) => resources.find((r: any) => r.external_ids.ieee === `0x00124b000000000${n}`).id as string;
    await stop(children.pop()!);
    // Seed earlier days: three weeks left at 40 %, four months left at 70 %, and only three
    // days for the 95 % battery. Days are UTC day numbers, levels half-percent units.
    const today = Math.floor(Date.now() / 86400000);
    const db = new DatabaseSync(join(dir, 'data', 'zeesm.sqlite'));
    const insert = db.prepare('INSERT INTO battery_samples(resource,day,level) VALUES(?,?,?)');
    const sample = (resource: string, day: number, level: number) => insert.run(Buffer.from(resource.replace(/-/g, ''), 'hex'), BigInt(day), BigInt(level));
    for (let k = 1; k <= 20; k++) sample(id(2), today - k, Math.round(2 * (40 + 30 * k / 21)));
    for (let k = 1; k <= 30; k++) sample(id(3), today - k, 140 + k);
    for (let k = 1; k <= 3; k++) sample(id(4), today - k, 190 + k);
    db.close();
    // A reader limited to the device without a battery sees the empty planner.
    await writeFile(join(dir, 'viewer-token'), viewerToken, {mode: 0o600});
    await appendFile(join(dir, 'config.toml'), `\n[[api.credentials]]\nprincipal="viewer"\ntoken_file=${JSON.stringify(join(dir, 'viewer-token'))}\nscopes=["read"]\nresources=["${id(6)}"]\n`);
    children.push(start()); await ready();

    const errors: string[] = []; page.on('pageerror', e => errors.push(e.message));
    await page.setViewportSize({width: 1280, height: 900});
    await login(page, token);
    const planner = page.getByRole('region', {name: 'Batteries'});
    const rows = planner.getByRole('listitem');
    await expect(rows).toHaveCount(5);
    await expect(planner.getByText('5 battery-powered devices', {exact: true})).toBeVisible();
    const expected = [['Emulated switch', 'Replace soon (12%)'], ['Emulated temperature', 'About 3 weeks left'], ['Emulated switch 3', 'About 4 months left'], ['Emulated temperature 4', 'Not enough history yet'], ['Emulated switch 5', 'No battery reading yet']];
    for (const [index, [name, wording]] of expected.entries()) {
      await expect(rows.nth(index).getByRole('button', {name, exact: true})).toBeVisible();
      await expect(rows.nth(index).getByText(wording, {exact: true})).toBeVisible();
      await expect(rows.nth(index).getByText(/^Last report /)).toBeVisible();
    }
    await expect(rows.nth(1).getByText('40%', {exact: true})).toBeVisible();
    await page.screenshot({path: 'test-results/batteries-planner.png', fullPage: true});
    await page.setViewportSize({width: 390, height: 844});
    expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);
    await page.screenshot({path: 'test-results/batteries-planner-mobile.png', fullPage: true});
    await page.setViewportSize({width: 1280, height: 900});
    // A device name opens that device.
    await rows.nth(2).getByRole('button', {name: 'Emulated switch 3', exact: true}).click();
    await expect(page.getByRole('heading', {level: 1, name: 'Emulated switch 3', exact: true})).toBeVisible();
    await expect(page.getByRole('button', {name: '← All devices', exact: true})).toBeVisible();

    // A failed read shows the gateway's message; Refresh reads the planner again.
    await page.getByRole('button', {name: 'Devices', exact: true}).click();
    await page.getByRole('button', {name: 'Batteries', exact: true}).click();
    await expect(rows).toHaveCount(5);
    await page.route('**/api/v1/batteries*', route => route.fulfill({status: 503, contentType: 'application/json', body: JSON.stringify({code: 'unavailable', message: 'service is unavailable', request_id: null})}));
    await planner.getByRole('button', {name: 'Refresh', exact: true}).click();
    await expect(planner.getByRole('alert')).toHaveText('service is unavailable');
    await page.screenshot({path: 'test-results/batteries-error.png', fullPage: true});
    await page.unroute('**/api/v1/batteries*');
    await planner.getByRole('button', {name: 'Refresh', exact: true}).click();
    await expect(planner.getByRole('alert')).toHaveCount(0);
    await expect(rows).toHaveCount(5);
    expect(errors).toEqual([]);

    const viewer = await browser.newPage({viewport: {width: 1280, height: 900}});
    // Hold the reply briefly to show the loading state.
    await viewer.route('**/api/v1/batteries*', async route => { await new Promise(r => setTimeout(r, 1500)); await route.continue(); });
    await login(viewer, viewerToken);
    const empty = viewer.getByRole('region', {name: 'Batteries'});
    await expect(empty.getByText('Loading battery estimates…', {exact: true})).toBeVisible();
    await viewer.screenshot({path: 'test-results/batteries-loading.png', fullPage: true});
    await expect(empty.getByText('No battery-powered devices yet.', {exact: true})).toBeVisible();
    await expect(empty.getByRole('listitem')).toHaveCount(0);
    await viewer.screenshot({path: 'test-results/batteries-empty.png', fullPage: true});
    await viewer.close();
  } finally { for (const child of children.reverse()) await stop(child); await rm(dir, {recursive: true, force: true}); }
});
