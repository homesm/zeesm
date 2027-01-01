import { test,expect } from '@playwright/test';
import { spawn,spawnSync,ChildProcess } from 'node:child_process';
import { mkdtemp,writeFile,readFile,rm } from 'node:fs/promises';
import { createServer,Server } from 'node:http';
import { tmpdir } from 'node:os';
import { join,resolve } from 'node:path';
import { randomBytes } from 'node:crypto';
import {stopChildren} from './processes';

let children:ChildProcess[]=[];let dir='';let source:Server;const token=randomBytes(32).toString('hex');const url='http://127.0.0.1:18793';
test.beforeAll(async()=>{
  const generated=spawnSync(process.execPath,['scripts/i18n.mjs','index'],{encoding:'utf8'});expect(generated.status,generated.stderr).toBe(0);
  source=createServer(async(request,response)=>{const name=(request.url||'').replace(/^\/packs\//,'');try{response.writeHead(200,{'content-type':'application/json'}).end(await readFile(join('dist-languages',name)));}catch{response.writeHead(404).end();}});
  await new Promise<void>(done=>source.listen(19183,'127.0.0.1',done));
  dir=await mkdtemp(join(tmpdir(),'zeesm-runtime-'));await writeFile(join(dir,'token'),token,{mode:0o600});
  await writeFile(join(dir,'config.toml'),`schema_version=1\ndata_dir=${JSON.stringify(join(dir,'data'))}\n[api]\nunix_socket=""\nlisten="127.0.0.1:18793"\ntoken_file=${JSON.stringify(join(dir,'token'))}\n[ui]\nenabled=true\nassets_dir=${JSON.stringify(resolve('dist'))}\nlanguage_packs_url="http://127.0.0.1:19183/packs/"\n[[networks]]\nid="fdc49662-98a4-47ed-a3ed-8dbd045c3e2d"\nname="Living room network"\nbackend="emulator"\ntransport="tcp:127.0.0.1:19184"\nmode="attach"\nlogging={level="trace",expires_at="${new Date(Date.now()+3600000).toISOString()}"}\n`);
  // Trace output and 1,000 reports a second: more verbose lines than the network may log.
  children.push(spawn('../target/debug/zeesm-emulator',['--listen','127.0.0.1:19184','--reports-per-second','1000'],{stdio:'inherit'}));
  children.push(spawn('../target/debug/zeesm',['serve','--config',join(dir,'config.toml')],{stdio:'inherit'}));
  for(let i=0;i<100;i++){try{const response=await fetch(`${url}/api/v1/resources`,{headers:{Authorization:`Bearer ${token}`}});const body=await response.json();if(body.items?.length===2)return;}catch{}await new Promise(r=>setTimeout(r,100));}throw Error('daemon startup timed out');
});
test.afterAll(async()=>{await stopChildren(children);source?.close();if(dir)await rm(dir,{recursive:true,force:true})});

test('diagnostics shows application, network and coordinator runtime with linked accordions',async({page})=>{
  test.setTimeout(60000);
  const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));
  let requests=0;page.on('request',r=>{if(r.url().endsWith('/api/v1/runtime'))requests++;});
  await page.setViewportSize({width:1280,height:900});
  await page.goto(url);await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential').fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
  await page.getByRole('button',{name:'Diagnostics',exact:true}).click();
  const app=page.getByRole('region',{name:'Application'});
  await expect(app.getByText('Memory in use',{exact:true})).toBeVisible();
  await expect(app.getByText(/MiB$/).first()).toBeVisible();
  // Memory in use is the private part; the tile adds everything resident, then the gateway's
  // data now and at its highest, which opens the details inside the tile.
  const memory=app.locator('.runtime-tile').filter({hasText:'Memory in use'}).first();const mib=(text:string|null)=>Number(/([\d.]+) MiB/.exec(text??'')?.[1]);
  await expect(memory.locator('small').first()).toHaveText(/^[\d.]+ MiB with shared code$/);
  const own=mib(await memory.locator('strong').textContent()),all=mib(await memory.locator('small').first().textContent());
  expect(own).toBeGreaterThan(0);expect(own).toBeLessThan(all);
  const toggle=memory.getByRole('button',{name:/^Gateway data [\d.,]+ (KiB|MiB), highest [\d.,]+ (KiB|MiB)$/});
  await expect(toggle).toHaveAttribute('aria-expanded','false');await expect(memory.locator('#runtime-memory')).toHaveCount(0);
  await toggle.click();await expect(toggle).toHaveAttribute('aria-expanded','true');
  // Open, the tile spans the row and holds three sections, most important first.
  await expect(memory).toHaveClass(/runtime-tile-open/);
  const sections=memory.locator('#runtime-memory > section');
  await expect(sections).toHaveCount(3);
  await expect(sections.locator('h4')).toHaveText([/^Memory in use[\d.,]+ (KiB|MiB)$/,/^Gateway data[\d.,]+ (KiB|MiB)$/,/^Shared code[\d.,]+ (KiB|MiB)$/]);
  const amount=(text:string|null)=>{const m=/([\d,.]+) (bytes?|KiB|MiB)$/.exec(text??'');return m?Number(m[1].replace(/,/g,''))*(m[2]==='MiB'?1048576:m[2]==='KiB'?1024:1):NaN;};
  // Each row: its name (the term's own text), its note (if any) and its amount.
  const section=async(index:number)=>{const s=sections.nth(index);return {total:amount(await s.locator('h4 span').textContent()),names:await s.locator('dt').evaluateAll(terms=>terms.map(term=>term.firstChild?.textContent??'')),notes:await s.locator('dt').evaluateAll(terms=>terms.map(term=>term.querySelector('small')?.textContent??'')),values:(await s.locator('dd').allTextContents()).map(amount)};};
  const [inUse,data,shared]=[await section(0),await section(1),await section(2)];
  expect(inUse.names).toEqual(['Thread stacks, spare heap space and program data','Gateway data']);
  expect(inUse.notes).toEqual(['What zeesm needs to run; it changes little with the number of devices',expect.stringMatching(/^Highest since start: [\d.,]+ (KiB|MiB)$/)]);
  expect(data.names).toEqual(['Device records','Current readings','Network map','Groups, scenes and bindings','Operations','Recent changes kept for clients','Log lines','Database cache','Other gateway data']);
  expect(data.notes[5]).toBe('The last minute of changes, kept only while apps follow them; at most 8 MiB');
  expect(shared.names).toEqual(['zeesm program code','System libraries and other files','Total with shared code']);
  expect(shared.notes[1]).toBe('Shared with other programs');
  await expect(sections.nth(0).locator('p')).toContainText('The system cannot free it');
  await expect(sections.nth(2).locator('p')).toContainText('which other programs use too');
  for(const s of [inUse,data,shared])expect(s.values.every(x=>x>=0),s.values.join()).toBe(true);
  // Each section adds up, within what showing a few figures in MiB to one decimal rounds away.
  const close=(whole:number,parts:number[],label:string)=>expect(Math.abs(whole-parts.reduce((a,b)=>a+b,0)),label).toBeLessThanOrEqual(0.16*1048576);
  close(inUse.total,inUse.values,'in use');close(data.total,data.values,'gateway data');close(shared.total,shared.values.slice(0,2),'shared code');
  close(shared.values[2],[inUse.total,shared.total],'total');expect(shared.values[0]).toBeGreaterThan(0);
  // The two emulated devices, their readings, the log lines and SQLite each hold memory.
  for(const index of [0,1,6,7])expect(data.values[index],String(index)).toBeGreaterThan(0);
  await expect(sections.nth(1).getByText(/^Measured at .*; each part is an estimate\.$/)).toBeVisible();
  await toggle.click();await expect(memory.locator('#runtime-memory')).toHaveCount(0);await expect(memory).not.toHaveClass(/runtime-tile-open/);
  await toggle.click();await expect(sections).toHaveCount(3);
  await expect(app.getByText('2 online of 2',{exact:true})).toBeVisible();
  await expect(app.getByText('1 Zigbee network',{exact:true})).toBeVisible();
  await expect(app.getByText('Running: 1',{exact:true})).toBeVisible();
  await expect(app.getByText('1 coordinator',{exact:true})).toBeVisible();
  await expect(app.getByText('In use: 1',{exact:true})).toBeVisible();
  const network=page.getByRole('article',{name:'Network Living room network'});
  await expect(network.locator('header .badge')).toHaveClass('badge status success');await expect(app.locator('.runtime-list .badge').first()).toHaveClass('badge status success');
  await app.getByRole('button',{name:'Living room network',exact:true}).click();await expect(network).toBeFocused();
  await app.getByRole('button',{name:'Living room network radio',exact:true}).click();
  await expect(page.getByRole('article',{name:'Coordinator Living room network radio'})).toBeFocused();
  await expect(network.getByText('15',{exact:true})).toBeVisible();
  await expect(network.getByText('Coordinator emulator',{exact:true}).first()).toBeVisible();
  await expect(network.getByText('Run a network map scan to see routers and end devices.',{exact:true})).toBeVisible();
  const coordinatorSummary=network.getByText('Coordinator: Living room network radio',{exact:true});
  await coordinatorSummary.click();await expect(network.getByText('tcp:127.0.0.1:19184',{exact:true})).toBeVisible();
  const coordinator=page.getByRole('article',{name:'Coordinator Living room network radio'});
  await expect(coordinator.getByText('In use',{exact:true}).first()).toBeVisible();
  await coordinator.getByText('Zigbee network: Living room network',{exact:true}).click();
  await expect(coordinator.getByText('2 online of 2',{exact:true})).toBeVisible();
  await page.waitForTimeout(700);await app.getByRole('button',{name:'Refresh',exact:true}).click();
  await page.waitForTimeout(1500);expect(requests).toBe(2);
  // The network's log output: its temporary trace level and the verbose lines its limit dropped.
  await expect(network.getByText(/^trace until /)).toBeVisible();
  await expect(network.locator('dd').filter({hasText:/^[\d,]+, last at /})).toContainText('Debug and trace lines above 200 per second are dropped.');
  await page.screenshot({path:'test-results/runtime-desktop.png',fullPage:true});
  await page.setViewportSize({width:390,height:844});await page.screenshot({path:'test-results/runtime-mobile.png',fullPage:true});
  await page.setViewportSize({width:1280,height:900});
  const installed=await page.evaluate(async()=>{const session=await(await fetch('/api/v1/session')).json();return (await fetch('/api/v1/ui/languages/de',{method:'PUT',headers:{'X-CSRF-Token':session.csrf_token}})).status;});
  expect(installed).toBe(200);
  await page.reload();await page.getByLabel('Language',{exact:true}).selectOption('de');
  await page.getByRole('button',{name:'Diagnose',exact:true}).click();
  await expect(page.getByRole('heading',{name:'Anwendung',exact:true})).toBeVisible();
  await expect(page.getByText(/^[\d,]+ MiB mit gemeinsam genutztem Code$/)).toBeVisible();
  await page.getByRole('button',{name:/^Gateway-Daten [\d.,]+ (KiB|MiB), Höchststand [\d.,]+ (KiB|MiB)$/}).click();
  await expect(page.getByRole('heading',{name:/^Gemeinsam genutzter Code/})).toBeVisible();
  await page.screenshot({path:'test-results/runtime-german.png',fullPage:true});
  expect(errors).toEqual([]);
});
