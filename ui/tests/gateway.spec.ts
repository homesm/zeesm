import { test,expect,type Page } from '@playwright/test';
import { spawn,ChildProcess } from 'node:child_process';
import { mkdtemp,writeFile,appendFile,rm,readFile } from 'node:fs/promises';
import { createHash } from 'node:crypto';
import { gunzipSync,brotliDecompressSync } from 'node:zlib';
import { tmpdir } from 'node:os';
import { join,resolve } from 'node:path';
import { randomBytes } from 'node:crypto';
import {stopChildren} from './processes';
import {removed,verified} from './gateways';
let children:ChildProcess[]=[];let dir='';const token=randomBytes(32).toString('hex');const url='http://127.0.0.1:18787';
const controllerToken=randomBytes(32).toString('hex');
// A device page shows one view at a time: Overview, Settings, Maintenance or Advanced.
async function deviceView(page:Page,name:string){await page.getByRole('group',{name:/^Views of /}).getByRole('button',{name,exact:true}).click()}
test.beforeAll(async()=>{
  dir=await mkdtemp(join(tmpdir(),'zeesm-ui-'));await writeFile(join(dir,'token'),token,{mode:0o600});
  await writeFile(join(dir,'config.toml'),`schema_version=1\ndata_dir=${JSON.stringify(join(dir,'data'))}\n[api]\nunix_socket=""\nlisten="127.0.0.1:18787"\ntoken_file=${JSON.stringify(join(dir,'token'))}\n[ui]\nenabled=true\nassets_dir=${JSON.stringify(resolve('dist'))}\n[[networks]]\nid="fdc49662-98a4-47ed-a3ed-8dbd045c3e2d"\nname="Living room network"\nbackend="emulator"\ntransport="tcp:127.0.0.1:19088"\nmode="attach"\n`);
  await writeFile(join(dir,'controller-token'),controllerToken,{mode:0o600});await appendFile(join(dir,'config.toml'),`\n[[api.credentials]]\nprincipal="controller"\ntoken_file=${JSON.stringify(join(dir,'controller-token'))}\nscopes=["control"]\n`);
  children.push(spawn('../target/debug/zeesm-emulator',['--listen','127.0.0.1:19088'],{stdio:'inherit'}));
  children.push(spawn('../target/debug/zeesm',['serve','--config',join(dir,'config.toml')],{stdio:'inherit'}));
  for(let i=0;i<100;i++){try{const response=await fetch(`${url}/api/v1/resources`,{headers:{Authorization:`Bearer ${token}`}});const body=await response.json();if(body.items?.length===2)return;}catch{}await new Promise(r=>setTimeout(r,100));}throw Error('daemon startup timed out');
});
test.afterAll(async()=>{await stopChildren(children);if(dir)await rm(dir,{recursive:true,force:true})});

test('the generated UI package serves verified identity gzip and Brotli assets',async({request})=>{
  const manifest=JSON.parse(await readFile('dist/zeesm-ui.json','utf8'));
  expect(manifest.api_major).toBe(1);
  for(const file of manifest.files) {
    const compressed=file.path.endsWith('.br')?'br':file.path.endsWith('.gz')?'gzip':null;
    const original=compressed?file.path.slice(0,-3):file.path;
    const response=await request.get(url+'/'+original,{headers:{'Accept-Encoding':compressed||'identity'}});
    expect(response.status()).toBe(200);
    expect(response.headers()['cache-control']).toBe(original==='index.html'?'no-cache':'public, max-age=31536000, immutable');
    if(compressed)expect(response.headers()['content-encoding']).toBe(compressed);
    const encoded=await readFile('dist/'+file.path);
    expect(encoded.length).toBe(file.size);
    expect(createHash('sha256').update(encoded).digest('hex')).toBe(file.sha256);
    const decoded=compressed==='br'?brotliDecompressSync(encoded):compressed==='gzip'?gunzipSync(encoded):encoded;
    // Playwright automatically decompresses HTTP response bodies.
    expect(await response.body()).toEqual(decoded);
    expect(decoded).toEqual(await readFile('dist/'+original));
  }
  for(const path of ['/zeesm-ui.json','/assets/missing.js','/unknown-file.txt'])
    expect((await request.get(url+path)).status()).toBe(404);
});

