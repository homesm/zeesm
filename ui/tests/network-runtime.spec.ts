import {test,expect} from '@playwright/test';
import {spawn,type ChildProcess} from 'node:child_process';
import {mkdtemp,writeFile,rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {randomBytes} from 'node:crypto';
import {stopChildren} from './processes';
const children:ChildProcess[]=[],token=randomBytes(32).toString('hex'),url='http://127.0.0.1:18826';
const first='fdc49662-98a4-47ed-a3ed-8dbd045c3e2d',second='238c6b73-b77d-4a51-bd71-4f8812954fbf';
let directory='';
// Later tests build on networks and radios set up by earlier ones in the same daemon.
test.describe.configure({mode:'serial'});
// Stop drains for up to 10 s and then gives the coordinator snapshot up to 30 s (app_network_runtime.rs).
const stopBound={timeout:45000};
test.beforeAll(async()=>{
  directory=await mkdtemp(join(tmpdir(),'zeesm-networks-ui-'));
  await writeFile(join(directory,'token'),token,{mode:0o600});
  const config=[
    'schema_version=1', 'data_dir='+JSON.stringify(join(directory,'data')),
    '[api]','unix_socket=""','listen="127.0.0.1:18826"','token_file='+JSON.stringify(join(directory,'token')),
    '[ui]','enabled=true','assets_dir='+JSON.stringify(resolve('dist')),
    '[[networks]]','id="'+first+'"','name="Living room network"','backend="emulator"','transport="tcp:127.0.0.1:19116"','mode="attach"',
    '[[networks]]','id="'+second+'"','name="Workshop network"','backend="emulator"','transport="tcp:127.0.0.1:19117"','mode="attach"','autostart=false'
  ].join('\n');
  await writeFile(join(directory,'config.toml'),config);
  children.push(spawn('../target/debug/zeesm-emulator',['--listen','127.0.0.1:19116','--network-id',first,'--delay-ms','1500','--devices','16'],{stdio:'inherit'}));
  children.push(spawn('../target/debug/zeesm-emulator',['--listen','127.0.0.1:19117','--network-id',second],{stdio:'inherit'}));
  children.push(spawn('../target/debug/zeesm',['serve','--config',join(directory,'config.toml')],{stdio:'inherit'}));
  await expect.poll(async()=>{try{return (await(await fetch(url+'/api/v1/resources',{headers:{Authorization:'Bearer '+token}})).json()).items?.length}catch{return 0}}).toBe(16);
  const names=['Desk lamp','Office temperature','Ceiling light','Hall temperature','Floor lamp','Kitchen temperature','Porch light','Porch temperature','Shelf lamp','Bedroom temperature','Dining light','Workshop temperature','Entry light','Pantry temperature','Reading lamp','Lounge temperature'];
  const devices=(await(await fetch(url+'/api/v1/resources',{headers:{Authorization:'Bearer '+token}})).json()).items;
  for(let i=0;i<devices.length;i++){const d=devices[i];const response=await fetch(url+'/api/v1/operations',{method:'POST',headers:{Authorization:'Bearer '+token,'Content-Type':'application/json'},body:JSON.stringify({request_id:crypto.randomUUID(),admit_before:new Date(Date.now()+30000).toISOString(),target:{kind:'resource',id:d.id},action:'device.rename',arguments:{name:names[i]},expected_revision:d.revision})});if(!response.ok)throw Error('Cannot name map fixture');}
});
test.afterAll(async()=>{await stopChildren(children);if(directory)await rm(directory,{recursive:true,force:true})});
test('independent coordinator controls show progress, preserve devices and leave the other network running',async({page})=>{
  test.setTimeout(120000);
  const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));
  await page.setViewportSize({width:1440,height:1050});
  await page.goto(url);await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
  await page.getByRole('button',{name:'Networks',exact:true}).click();
  const living=page.getByRole('article',{name:'Living room network'}), workshop=page.getByRole('article',{name:'Workshop network'});
  await expect(living.locator('.badge')).toHaveText('Running');await expect(workshop.locator('.badge')).toHaveText('Stopped');
  // State badges share one set of colours: running green, stopped grey, with a dot in the text colour.
  await expect(living.locator('.badge')).toHaveClass('badge status success');await expect(workshop.locator('.badge')).toHaveClass('badge status');
  const rgb=(hex:string)=>`rgb(${[1,3,5].map(i=>parseInt(hex.slice(i,i+2),16)).join(', ')})`;
  const running=await living.locator('.badge').evaluate(e=>({color:getComputedStyle(e).color,dot:getComputedStyle(e,'::before').backgroundColor,green:getComputedStyle(e).getPropertyValue('--success').trim()}));
  expect(running.color).toBe(rgb(running.green));expect(running.dot).toBe(running.color);
  // A stopped network has no observed channel, firmware or Zigbee version yet.
  await expect(workshop.locator('dd').filter({hasText:/^Unknown$/})).toHaveCount(3);
  await workshop.getByRole('button',{name:'Start network',exact:true}).click();
  await expect(workshop.locator('.badge')).toHaveText('Running');
  await expect(workshop.getByText('Disabled',{exact:true})).toBeVisible();
  await living.getByRole('button',{name:'Stop network',exact:true}).click();
  await expect(living.getByRole('status')).toContainText('draining');
  await expect(living.getByRole('button',{name:'Restart network',exact:true})).toBeDisabled();
  await page.screenshot({path:'test-results/network-runtime-progress.png',fullPage:true});
  await expect(living.locator('.badge')).toHaveText('Stopped',stopBound);
  await expect(workshop.locator('.badge')).toHaveText('Running');
  await expect(living.getByLabel('Recovery checkpoint')).toContainText('Coordinator snapshot saved');
  await expect(living.getByRole('button',{name:'Open pairing for 1 minute'})).toBeDisabled();
  await page.screenshot({path:'test-results/network-runtime-stopped.png',fullPage:true});
  await living.getByRole('button',{name:'Start network',exact:true}).click();
  await expect(living.locator('.badge')).toHaveText('Running');
  await living.getByRole('button',{name:'Restart network',exact:true}).click();
  await expect(living.locator('.badge.status.warning')).toHaveText('Stopping');
  await expect(living.locator('.badge')).toHaveText('Running',stopBound);
  await expect(workshop.locator('.badge')).toHaveText('Running');
  await page.screenshot({path:'test-results/network-runtime-ready.png',fullPage:true});
  await page.setViewportSize({width:390,height:844});
  expect(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth)).toBe(true);
  await page.getByRole('button',{name:'Devices',exact:true}).click();
  const resources=await(await fetch(url+'/api/v1/resources',{headers:{Authorization:'Bearer '+token}})).json();
  expect(resources.items.length).toBe(18);expect(errors).toEqual([]);
});

