import {test, expect, type Page} from '@playwright/test';
import {spawn, type ChildProcess} from 'node:child_process';
import {mkdtemp, writeFile, rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {randomBytes} from 'node:crypto';
import {stopChildren} from './processes';

const children: ChildProcess[] = [], token = randomBytes(32).toString('hex'), url = 'http://127.0.0.1:18877';
let dir = '';
test.beforeAll(async () => {
  dir = await mkdtemp(join(tmpdir(), 'zeesm-appearance-ui-'));
  await writeFile(join(dir, 'token'), token, {mode: 0o600});
  await writeFile(join(dir, 'config.toml'), `schema_version=1\ndata_dir=${JSON.stringify(join(dir, 'data'))}\n[api]\nunix_socket=""\nlisten="127.0.0.1:18877"\ntoken_file=${JSON.stringify(join(dir, 'token'))}\n[ui]\nenabled=true\nassets_dir=${JSON.stringify(resolve('dist'))}\n[[networks]]\nid="fdc49662-98a4-47ed-a3ed-8dbd045c3e2d"\nname="Living room network"\nbackend="emulator"\ntransport="tcp:127.0.0.1:19188"\nmode="attach"\n`);
  children.push(spawn('../target/debug/zeesm-emulator', ['--listen', '127.0.0.1:19188', '--network-id', 'fdc49662-98a4-47ed-a3ed-8dbd045c3e2d', '--devices', '16'], {stdio: 'inherit'}));
  children.push(spawn('../target/debug/zeesm', ['serve', '--config', join(dir, 'config.toml')], {stdio: 'inherit'}));
  await expect.poll(async () => { try { return (await (await fetch(`${url}/api/v1/resources`, {headers: {Authorization: `Bearer ${token}`}})).json()).items?.length; } catch { return 0; } }, {timeout: 15000}).toBe(16);
});
test.afterAll(async () => { await stopChildren(children); if (dir) await rm(dir, {recursive: true, force: true}); });

function watch(page: Page) {
  const problems: string[] = [], styles: string[] = [];
  page.on('pageerror', error => problems.push(error.message));
  page.on('console', message => { if (/Content Security Policy|Refused to/i.test(message.text())) problems.push(message.text()); });
  page.on('request', request => { const match = request.url().match(/\/assets\/style-([a-z0-9-]+)-[0-9a-f]{8}\.css$/); if (match) styles.push(match[1]); });
  return {problems, styles};
}
async function signIn(page: Page) {
  await page.goto(url);
  await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential', {exact: true}).fill(token);
  await page.getByRole('button', {name: 'Connect', exact: true}).click();
  await expect(page.getByRole('heading', {name: 'Devices', exact: true})).toBeVisible();
}
async function openSettings(page: Page) {
  await page.getByRole('button', {name: 'User settings', exact: true}).click();
  await expect(page.getByRole('heading', {name: 'Appearance', exact: true})).toBeVisible();
}
/** Load the page while the application script is held back, and report what the first paint uses. */
async function beforeApp(page: Page) {
  let release = () => {};
  const held = new Promise<void>(done => { release = done; });
  let finished: Promise<void> = Promise.resolve();
  await page.route(/\/assets\/index-[^/]+\.js$/, route => (finished = held.then(() => route.continue())));
  await page.goto(url, {waitUntil: 'commit'});
  // Parser-inserted stylesheets hold the first paint, so read styles once they have loaded (the app is still held back).
  await page.waitForFunction(() => document.body !== null && document.readyState !== 'loading' && [...document.querySelectorAll<HTMLLinkElement>('link[rel=stylesheet]')].every(link => link.sheet !== null));
  const seen = await page.evaluate(() => ({
    theme: document.documentElement.getAttribute('data-theme'), style: document.documentElement.getAttribute('data-style'),
    background: getComputedStyle(document.body).backgroundColor || getComputedStyle(document.documentElement).backgroundColor,
    root: getComputedStyle(document.documentElement).backgroundColor, started: document.getElementById('app')!.childElementCount > 0,
  }));
  release(); await finished; await page.unroute(/\/assets\/index-[^/]+\.js$/);
  return seen;
}

test('light and dark follow the device or the person’s saved choice, and a style applies before the first paint', async ({page, browser}) => {
  test.setTimeout(90000);
  const {problems, styles} = watch(page);
  await page.emulateMedia({colorScheme: 'light'});
  const first = await beforeApp(page);
  expect(first).toMatchObject({theme: 'light', style: null, root: 'rgb(243, 245, 249)', started: false});
  await expect(page.getByRole('heading', {name: 'Set up your gateway'})).toBeVisible();
  await page.screenshot({path: 'test-results/appearance-sign-in-light.png', fullPage: true});
  await signIn(page); await openSettings(page);
  const appearance = page.getByRole('region', {name: 'Appearance'});
  await expect(appearance.getByRole('radio', {name: 'Match this device'})).toBeChecked();
  await expect(appearance.getByLabel('Style')).toHaveValue('classic');
  await page.screenshot({path: 'test-results/appearance-settings-system-light.png', fullPage: true});

  // Matching the device follows a live change of its setting.
  await page.emulateMedia({colorScheme: 'dark'});
  await expect(page.locator('html')).toHaveAttribute('data-theme', 'dark');
  await page.screenshot({path: 'test-results/appearance-settings-system-dark.png', fullPage: true});

  // An explicit choice overrides the device and survives a reload before the application starts.
  await appearance.getByRole('radio', {name: 'Light'}).check();
  await expect(page.locator('html')).toHaveAttribute('data-theme', 'light');
  await appearance.getByLabel('Style').selectOption('contrast');
  await expect(page.locator('html')).toHaveAttribute('data-style', 'contrast');
  await expect.poll(() => page.evaluate(() => getComputedStyle(document.documentElement).backgroundColor)).toBe('rgb(255, 255, 255)');
  await expect(appearance.getByText('Stronger text, borders and focus outlines for easier reading.')).toBeVisible();
  await page.screenshot({path: 'test-results/appearance-settings-contrast-light.png', fullPage: true});
  const reloaded = await beforeApp(page);
  expect(reloaded).toMatchObject({theme: 'light', style: 'contrast', root: 'rgb(255, 255, 255)', started: false});
  await openSettings(page);
  await expect(appearance.getByRole('radio', {name: 'Light'})).toBeChecked();
  await expect(appearance.getByLabel('Style')).toHaveValue('contrast');

  await appearance.getByRole('radio', {name: 'Dark'}).check();
  await appearance.getByLabel('Style').selectOption('compact');
  await expect.poll(() => page.evaluate(() => [document.documentElement.getAttribute('data-style'), getComputedStyle(document.documentElement).fontSize, document.querySelectorAll('link[data-zeesm-style]').length])).toEqual(['compact', '13px', 1]);
  await page.screenshot({path: 'test-results/appearance-settings-compact-dark.png', fullPage: true});
  await page.getByRole('button', {name: 'Devices', exact: true}).click();
  await page.screenshot({path: 'test-results/appearance-devices-compact-dark.png', fullPage: true});

  // Another browser draws its sign-in page from its own copy, then applies the saved choice once
  // signed in; returning to the standard style loads no style file.
  const other = await browser.newContext({colorScheme: 'light'}); const visitor = await other.newPage();
  await visitor.goto(url); await expect(visitor.locator('html')).toHaveAttribute('data-theme', 'light'); await expect(visitor.locator('html')).not.toHaveAttribute('data-style', /./);
  await signIn(visitor);
  await expect(visitor.locator('html')).toHaveAttribute('data-theme', 'dark'); await expect(visitor.locator('html')).toHaveAttribute('data-style', 'compact');
  await other.close();
  await openSettings(page);
  await appearance.getByLabel('Style').selectOption('classic');
  await appearance.getByRole('radio', {name: 'Match this device'}).check();
  await expect(page.locator('link[data-zeesm-style]')).toHaveCount(0);
  await expect(page.locator('html')).toHaveAttribute('data-theme', 'dark');
  const loaded = styles.length;
  await page.reload(); await expect(page.getByRole('heading', {name: 'User settings', exact: true})).toBeVisible();
  // Only chosen styles were ever fetched, and the standard style needs no file.
  expect(new Set(styles)).toEqual(new Set(['contrast', 'compact'])); expect(styles.length).toBe(loaded);

  // The page still fits a phone.
  await page.setViewportSize({width: 390, height: 844}); await openSettings(page);
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);
  await page.screenshot({path: 'test-results/appearance-settings-mobile.png', fullPage: true});
  expect(problems).toEqual([]);
});