test('a lost admission reply retries the same durable request and coalesces concurrent submission',async({page,request})=>{
  test.setTimeout(120000);
  await page.goto(url);await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential').fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();await page.getByRole('button',{name:'Groups & scenes',exact:true}).click();
  // Members sit under their device's name; each checkbox keeps the device name in its accessible name.
  const device=page.getByRole('group',{name:'Desired members'}).getByRole('group',{name:'Emulated switch',exact:true});
  await expect(device.locator('label.check',{hasText:/^output$/})).toBeVisible();await expect(device.getByRole('checkbox',{name:'Emulated switch · output',exact:true})).toBeVisible();
  await page.getByLabel('Group name',{exact:true}).fill('Lost receipt');await page.getByLabel('Emulated switch · output',{exact:true}).check();
  const sent:any[]=[];
  await page.route('**/api/v1/operations',async route=>{
    if(route.request().method()!=='POST'||route.request().postDataJSON().action!=='group.create')return route.continue();
    sent.push(route.request().postDataJSON());
    if(sent.length===1){const admitted=await route.fetch();expect(admitted.status()).toBe(202);await new Promise(r=>setTimeout(r,100));await route.abort('failed');}
    else if(sent.length===2)await route.fulfill({status:403,contentType:'application/json',body:'{"message":"Permission temporarily unavailable"}'});
    else await route.continue();
  });
  await page.getByRole('button',{name:'Create group',exact:true}).evaluate((button:HTMLButtonElement)=>{button.form!.requestSubmit();button.form!.requestSubmit()});
  await expect(page.getByRole('alert')).toContainText('did not confirm receipt');expect(sent).toHaveLength(1);
  const group=page.getByRole('article',{name:'Group Lost receipt'});await expect(group.getByText('1/1 members confirmed',{exact:false})).toBeVisible();await page.getByRole('button',{name:'Create group',exact:true}).click();await expect(page.getByRole('alert')).toContainText('Permission temporarily unavailable');await page.getByRole('button',{name:'Create group',exact:true}).click();await expect(page.getByRole('alert')).toHaveCount(0);expect(sent).toHaveLength(3);expect(sent[1]).toEqual(sent[0]);expect(sent[2]).toEqual(sent[0]);
  const operations=await(await request.get(`${url}/api/v1/operations`,{headers:{Authorization:`Bearer ${token}`}})).json();expect(operations.items.filter((o:any)=>o.request_id===sent[0].request_id)).toHaveLength(1);await expect(group).toHaveCount(1);
  await group.getByRole('button',{name:'Remove group'}).click();await group.getByRole('button',{name:'Confirm removal'}).click();await removed(page,group,'Group removed.');
});