test('networks and physical coordinators have separate editors and spare radios stay unassigned',async({page})=>{
  test.setTimeout(45000);
  await page.setViewportSize({width:1440,height:1100});
  await page.goto(url);await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
  await page.getByRole('button',{name:'Networks',exact:true}).click();
  const epoch=(await(await fetch(url+'/api/v1/info',{headers:{Authorization:'Bearer '+token}})).json()).epoch;
  await page.getByRole('button',{name:'Coordinators',exact:true}).click();
  await expect(page.getByRole('article',{name:'Living room network radio'})).toBeVisible();
  await page.getByRole('button',{name:'Add coordinator',exact:true}).click();
  const radio=page.getByRole('region',{name:'Coordinator settings'});
  await radio.getByRole('combobox',{name:'Your coordinator',exact:true}).selectOption('network');
  await radio.getByLabel('Coordinator name',{exact:true}).fill('Spare workshop radio');
  await radio.getByRole('combobox',{name:'Radio driver',exact:true}).selectOption('emulator');
  await radio.getByLabel('Coordinator IP address and port',{exact:true}).fill('127.0.0.1:19118');
  await radio.getByRole('button',{name:'Validate settings'}).click();await expect(radio.getByText('Settings ready to save')).toBeVisible();
  await page.screenshot({path:'test-results/coordinator-registry-editor.png',fullPage:true});
  await radio.getByRole('button',{name:'Save coordinator'}).click();
  await expect(radio.getByText('Coordinator settings saved. Other running networks remain connected.')).toBeVisible();
  await radio.getByRole('button',{name:'Close editor'}).click();
  await expect(page.getByRole('article',{name:'Spare workshop radio'}).locator('.badge')).toHaveText('Not in use');
  await page.screenshot({path:'test-results/coordinator-registry.png',fullPage:true});
  await page.getByRole('button',{name:'Network list',exact:true}).click();
  await page.getByRole('button',{name:'Add network',exact:true}).click();
  const network=page.getByRole('region',{name:'Network settings'});
  await network.getByLabel('Network name',{exact:true}).fill('Garden network');
  await network.getByRole('button',{name:'Validate settings'}).click();await expect(network.getByText('Settings ready to save')).toBeVisible();
  await network.getByRole('button',{name:'Save network'}).click();await expect(network.getByRole('status')).toContainText('succeeded');
  await network.getByRole('button',{name:'Close editor'}).click();
  const garden=page.getByRole('article',{name:'Garden network'});
  await expect(garden.locator('.badge')).toHaveText('Stopped');await expect(garden.getByRole('button',{name:'Start network',exact:true})).toBeDisabled();
  await garden.getByRole('button',{name:'Edit network',exact:true}).click();
  await network.getByRole('combobox',{name:'Assigned coordinator'}).selectOption({label:'Spare workshop radio · not in use'});
  await network.getByRole('button',{name:'Validate settings'}).click();await expect(network.getByText('Settings ready to save')).toBeVisible();
  await page.screenshot({path:'test-results/network-assignment-editor.png',fullPage:true});
  await network.getByRole('button',{name:'Save network'}).click();await expect(network.getByRole('status')).toContainText('succeeded');
  await network.getByRole('button',{name:'Close editor'}).click();
  await expect(garden.getByText('Spare workshop radio',{exact:true})).toBeVisible();
  await expect(garden.getByRole('button',{name:'Start network',exact:true})).toBeEnabled();
  await expect(page.getByRole('article',{name:'Living room network'}).locator('.badge')).toHaveText('Running');
  expect((await(await fetch(url+'/api/v1/info',{headers:{Authorization:'Bearer '+token}})).json()).epoch).toBe(epoch);
  await page.screenshot({path:'test-results/networks-separated.png',fullPage:true});
  await page.setViewportSize({width:390,height:844});
  expect(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth)).toBe(true);
  await page.screenshot({path:'test-results/networks-separated-mobile.png',fullPage:true});
});