/** Every visible text on the current screen against what it is drawn on; inactive controls are exempt. */
const audit = (page: Page) => page.evaluate(() => {
  type Rgb = [number, number, number, number];
  const parse = (value: string): Rgb | null => {
    const hex = value.trim().match(/^#([0-9a-f]{6})$/i);
    if (hex) return [0, 2, 4].map(i => parseInt(hex[1].slice(i, i + 2), 16)).concat(1) as Rgb;
    const m = value.match(/rgba?\(([^)]+)\)/); if (!m) return null;
    const parts = m[1].split(/[\s,/]+/).filter(Boolean).map(Number); return [parts[0], parts[1], parts[2], parts.length > 3 ? parts[3] : 1];
  };
  const lum = ([r, g, b]: Rgb) => [r, g, b].map(c => c / 255).map(c => c <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4).reduce((sum, c, i) => sum + c * [0.2126, 0.7152, 0.0722][i], 0);
  const ratio = (a: Rgb, b: Rgb) => { const [x, y] = [lum(a), lum(b)].sort((p, q) => q - p); return (x + 0.05) / (y + 0.05); };
  const root = getComputedStyle(document.documentElement);
  function background(element: Element): Rgb | null {
    for (let node: Element | null = element; node; node = node.parentElement) {
      if (node.classList.contains('map-canvas')) return parse(root.getPropertyValue('--map-bg'));
      const style = getComputedStyle(node), color = parse(style.backgroundColor);
      if (style.backgroundImage !== 'none') return null;
      if (color && color[3] > 0.99) return color;
    }
    return parse(root.backgroundColor);
  }
  const failures: string[] = []; let checked = 0, lowest = Infinity;
  for (const element of document.querySelectorAll('body *')) {
    if (!(element instanceof HTMLElement || element instanceof SVGTextElement) || element.closest('option, script, style, [hidden], [aria-hidden="true"]:not(svg), .skip-link')) continue;
    if (![...element.childNodes].some(node => node.nodeType === 3 && node.textContent!.trim())) continue;
    if (!element.getClientRects().length || element.closest(':disabled, [disabled]')) continue;
    let faded = false; for (let node: Element | null = element; node; node = node.parentElement) if (Number(getComputedStyle(node).opacity) < 1) faded = true;
    if (faded) continue;
    const style = getComputedStyle(element), color = parse(element instanceof SVGTextElement ? style.fill : style.color), behind = background(element);
    if (!color || !behind || style.visibility === 'hidden') continue;
    const value = ratio(color, behind), size = parseFloat(style.fontSize), weight = Number(style.fontWeight) || 400;
    const min = size >= 24 || (size >= 18.66 && weight >= 700) ? 3 : 4.5;
    checked++; lowest = Math.min(lowest, value);
    if (value < min) failures.push(`${element.tagName.toLowerCase()}.${[...element.classList].join('.')} "${element.textContent!.trim().slice(0, 40)}" ${value.toFixed(2)}`);
  }
  return {checked, lowest: Number(lowest.toFixed(2)), failures};
});