test('failed group binding and scene removal keeps the review prompt for retry',async({page})=>{
  test.setTimeout(120000);
  await page.goto(url);await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential').fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
  let failed='';await page.route('**/api/v1/operations',async route=>{
    if(route.request().method()!=='POST')return route.continue();const body=route.request().postDataJSON();
    if(body.action.endsWith('.remove')&&body.action!==failed){failed=body.action;return route.fulfill({status:503,contentType:'application/json',body:'{"message":"Storage unavailable"}'})}await route.continue();
  });
  async function remove(card:ReturnType<typeof page.getByRole>,button:string,notice:string){await card.getByRole('button',{name:button,exact:true}).click();await card.getByRole('button',{name:'Confirm removal',exact:true}).click();await expect(page.locator('.feedback').getByRole('alert')).toContainText('did not confirm receipt');await expect(card.getByRole('button',{name:'Confirm removal',exact:true})).toBeVisible();await card.getByRole('button',{name:'Confirm removal',exact:true}).click();await removed(page,card,notice)}
  await page.getByRole('button',{name:'Groups & scenes',exact:true}).click();await page.getByLabel('Group name',{exact:true}).fill('Retry removal');await page.getByLabel('Emulated switch · output',{exact:true}).check();await page.getByRole('button',{name:'Create group',exact:true}).click();const group=page.getByRole('article',{name:'Group Retry removal'});await expect(group.getByText('1/1 members confirmed',{exact:false})).toBeVisible();await remove(group,'Remove group','Group removed.');
  await page.getByRole('button',{name:'Groups & scenes',exact:true}).click();await page.getByRole('button',{name:'Direct control',exact:true}).click();await page.getByLabel('Binding source').selectOption({label:'Emulated switch · output'});await page.getByLabel('Binding destination').selectOption({label:'Emulated temperature · temperature'});await page.getByLabel('Cluster ID').fill('6');await page.getByRole('button',{name:'Create binding',exact:true}).click();const binding=page.getByRole('article',{name:'Binding Emulated switch · output to Emulated temperature · temperature, cluster 6'});await expect(binding.getByText('confirmed',{exact:true})).toBeVisible();await remove(binding,'Remove binding','Binding removed.');
  await page.getByRole('button',{name:'Groups & scenes',exact:true}).click();await page.getByRole('button',{name:'Scenes',exact:true}).click();await page.getByLabel('Scene name',{exact:true}).fill('Retry scene');await page.getByLabel('Emulated switch · output',{exact:true}).check();await page.getByLabel('Scene value Emulated switch · output').selectOption('on');await page.getByRole('button',{name:'Save scene',exact:true}).click();const scene=page.getByRole('article',{name:'Scene Retry scene'});await expect(scene.getByText('confirmed',{exact:true})).toBeVisible();await scene.getByRole('button',{name:'Edit scene',exact:true}).click();await page.getByLabel('Scene name',{exact:true}).fill('Unsaved draft');await scene.getByRole('button',{name:'Remove scene',exact:true}).click();await scene.getByRole('button',{name:'Confirm removal',exact:true}).click();await expect(page.getByLabel('Scene name',{exact:true})).toHaveValue('Unsaved draft');await expect(scene.getByRole('button',{name:'Confirm removal',exact:true})).toBeVisible();await scene.getByRole('button',{name:'Confirm removal',exact:true}).click();await removed(page,scene,'Scene removed.');await expect(page.getByLabel('Scene name',{exact:true})).toHaveValue('');
});

test('unresolved browser command admission stays bounded and releases space after retry',async({page})=>{
  test.setTimeout(120000);
  await page.goto(url);await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential').fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();await page.getByRole('button',{name:'Groups & scenes',exact:true}).click();await page.getByLabel('Emulated switch · output',{exact:true}).check();
  const sent:any[]=[];let block=true;await page.route('**/api/v1/operations',async route=>{if(route.request().method()!=='POST')return route.continue();sent.push(route.request().postDataJSON());if(block)return route.abort('failed');await route.continue()});
  for(let i=0;i<8;i++){await page.getByLabel('Group name',{exact:true}).fill(`Unconfirmed ${i}`);await page.getByRole('button',{name:'Create group',exact:true}).click();await expect(page.getByRole('alert')).toContainText('did not confirm receipt');await expect.poll(()=>sent.length).toBe(i+1)}
  await page.getByLabel('Group name',{exact:true}).fill('Beyond limit');await page.getByRole('button',{name:'Create group',exact:true}).click();await expect(page.getByRole('alert')).toContainText('unresolved command limit');expect(sent).toHaveLength(8);
  block=false;await page.getByLabel('Group name',{exact:true}).fill('Unconfirmed 0');await page.getByRole('button',{name:'Create group',exact:true}).click();const group=page.getByRole('article',{name:'Group Unconfirmed 0'});await expect(group.getByText('1/1 members confirmed',{exact:false})).toBeVisible();expect(sent[8]).toEqual(sent[0]);await group.getByRole('button',{name:'Remove group'}).click();await group.getByRole('button',{name:'Confirm removal'}).click();await removed(page,group,'Group removed.');
});