test('network map scans on request, shows observed mesh links and remains usable on mobile',async({page})=>{
  test.setTimeout(90000);
  const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));
  let scans=0;page.on('request',r=>{if(r.method()==='POST'&&r.url().endsWith('/operations')&&r.postData()?.includes('network.map.scan'))scans++});
  await page.setViewportSize({width:1440,height:1100});
  await page.goto(url);await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
  await page.getByRole('button',{name:'Networks',exact:true}).click();
  await page.getByRole('article',{name:'Living room network'}).getByRole('button',{name:'View network map',exact:true}).click();
  const map=page.getByRole('region',{name:'Network map'});
  await expect(map.getByText(/No scan saved yet/)).toBeVisible();expect(scans).toBe(0);
  // Hold the post-scan reload so the finished scan and the reload overlap, as on a busy host.
  // The page aborts a reload it no longer needs, so a held request may already be gone.
  await page.route('**/topology?*',async route=>{await new Promise(r=>setTimeout(r,1500));await route.continue().catch(()=>{})});
  await map.getByRole('button',{name:'Refresh map',exact:true}).click();
  await expect(map.getByRole('status')).toContainText('Scan succeeded');
  await expect(map.getByRole('status')).toContainText('Loading saved observations.');
  await page.unroute('**/topology?*');
  await expect(map.getByRole('status')).toHaveText('Scan succeeded');
  await expect(map.getByText(/17 nodes · 20 directional/)).toBeVisible();
  await expect(map.getByText(/Partial mesh observations/)).toBeVisible();
  await page.screenshot({path:'test-results/network-map-desktop.png',fullPage:true});
  await map.getByLabel('Find a device').fill('Desk lamp');
  await map.getByLabel('Select a node').selectOption({label:(await map.getByLabel('Select a node').locator('option').allTextContents()).find(s=>s.startsWith('Desk lamp'))!});
  await expect(map.getByRole('table').getByText('Desk lamp').first()).toBeVisible();
  await page.screenshot({path:'test-results/network-map-device.png',fullPage:true});
  await map.getByLabel('Find a device').fill('');
  await page.setViewportSize({width:390,height:844});
  expect(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth)).toBe(true);
  await page.screenshot({path:'test-results/network-map-mobile.png',fullPage:true});
  await map.getByRole('button',{name:'Back to networks',exact:true}).click();
  await page.getByRole('article',{name:'Living room network'}).getByRole('button',{name:'Stop network',exact:true}).click();
  await expect(page.getByRole('article',{name:'Living room network'}).locator('.badge')).toHaveText('Stopped',stopBound);
  await page.getByRole('article',{name:'Living room network'}).getByRole('button',{name:'View network map',exact:true}).click();
  await expect(map.getByRole('button',{name:'Refresh map',exact:true})).toBeDisabled();
  await expect(map.getByText(/Stale/)).toBeVisible();
  await expect(map.getByText(/17 nodes · 20 directional/)).toBeVisible();expect(scans).toBe(1);expect(errors).toEqual([]);
});