test('every style keeps the main screens readable in light and dark', async ({page}) => {
  test.setTimeout(240000);
  const {problems} = watch(page);
  await page.setViewportSize({width: 1440, height: 1000});
  await signIn(page);
  // One saved map scan gives the network map screen something to draw.
  await page.getByRole('button', {name: 'Networks', exact: true}).click();
  await page.getByRole('article', {name: 'Living room network'}).getByRole('button', {name: 'View network map', exact: true}).click();
  await page.getByRole('region', {name: 'Network map'}).getByRole('button', {name: 'Refresh map', exact: true}).click();
  await expect(page.getByRole('region', {name: 'Network map'}).getByRole('status')).toContainText('Scan succeeded', {timeout: 30000});
  const screens: [string, () => Promise<void>][] = [
    ['devices', async () => { await page.getByRole('button', {name: 'Devices', exact: true}).click(); await expect(page.locator('main .device-name').first()).toBeVisible(); }],
    ['device', async () => { const first = page.locator('main .device-name').first(), name = (await first.textContent())!; await first.click(); await expect(page.getByRole('heading', {level: 1})).toHaveText(name); }],
    ['networks', async () => { await page.getByRole('button', {name: 'Networks', exact: true}).click(); await expect(page.getByRole('article', {name: 'Living room network'})).toBeVisible(); }],
    ['map', async () => { await page.getByRole('article', {name: 'Living room network'}).getByRole('button', {name: 'View network map', exact: true}).click(); await expect(page.locator('.map-node').first()).toBeVisible(); }],
    ['diagnostics', async () => { await page.getByRole('button', {name: 'Diagnostics', exact: true}).click(); await expect(page.getByRole('heading', {name: 'Diagnostics', exact: true})).toBeVisible(); await page.waitForTimeout(500); }],
    ['operations', async () => { await page.getByRole('button', {name: 'Diagnostics', exact: true}).click(); await page.getByRole('button', {name: 'Operations', exact: true}).click(); await expect(page.locator('header .eyebrow')).toHaveText('Gateway / Diagnostics / Operations'); }],
    ['supported', async () => { await page.getByRole('button', {name: 'Supported devices', exact: true}).click(); await expect(page.getByRole('heading', {name: 'Supported devices', exact: true})).toBeVisible(); }],
    ['settings', async () => { await openSettings(page); }],
  ];
  const report: string[] = [], failures: string[] = [];
  for (const style of ['classic', 'contrast', 'compact', 'home-assistant', 'zigbee2mqtt']) for (const theme of ['light', 'dark'] as const) {
    await openSettings(page);
    await page.getByRole('region', {name: 'Appearance'}).getByRole('radio', {name: theme === 'light' ? 'Light' : 'Dark'}).check();
    await page.getByRole('region', {name: 'Appearance'}).getByLabel('Style').selectOption(style);
    await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
    if (style !== 'classic') await expect(page.locator('html')).toHaveAttribute('data-style', style);
    for (const [name, open] of screens) {
      await open();
      // Audit settled colors: a menu item that just lost its selection fades out over a short transition.
      await page.waitForFunction(() => document.getAnimations().every(animation => animation.playState !== 'running'));
      const result = await audit(page);
      report.push(`${style} ${theme} ${name}: ${result.checked} texts, lowest ${result.lowest}:1`);
      failures.push(...result.failures.map(line => `${style} ${theme} ${name}: ${line}`));
      if (['devices', 'device', 'map', 'diagnostics'].includes(name) || (name === 'networks' && style === 'classic')) await page.screenshot({path: `test-results/appearance-${style}-${theme}-${name}.png`, fullPage: true});
    }
  }
  console.log(report.join('\n'));
  expect(failures).toEqual([]);
  expect(problems).toEqual([]);
});