test('device interview diagnostics load on demand and remain usable on mobile',async({page})=>{
  const reads:string[]=[];page.on('request',r=>{if(r.url().endsWith('/interview'))reads.push(r.url())});
  await page.goto(url);await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential').fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();await expect(page.getByRole('heading',{name:'Devices',exact:true})).toBeVisible();expect(reads).toEqual([]);
  await page.getByRole('button',{name:'Emulated switch',exact:true}).click();await expect(page.getByRole('region',{name:'Signal and last contact'})).toBeVisible();expect(reads).toEqual([]);
  await deviceView(page,'Maintenance');const interview=page.getByRole('region',{name:'Device interview'});await expect(interview.getByText('1.2.3',{exact:true})).toBeVisible();await expect(interview.getByRole('table',{name:'Interviewed endpoints'})).toContainText('0x0019');expect(reads).toHaveLength(1);
  await interview.getByRole('button',{name:'Re-interview',exact:true}).click();await interview.getByRole('button',{name:'Keep name, groups and settings',exact:true}).click();await expect(interview.getByRole('status')).toContainText('Interview finished');expect(reads).toHaveLength(2);
  await page.setViewportSize({width:390,height:844});await page.getByText('Original identity bytes',{exact:true}).click();await expect(page.getByText('Hexadecimal values received during the interview, before display padding was removed.')).toBeVisible();expect(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth)).toBe(true);await page.screenshot({path:'test-results/interview-mobile.png',fullPage:true});
  await page.getByRole('button',{name:'← All devices',exact:true}).click();await expect(page.getByRole('heading',{name:'Devices',exact:true})).toBeVisible();expect(reads).toHaveLength(2);
});
test('browser login, live device control, operations, pairing, diagnostics and logout',async({page})=>{
  const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));
  await page.goto(url);await expect(page.getByRole('heading',{name:'Set up your gateway'})).toBeVisible();
  await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential').fill('wrong-token');await page.getByRole('button',{name:'Connect',exact:true}).click();await expect(page.getByRole('alert')).toContainText('invalid credentials');
  await page.getByLabel('API credential').fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();await expect(page.getByRole('heading',{name:'Devices',exact:true})).toBeVisible();await expect(page.getByText('21.5 °C')).toBeVisible();
  await page.getByRole('button',{name:'Turn Emulated switch on'}).click();await expect(page.getByRole('button',{name:'Turn Emulated switch off'})).toBeVisible();
  await page.getByRole('button',{name:'Diagnostics',exact:true}).click();await page.getByRole('button',{name:'Operations',exact:true}).click();await expect(page.getByRole('cell',{name:'switch.set',exact:true})).toBeVisible();await expect(page.getByRole('row').filter({has:page.getByRole('cell',{name:'switch.set',exact:true})}).getByText('succeeded',{exact:true})).toBeVisible();
  await page.getByRole('button',{name:'Networks',exact:true}).click();await page.getByRole('button',{name:'Open pairing for 1 minute'}).click();
  await page.getByRole('button',{name:'Diagnostics',exact:true}).click();await page.getByRole('button',{name:'Run diagnostic scan'}).click();
  await page.getByRole('button',{name:'Devices',exact:true}).click();await page.getByLabel('Search devices').fill('temperature');await expect(page.getByRole('button',{name:'Emulated temperature',exact:true})).toBeVisible();await expect(page.getByRole('button',{name:'Emulated switch',exact:true})).toHaveCount(0);
  await page.getByLabel('Search devices').fill('');await page.screenshot({path:'test-results/gateway-desktop.png',fullPage:true});
  expect(await page.evaluate(()=>localStorage.length)).toBe(0);expect(await page.evaluate(()=>sessionStorage.length)).toBe(0);
  const cookies=await page.context().cookies();expect(cookies.find(c=>c.name==='zeesm_session')?.httpOnly).toBeTruthy();expect(cookies.find(c=>c.name==='zeesm_session')?.secure).toBeTruthy();
  await page.getByRole('button',{name:'Sign out'}).click();await expect(page.getByRole('heading',{name:'Set up your gateway'})).toBeVisible();expect(errors).toEqual([]);
});
test('phone layout remains usable',async({page})=>{await page.setViewportSize({width:390,height:844});await page.goto(url);await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential').fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();await expect(page.getByRole('heading',{name:'Devices',exact:true})).toBeVisible();expect(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth)).toBeTruthy();await page.screenshot({path:'test-results/gateway-mobile.png',fullPage:true});});

test('group creation, live membership, control and removal',async({page})=>{
  test.setTimeout(120000);
  await page.goto(url);await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential').fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
  await page.getByRole('button',{name:'Groups & scenes',exact:true}).click();
  await page.getByLabel('Group name',{exact:true}).fill('Evening lights');
  await page.getByLabel('Emulated switch ·').check();await page.getByRole('button',{name:'Create group',exact:true}).click();
  const group=page.getByRole('article',{name:'Group Evening lights'});await expect(group.getByText('1/1 members confirmed',{exact:false})).toBeVisible();
  await group.getByRole('button',{name:'Turn group off'}).click();await page.getByRole('button',{name:'Devices',exact:true}).click();await expect(page.getByRole('button',{name:'Turn Emulated switch on'})).toBeVisible();
  await page.getByRole('button',{name:'Groups & scenes',exact:true}).click();await verified(page,group,'Verify membership');await group.getByRole('button',{name:'Remove group'}).click();await group.getByRole('button',{name:'Confirm removal'}).click();await removed(page,group,'Group removed.');
});

// A dropped live connection keeps the view: the removal question and an unsaved draft stay open
// while the page reconnects and after the new snapshot. The new connection's inventory
// subscription is held until the test releases it, so the reconnecting page is shown for certain.
test('an open removal question and a draft survive a reconnection of live updates',async({page})=>{
  test.setTimeout(120000);
  await page.addInitScript(()=>{
    const Native=window.WebSocket,w=window as any;w.testSockets=[];w.held=[];w.hold=false;
    window.WebSocket=class extends Native{
      constructor(url:string|URL,protocols?:string|string[]){super(url,protocols);w.testSockets.push(this)}
      send(data:string|ArrayBufferLike|Blob|ArrayBufferView){if(w.hold&&typeof data==='string'&&JSON.parse(data).method==='stream.subscribe'){w.held.push([this,data]);return}super.send(data)}
    };
    w.release=()=>{w.hold=false;for(const [socket,data] of w.held.splice(0))socket.send(data)};
  });
  await page.goto(url);await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential').fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
  await page.getByRole('button',{name:'Groups & scenes',exact:true}).click();
  await page.getByLabel('Group name',{exact:true}).fill('Kept question');
  await page.getByLabel('Emulated switch ·').check();await page.getByRole('button',{name:'Create group',exact:true}).click();
  const group=page.getByRole('article',{name:'Group Kept question'});await expect(group.getByText('1/1 members confirmed',{exact:false})).toBeVisible();
  await page.getByLabel('Group name',{exact:true}).fill('Unsaved draft');
  await group.getByRole('button',{name:'Remove group',exact:true}).click();
  const confirm=group.getByRole('button',{name:'Confirm removal',exact:true});await expect(confirm).toBeVisible();
  const live=page.getByLabel('Live updates from zeesm',{exact:true});await expect(live).toHaveText('Live updates on');
  await page.evaluate(()=>{const w=window as any;w.hold=true;w.testSockets.at(-1).close()});
  // The second connection is open and waits for its inventory snapshot (live feeds take none).
  await expect(live).toHaveText('Connecting to zeesm…');
  await expect.poll(()=>page.evaluate(()=>(window as any).held.filter(([,data]:[unknown,string])=>JSON.parse(data).params?.snapshot!==false).length)).toBe(1);
  await expect(page.getByRole('main').getByText('Loading…',{exact:true})).toHaveCount(0);
  await expect(confirm).toBeVisible();
  await page.evaluate(()=>(window as any).release());
  await expect(live).toHaveText('Live updates on');
  expect(await page.evaluate(()=>(window as any).testSockets.length)).toBe(2);
  await expect(confirm).toBeVisible();await expect(page.getByLabel('Group name',{exact:true})).toHaveValue('Unsaved draft');
  await confirm.click();await removed(page,group,'Group removed.');
});

test('binding creation, readback and removal',async({page})=>{
  test.setTimeout(120000);
  await page.goto(url);await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential').fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
  await page.getByRole('button',{name:'Groups & scenes',exact:true}).click();await page.getByRole('button',{name:'Direct control',exact:true}).click();
  await page.getByLabel('Binding source').selectOption({label:'Emulated switch · output'});
  await page.getByLabel('Binding destination').selectOption({label:'Emulated temperature · temperature'});
  await page.getByLabel('Cluster ID').fill('6');await page.getByRole('button',{name:'Create binding',exact:true}).click();
  const binding=page.getByRole('article',{name:'Binding Emulated switch · output to Emulated temperature · temperature, cluster 6'});
  await expect(binding.getByText('confirmed',{exact:true})).toBeVisible();
  await verified(page,binding,'Verify binding');await expect(binding.getByText('confirmed',{exact:true})).toBeVisible();
  await binding.getByRole('button',{name:'Remove binding'}).click();await binding.getByRole('button',{name:'Confirm removal'}).click();await removed(page,binding,'Binding removed.');
});

test('host scene stores values, recalls commands and removes configuration',async({page})=>{
  test.setTimeout(120000);
  await page.goto(url);await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential').fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();await page.getByRole('button',{name:'Groups & scenes',exact:true}).click();await page.getByRole('button',{name:'Scenes',exact:true}).click();
  await page.getByLabel('Scene name',{exact:true}).fill('Evening');await page.getByLabel('Scene execution').selectOption('host');await page.getByLabel('Emulated switch · output',{exact:true}).check();await page.getByLabel('Scene value Emulated switch · output').selectOption('on');await page.getByRole('button',{name:'Save scene',exact:true}).click();
  const scene=page.getByRole('article',{name:'Scene Evening'});await expect(scene.getByText('confirmed',{exact:true})).toBeVisible();await scene.getByRole('button',{name:'Recall scene'}).click();await page.getByRole('button',{name:'Devices',exact:true}).click();await expect(page.getByRole('button',{name:'Turn Emulated switch off'})).toBeVisible();
  await page.getByRole('button',{name:'Groups & scenes',exact:true}).click();await page.getByRole('button',{name:'Scenes',exact:true}).click();await scene.getByRole('button',{name:'Edit scene'}).click();await page.getByLabel('Scene value Emulated switch · output').selectOption('off');await page.getByRole('button',{name:'Save scene',exact:true}).click();await expect(scene.getByText('Emulated switch · output: Off',{exact:true})).toBeVisible();await scene.getByRole('button',{name:'Recall scene'}).click();await page.getByRole('button',{name:'Devices',exact:true}).click();await expect(page.getByRole('button',{name:'Turn Emulated switch on'})).toBeVisible();
  await page.getByRole('button',{name:'Groups & scenes',exact:true}).click();await page.getByRole('button',{name:'Scenes',exact:true}).click();await scene.getByRole('button',{name:'Remove scene'}).click();await scene.getByRole('button',{name:'Confirm removal'}).click();await removed(page,scene,'Scene removed.');
});

test('profile assignment clears old observations and restores automatic matching',async({page})=>{
  await page.goto(url);await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential').fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
  await page.getByRole('button',{name:'Emulated switch',exact:true}).click();await deviceView(page,'Maintenance');
  await page.getByLabel('Device profile',{exact:true}).selectOption('standard.on_off');await page.getByRole('button',{name:'Apply profile',exact:true}).click();
  await expect(page.getByLabel('Device profile',{exact:true})).toHaveValue('standard.on_off');await expect(page.getByRole('button',{name:'Apply profile',exact:true})).toBeDisabled();
  await page.getByRole('button',{name:'← All devices',exact:true}).click();const card=page.locator('article').filter({has:page.getByRole('button',{name:'Emulated switch',exact:true})});await expect(card.locator('.unknown-switch')).toBeVisible();
  await page.getByRole('button',{name:'Emulated switch',exact:true}).click();await deviceView(page,'Advanced');await page.getByRole('button',{name:'Read current state'}).click();await expect(page.locator('pre').filter({hasText:'"quality": "known"'})).toBeVisible();
  // The address names the device and its view, so a reload reopens it without a false removal notice.
  await page.reload();await expect(page.getByRole('button',{name:'Read current state'})).toBeVisible();await expect(page.getByText('The device is no longer in this inventory.',{exact:true})).toHaveCount(0);
  await deviceView(page,'Maintenance');await expect(page.getByLabel('Device profile',{exact:true})).toHaveValue('standard.on_off');await expect(page.getByText('The device is no longer in this inventory.',{exact:true})).toHaveCount(0);
  await page.getByLabel('Device profile',{exact:true}).selectOption('');await page.getByRole('button',{name:'Apply profile',exact:true}).click();await expect(page.getByRole('button',{name:'Apply profile',exact:true})).toBeDisabled();await expect(page.getByLabel('Device profile',{exact:true})).toHaveValue('');
  await page.screenshot({path:'test-results/profile-assignment.png',fullPage:true});
});

test('unknown API routes and malformed bodies return API errors with UI enabled',async({page})=>{
  await page.goto(url);await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential').fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
  const result=await page.evaluate(async()=>{const unknown=await fetch('/api/v1/not/a/route');const session=await(await fetch('/api/v1/session')).json();const malformed=await fetch('/api/v1/operations',{method:'POST',headers:{'Content-Type':'application/json','X-CSRF-Token':session.csrf_token},body:'{}'});return {unknown:{status:unknown.status,type:unknown.headers.get('content-type'),body:await unknown.json()},malformed:{status:malformed.status,body:await malformed.json()}}});
  expect(result.unknown.status).toBe(404);expect(result.unknown.type).toContain('application/json');expect(result.unknown.body.code).toBe('not_found');expect(result.malformed.status).toBe(422);expect(result.malformed.body.code).toBe('invalid_request');
});

test('a credential without read sees only User settings and makes no request it may not make',async({page})=>{
 const denied:string[]=[];page.on('response',r=>{const path=new URL(r.url()).pathname;if(path.startsWith('/api/v1/')&&r.status()===403)denied.push(path)});
 await page.goto(url+'/#/devices');await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential').fill(controllerToken);await page.getByRole('button',{name:'Connect',exact:true}).click();
 const menu=page.getByRole('navigation',{name:'Main navigation'});
 await expect(page.getByRole('heading',{name:'User settings',exact:true})).toBeVisible();await expect(menu.getByRole('button')).toHaveText(['User settings']);
 await expect(page.getByRole('heading',{name:'Appearance',exact:true})).toBeVisible();await expect(page).toHaveURL(/#\/settings$/);
 await page.reload();await expect(page.getByRole('heading',{name:'User settings',exact:true})).toBeVisible();await expect(menu.getByRole('button')).toHaveText(['User settings']);
 // Going back to the address it was opened with, which names Devices, keeps User settings.
 await page.goBack();await expect(page).toHaveURL(/#\/devices$/);
 await expect(page.getByRole('heading',{name:'User settings',exact:true})).toBeVisible();await expect(page.getByRole('heading',{name:'Appearance',exact:true})).toBeVisible();
 expect(denied).toEqual([]);
});