test('native Ember and ESPZB coordinator selections validate without starting a spare radio',async({page})=>{
  await page.setViewportSize({width:1440,height:1100});await page.goto(url);await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
  await page.getByRole('button',{name:'Networks',exact:true}).click();await page.getByRole('button',{name:'Coordinators',exact:true}).click();await page.getByRole('button',{name:'Add coordinator',exact:true}).click();
  const editor=page.getByRole('region',{name:'Coordinator settings'});await editor.getByRole('combobox',{name:'Your coordinator',exact:true}).selectOption('network');await editor.getByLabel('Coordinator name',{exact:true}).fill('ESPZB workshop radio');
  await editor.getByRole('combobox',{name:'Radio driver',exact:true}).selectOption('espzb');await editor.getByLabel('Coordinator IP address and port',{exact:true}).fill('192.0.2.20:6638');
  await editor.getByRole('button',{name:'Validate settings'}).click();await expect(editor.getByText('Settings ready to save')).toBeVisible();await page.screenshot({path:'test-results/coordinator-espzb.png',fullPage:true});
  await editor.getByLabel('Coordinator name',{exact:true}).fill('Ember living room radio');await editor.getByRole('combobox',{name:'Radio driver',exact:true}).selectOption('ember');
  await editor.getByRole('button',{name:'Validate settings'}).click();await expect(editor.getByText('Settings ready to save')).toBeVisible();await page.screenshot({path:'test-results/coordinator-ember.png',fullPage:true});
  await editor.getByRole('button',{name:'Close editor'}).click();
});


test('a known multi-radio model adds one coordinator and radios at one address combine without stopping networks',async({page})=>{
  test.setTimeout(60000);
  const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));
  await page.setViewportSize({width:1440,height:1100});await page.goto(url);await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
  await page.getByRole('button',{name:'Networks',exact:true}).click();await page.getByRole('button',{name:'Coordinators',exact:true}).click();
  await page.getByRole('button',{name:'Add coordinator',exact:true}).click();
  const editor=page.getByRole('region',{name:'Coordinator settings'});
  await page.screenshot({path:'test-results/coordinator-type-empty.png',fullPage:true});
  await editor.getByRole('combobox',{name:'Your coordinator',exact:true}).selectOption('smlight-slzb-ultima3');
  await expect(editor.getByLabel('Coordinator name',{exact:true})).toHaveValue('SMLIGHT SLZB-Ultima3');
  await expect(editor.getByText('SMLIGHT SLZB-Ultima3 has 2 radios. Each one can run its own Zigbee network.')).toBeVisible();
  await editor.getByLabel('IP address or host name',{exact:true}).fill('192.0.2.30');
  await page.screenshot({path:'test-results/coordinator-model-ultima3.png',fullPage:true});
  await editor.getByText('Advanced radio settings',{exact:true}).click();
  await expect(editor.getByRole('group',{name:'Radio CC2674P10'}).getByLabel('Port',{exact:true})).toHaveValue('7638');
  await expect(editor.getByRole('group',{name:'Radio EFR32MG24'}).getByLabel('Port',{exact:true})).toHaveValue('6638');
  await expect(editor.getByRole('group',{name:'Radio EFR32MG24'}).getByRole('combobox',{name:'Radio driver',exact:true})).toHaveValue('ember');
  await page.screenshot({path:'test-results/coordinator-model-radios.png',fullPage:true});
  await editor.getByRole('button',{name:'Validate settings'}).click();await expect(editor.getByText('Settings ready to save')).toBeVisible();
  await editor.getByRole('button',{name:'Save coordinator'}).click();
  await expect(editor.getByText('Coordinator settings saved. Other running networks remain connected.')).toBeVisible();
  await editor.getByRole('button',{name:'Close editor'}).click();
  const ultima=page.getByRole('article',{name:'SMLIGHT SLZB-Ultima3'});
  await expect(ultima.getByRole('list',{name:'Radios'}).getByRole('listitem')).toHaveCount(2);
  await expect(ultima.getByText('tcp:192.0.2.30:6638',{exact:true})).toBeVisible();
  const saved=(await(await fetch(url+'/api/v1/configuration',{headers:{Authorization:'Bearer '+token}})).json()).configuration.coordinators;
  expect(saved.find((c:any)=>c.name==='SMLIGHT SLZB-Ultima3').radios.map((r:any)=>[r.name,r.backend,r.transport])).toEqual([['CC2674P10','znp','tcp:192.0.2.30:7638'],['EFR32MG24','ember','tcp:192.0.2.30:6638']]);
  // The emulator radios all listen on 127.0.0.1, so the page offers to combine them.
  const epoch=(await(await fetch(url+'/api/v1/info',{headers:{Authorization:'Bearer '+token}})).json()).epoch;
  const notice=page.getByRole('note');
  await expect(notice).toContainText('use the same address 127.0.0.1');
  await page.screenshot({path:'test-results/coordinator-combine-offer.png',fullPage:true});
  await notice.getByRole('button',{name:'Combine into one coordinator',exact:true}).click();
  const combined=page.getByRole('article',{name:'Living room network radio'});
  await expect(combined.getByRole('list',{name:'Radios'}).getByRole('listitem')).toHaveCount(3);
  await expect(page.getByRole('note')).toHaveCount(0);
  await expect(page.getByRole('article',{name:'Spare workshop radio'})).toHaveCount(0);
  await page.screenshot({path:'test-results/coordinator-combined.png',fullPage:true});
  await page.getByRole('button',{name:'Network list',exact:true}).click();
  await expect(page.getByRole('article',{name:'Workshop network'}).locator('.badge')).toHaveText('Running');
  expect((await(await fetch(url+'/api/v1/info',{headers:{Authorization:'Bearer '+token}})).json()).epoch).toBe(epoch);
  await page.getByRole('article',{name:'Garden network'}).getByRole('button',{name:'Edit network',exact:true}).click();
  await expect(page.getByRole('region',{name:'Network settings'}).getByRole('combobox',{name:'Assigned coordinator'}).locator('option',{hasText:'SMLIGHT SLZB-Ultima3 · EFR32MG24'})).toHaveCount(1);
  await page.getByRole('region',{name:'Network settings'}).getByRole('button',{name:'Close editor'}).click();
  await page.getByRole('button',{name:'Diagnostics',exact:true}).click();
  const card=page.getByRole('article',{name:'Coordinator SMLIGHT SLZB-Ultima3'});
  await expect(card.getByRole('heading',{name:'CC2674P10'})).toBeVisible();await expect(card.getByRole('heading',{name:'EFR32MG24'})).toBeVisible();
  await expect(page.getByLabel('Coordinators overview',{exact:true}).getByText('CC2674P10: No Zigbee network · EFR32MG24: No Zigbee network',{exact:true})).toBeVisible();
  await page.getByRole('region',{name:'Coordinators',exact:true}).screenshot({path:'test-results/runtime-coordinators-radios.png'});
  await page.setViewportSize({width:390,height:844});expect(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth)).toBe(true);
  await page.getByRole('region',{name:'Coordinators',exact:true}).screenshot({path:'test-results/runtime-coordinators-radios-mobile.png'});
  expect(errors).toEqual([]);
});

test('recovery policy changes live and survives editor reload without interrupting the network',async({page})=>{
  await page.setViewportSize({width:1440,height:1100});await page.goto(url);await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
  await page.getByRole('button',{name:'Networks',exact:true}).click();
  const card=page.getByRole('article',{name:'Workshop network'});
  await card.getByRole('button',{name:'Edit network',exact:true}).click();
  const editor=page.getByRole('region',{name:'Network settings'});
  await expect(editor.getByLabel('Blank coordinator recovery')).toHaveValue('restore_blank');
  await editor.getByLabel('Blank coordinator recovery').selectOption('manual');
  await editor.getByRole('button',{name:'Validate settings'}).click();await expect(editor.getByText('Settings ready to save')).toBeVisible();
  await page.screenshot({path:'test-results/network-recovery-policy.png',fullPage:true});
  await editor.getByRole('button',{name:'Save network'}).click();await expect(editor.getByRole('status')).toContainText('succeeded');
  await editor.getByRole('button',{name:'Close editor'}).click();await expect(card.locator('.badge')).toHaveText('Running');
  await card.getByRole('button',{name:'Edit network',exact:true}).click();await expect(editor.getByLabel('Blank coordinator recovery')).toHaveValue('manual');
  await page.setViewportSize({width:390,height:844});expect(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth)).toBe(true);
});


test('the host stack driver stays off until a coordinator that uses it is saved',async({page})=>{
  const before=(await(await fetch(url+'/api/v1/configuration',{headers:{Authorization:'Bearer '+token}})).json());
  test.skip(!before.network_options.drivers.some((d:any)=>d.id==='zhs'&&d.compiled),'this build has no host stack');
  expect(before.configuration.host_stack).toBeUndefined();
  const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));
  await page.setViewportSize({width:1440,height:1100});await page.goto(url);await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
  await page.getByRole('button',{name:'Networks',exact:true}).click();await page.getByRole('button',{name:'Coordinators',exact:true}).click();await page.getByRole('button',{name:'Add coordinator',exact:true}).click();
  const editor=page.getByRole('region',{name:'Coordinator settings'});await editor.getByRole('combobox',{name:'Your coordinator',exact:true}).selectOption('network');await editor.getByLabel('Coordinator name',{exact:true}).fill('RCP stick');
  const driver=editor.getByRole('combobox',{name:'Radio driver',exact:true});
  await expect(driver.getByRole('option',{name:'ZigbeeHostStack (Spinel RCP) (off)',exact:true})).toBeEnabled();
  await driver.selectOption('zhs');await editor.getByLabel('Coordinator IP address and port',{exact:true}).fill('192.0.2.40:6638');
  await expect(editor.getByText('ZigbeeHostStack is off. Saving this coordinator turns it on; it runs only for radios that use it.')).toBeVisible();
  await page.screenshot({path:'test-results/coordinator-zhs-off.png',fullPage:true});
  await editor.getByRole('button',{name:'Validate settings'}).click();await expect(editor.getByText('Settings ready to save')).toBeVisible();
  await editor.getByRole('button',{name:'Save coordinator'}).click();
  await expect(editor.getByText('Coordinator settings saved. Other running networks remain connected.')).toBeVisible();
  await expect(editor.getByText('ZigbeeHostStack is off.',{exact:false})).toHaveCount(0);
  await expect(driver.getByRole('option',{name:'ZigbeeHostStack (Spinel RCP)',exact:true})).toBeAttached();
  await editor.getByRole('button',{name:'Close editor'}).click();
  const after=(await(await fetch(url+'/api/v1/configuration',{headers:{Authorization:'Bearer '+token}})).json()).configuration;
  expect(after.host_stack).toEqual({enabled:true});
  const stick=after.coordinators.find((c:any)=>c.name==='RCP stick');
  expect([stick.backend??stick.radios?.[0].backend,stick.transport??stick.radios?.[0].transport]).toEqual(['zhs','tcp:192.0.2.40:6638']);
  // Nothing of it runs for the other networks: they stay as they were.
  await expect(page.getByRole('article',{name:'RCP stick'})).toBeVisible();
  expect(errors).toEqual([]);
});
