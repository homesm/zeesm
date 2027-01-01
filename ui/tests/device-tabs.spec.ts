import {test,expect,type Page} from '@playwright/test';
import {spawn,spawnSync,type ChildProcess} from 'node:child_process';
import {mkdtemp,writeFile,readFile,rm} from 'node:fs/promises';
import {createServer,type Server} from 'node:http';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {randomBytes} from 'node:crypto';
import {stopChildren} from './processes';

// The device page's views: Overview, Settings, Maintenance, Advanced and Device support. The running network's
// switch has everyday readings and controls next to two generic clusters (Identify and Poll
// Control); the second network ran once, then stopped and was stored on disk with its plug.
const children:ChildProcess[]=[],token=randomBytes(32).toString('hex'),url='http://127.0.0.1:18971';
const living='fdc49662-98a4-47ed-a3ed-8dbd045c3e2d',workshop='6d0d3c0e-62b5-4b7e-9b0d-6c1f6f0a2e51';
const headers={Authorization:'Bearer '+token,'Content-Type':'application/json'};
let directory='',source:Server|undefined;
async function get(path:string){return (await fetch(url+'/api/v1/'+path,{headers})).json()}
async function operate(target:{kind:string;id:string},action:string,args:Record<string,unknown>,revision:string){
  const response=await fetch(url+'/api/v1/operations',{method:'POST',headers,body:JSON.stringify({request_id:crypto.randomUUID(),admit_before:new Date(Date.now()+30000).toISOString(),target,action,arguments:args,expected_revision:revision,timeout_ms:30000})});
  expect(response.status).toBe(202);
  const receipt=await response.json();
  await expect.poll(async()=>(await get('operations/'+receipt.operation_id)).status,{timeout:45000}).toBe('succeeded');
}
test.beforeAll(async()=>{
  test.setTimeout(120000);
  // Language packs come from a local source, as from a release host.
  const generated=spawnSync(process.execPath,['scripts/i18n.mjs','index'],{encoding:'utf8'});expect(generated.status,generated.stderr).toBe(0);
  source=createServer(async(request,response)=>{const name=(request.url||'').replace(/^\/packs\//,'');if(!/^[A-Za-z-]+\.json$/.test(name)){response.writeHead(404).end();return;}try{response.writeHead(200,{'content-type':'application/json'}).end(await readFile(join('dist-languages',name)));}catch{response.writeHead(404).end();}});
  await new Promise<void>(done=>source!.listen(19273,'127.0.0.1',done));
  directory=await mkdtemp(join(tmpdir(),'zeesm-device-tabs-ui-'));
  await writeFile(join(directory,'token'),token,{mode:0o600});
  await writeFile(join(directory,'config.toml'),[
    'schema_version=1','data_dir='+JSON.stringify(join(directory,'data')),
    '[api]','unix_socket=""','listen="127.0.0.1:18971"','token_file='+JSON.stringify(join(directory,'token')),
    '[ui]','enabled=true','assets_dir='+JSON.stringify(resolve('dist')),'language_packs_url="http://127.0.0.1:19273/packs/"',
    '[[networks]]','id="'+living+'"','name="Living room network"','backend="emulator"','transport="tcp:127.0.0.1:19271"','mode="attach"',
    '[[networks]]','id="'+workshop+'"','name="Workshop network"','backend="emulator"','transport="tcp:127.0.0.1:19272"','mode="attach"','autostart=false'
  ].join('\n'));
  children.push(spawn('../target/debug/zeesm-emulator',['--listen','127.0.0.1:19271','--network-id',living,'--devices','2','--standard-capabilities','--extra-clusters','0003,0020'],{stdio:'inherit'}));
  children.push(spawn('../target/debug/zeesm-emulator',['--listen','127.0.0.1:19272','--network-id',workshop,'--devices','1'],{stdio:'inherit'}));
  // A stopped network is stored after five idle seconds instead of five minutes.
  children.push(spawn('../target/debug/zeesm',['serve','--config',join(directory,'config.toml')],{stdio:'inherit',env:{...process.env,ZEESM_TEST_SAVE_AFTER_SECONDS:'5'}}));
  await expect.poll(async()=>{try{return (await get('resources')).items?.length}catch{return 0}},{timeout:30000}).toBe(2);
  await operate({kind:'network',id:workshop},'network.start',{},(await get('networks/'+workshop)).revision);
  await expect.poll(async()=>(await get('resources')).items.length,{timeout:30000}).toBe(3);
  const plug=(await get('resources')).items.find((resource:any)=>resource.network_id===workshop);
  await operate({kind:'resource',id:plug.id},'device.settings',{name:'Workshop plug'},plug.revision);
  await operate({kind:'network',id:workshop},'network.stop',{},(await get('networks/'+workshop)).revision);
  await expect.poll(async()=>(await get('networks/'+workshop)).saved,{timeout:30000}).toBe(true);
  const installed=await fetch(url+'/api/v1/ui/languages/de',{method:'PUT',headers});expect(installed.status).toBe(200);
});
test.afterAll(async()=>{await stopChildren(children);source?.close();if(directory)await rm(directory,{recursive:true,force:true})});

async function signIn(page:Page){
  await page.goto(url);await page.getByRole('button',{name:'Sign in with an API credential'}).click();await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
}
const fits=(page:Page)=>page.evaluate(()=>document.documentElement.scrollWidth<=window.innerWidth);
const switchId=async()=>(await get('resources')).items.find((resource:any)=>resource.name==='Emulated switch').id as string;

test('the device page opens on Overview and keeps settings, maintenance and raw details in their own views',async({page})=>{
  test.setTimeout(90000);
  const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));
  await page.setViewportSize({width:1440,height:1100});
  await signIn(page);
  await page.getByRole('button',{name:'Emulated switch',exact:true}).click();
  const views=page.getByRole('group',{name:'Views of Emulated switch'}),view=(name:string)=>views.getByRole('button',{name,exact:true});
  const main=page.getByRole('main'),sections=main.getByRole('heading',{level:2});
  await expect(views.getByRole('button')).toHaveText(['Overview','Settings','Maintenance','Advanced','Device support']);
  await expect(view('Overview')).toHaveAttribute('aria-current','page');
  // No profile or device table describes the emulated switch, so Device support can be opened.
  await expect(view('Device support')).toBeEnabled();
  await expect(page).toHaveURL(/#\/devices\/[0-9a-f-]{36}$/);
  // Above the views: the way back, the device's manufacturer and model, and its availability.
  const identity=page.locator('.device-page-heading');
  await expect(identity.getByRole('button',{name:'← All devices',exact:true})).toBeVisible();
  await expect(identity).toContainText('zeesm emulator · Emulated switch');
  await expect(identity.locator('.badge')).toHaveText('online');

  // Overview: readings and controls under plain titles; generic clusters, keys and raw values stay out.
  await expect(page.getByLabel('humidity reading for Emulated switch',{exact:true})).toContainText('45.5 %');
  await expect(page.getByLabel('Level for Emulated switch',{exact:true})).toBeVisible();
  await expect(page.getByRole('region',{name:'Signal and last contact'})).toBeVisible();
  await expect(sections).toHaveText(['Switch','Temperature','Humidity','Brightness','Battery','Illuminance','Occupancy','Signal and last contact']);
  await expect(main.getByText(/gen_poll_ctrl|gen_identify|checkin_interval/)).toHaveCount(0);
  await expect(main.locator('pre')).toHaveCount(0);
  await expect(main.getByRole('button',{name:'Read current state'})).toHaveCount(0);
  await page.screenshot({path:'test-results/device-tabs-overview.png',fullPage:true});

  // Settings: name and Home Assistant exposure, availability, then reporting.
  await view('Settings').click();
  await expect(page).toHaveURL(/#\/devices\/[0-9a-f-]{36}\/settings$/);
  await expect(view('Settings')).toHaveAttribute('aria-current','page');
  await expect(view('Overview')).not.toHaveAttribute('aria-current','page');
  await expect(sections).toHaveText(['Device settings','Availability','Reporting']);
  await expect(page.getByLabel('Device name',{exact:true})).toHaveValue('Emulated switch');
  await expect(page.getByRole('region',{name:'Reporting configuration'}).getByLabel('Reported property',{exact:true})).toBeVisible();
  await page.screenshot({path:'test-results/device-tabs-settings.png',fullPage:true});

  // Maintenance: interview, firmware, the device's groups, bindings and scenes, replacement and,
  // last, leaving and forgetting.
  await view('Maintenance').click();
  await expect(page).toHaveURL(/#\/devices\/[0-9a-f-]{36}\/maintenance$/);
  await expect(sections).toHaveText(['Device interview','Firmware update','Groups, bindings and scenes on the device','Replace this device','Device lifecycle']);
  await expect(page.getByRole('region',{name:'Device interview'}).getByRole('button',{name:'Re-interview',exact:true})).toBeEnabled();
  await page.screenshot({path:'test-results/device-tabs-maintenance.png',fullPage:true});

  // Advanced: identifiers, identification, every component by its key with raw values, the console.
  await view('Advanced').click();
  await expect(page).toHaveURL(/#\/devices\/[0-9a-f-]{36}\/advanced$/);
  await expect(sections).toHaveText(['Identifiers','Device identification','Device parts','Advanced: device settings console']);
  await expect(page.getByRole('region',{name:'Identifiers'})).toContainText('0x00124b0000000001');
  const poll=page.getByRole('region',{name:'gen_poll_ctrl',exact:true});
  await expect(poll.getByRole('heading',{level:3})).toHaveText('gen_poll_ctrl');
  await expect(poll).toContainText('zcl.gen_poll_ctrl');
  const output=page.getByRole('region',{name:'output',exact:true});
  await output.getByRole('button',{name:'Read current state',exact:true}).click();
  await expect(output.locator('pre')).toContainText('"quality": "known"');
  await page.screenshot({path:'test-results/device-tabs-advanced.png',fullPage:true});

  // The address keeps the view across a reload, and back and forward walk through the views.
  await page.reload();
  await expect(view('Advanced')).toHaveAttribute('aria-current','page');
  await expect(page.getByRole('region',{name:'Identifiers'})).toBeVisible();
  await page.goBack();
  await expect(page).toHaveURL(/\/maintenance$/);
  await expect(view('Maintenance')).toHaveAttribute('aria-current','page');
  await expect(page.getByRole('region',{name:'Device interview'})).toBeVisible();
  await page.goBack();await page.goBack();
  await expect(page).toHaveURL(/#\/devices\/[0-9a-f-]{36}$/);
  await expect(view('Overview')).toHaveAttribute('aria-current','page');
  await expect(page.getByRole('region',{name:'Signal and last contact'})).toBeVisible();
  await page.goForward();
  await expect(page).toHaveURL(/\/settings$/);
  await expect(page.getByRole('region',{name:'Device settings'})).toBeVisible();
  // An unknown view in the address shows the device's Overview.
  await page.goto(`${url}/#/devices/${await switchId()}/unknown`);
  await expect(page.getByRole('heading',{level:1})).toHaveText('Emulated switch');
  await expect(view('Overview')).toHaveAttribute('aria-current','page');
  expect(errors).toEqual([]);
});

test('two quick back steps keep the forward history',async({page})=>{
  test.setTimeout(60000);
  const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));
  await signIn(page);
  await page.getByRole('button',{name:'Emulated switch',exact:true}).click();
  const views=page.getByRole('group',{name:'Views of Emulated switch'}),view=(name:string)=>views.getByRole('button',{name,exact:true});
  for(const name of ['Settings','Maintenance','Advanced']){await view(name).click();await expect(page).toHaveURL(new RegExp(`/${name.toLowerCase()}$`));}
  // The second step lands before the page has caught up with the first; neither may become a new entry.
  await page.evaluate(()=>new Promise<void>(done=>{history.back();setTimeout(()=>{history.back();setTimeout(done,300)},0)}));
  await expect(page).toHaveURL(/\/settings$/);
  await expect(view('Settings')).toHaveAttribute('aria-current','page');
  await page.goForward();
  await expect(page).toHaveURL(/\/maintenance$/);
  await expect(view('Maintenance')).toHaveAttribute('aria-current','page');
  await page.goForward();
  await expect(page).toHaveURL(/\/advanced$/);
  expect(errors).toEqual([]);
});
test('the views switch from the keyboard, another device opens on Overview and every view fits a phone',async({page})=>{
  test.setTimeout(60000);
  const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));
  await page.setViewportSize({width:1440,height:1100});
  await signIn(page);
  await page.getByRole('button',{name:'Emulated switch',exact:true}).click();
  const views=page.getByRole('group',{name:'Views of Emulated switch'}),view=(name:string)=>views.getByRole('button',{name,exact:true});
  // The views are buttons in the tab order: Enter and Space open them and focus stays on the view.
  await view('Overview').focus();
  await page.keyboard.press('Tab');
  await expect(view('Settings')).toBeFocused();
  await page.keyboard.press('Enter');
  await expect(view('Settings')).toHaveAttribute('aria-current','page');
  await expect(page.getByRole('region',{name:'Device settings'})).toBeVisible();
  await expect(view('Settings')).toBeFocused();
  await page.keyboard.press('Tab');await page.keyboard.press('Space');
  await expect(view('Maintenance')).toHaveAttribute('aria-current','page');
  await expect(page.getByRole('region',{name:'Device interview'})).toBeVisible();

  // Another device opens on its Overview, and so does this one when opened again.
  await page.getByRole('button',{name:'← All devices',exact:true}).click();
  await page.getByRole('button',{name:'Emulated temperature',exact:true}).click();
  await expect(page.getByRole('group',{name:'Views of Emulated temperature'}).getByRole('button',{name:'Overview',exact:true})).toHaveAttribute('aria-current','page');
  await expect(page).toHaveURL(/#\/devices\/[0-9a-f-]{36}$/);
  await expect(page.getByLabel('temperature reading for Emulated temperature',{exact:true})).toBeVisible();
  await page.getByRole('button',{name:'← All devices',exact:true}).click();
  await page.getByRole('button',{name:'Emulated switch',exact:true}).click();
  await expect(view('Overview')).toHaveAttribute('aria-current','page');
  await expect(page.getByRole('region',{name:'Device interview'})).toHaveCount(0);

  // At phone width the views wrap and nothing scrolls sideways.
  await page.setViewportSize({width:390,height:844});
  for(const name of ['Overview','Settings','Maintenance','Advanced','Device support']){
    await view(name).click();
    await expect(view(name)).toHaveAttribute('aria-current','page');
    expect(await fits(page)).toBe(true);
    await page.screenshot({path:`test-results/device-tabs-mobile-${name.toLowerCase().replace(' ','-')}.png`,fullPage:true});
  }
  expect(errors).toEqual([]);
});

test('a device of a stored network has no maintenance view until its network loads',async({page})=>{
  test.setTimeout(60000);
  const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));
  await page.setViewportSize({width:1440,height:1100});
  await signIn(page);
  await page.getByRole('button',{name:'Workshop plug',exact:true}).click();
  const views=page.getByRole('group',{name:'Views of Workshop plug'}),view=(name:string)=>views.getByRole('button',{name,exact:true});
  await expect(views.getByRole('button')).toHaveText(['Overview','Settings','Advanced']);
  await expect(page.getByRole('region',{name:'Network stopped'})).toContainText('Workshop network is stopped and kept on disk.');
  await expect(page.getByRole('region',{name:'Signal and last contact'})).toHaveCount(0);
  await view('Settings').click();
  await expect(page.getByLabel('Device name',{exact:true})).toHaveValue('Workshop plug');
  await expect(page.getByRole('region',{name:'Reporting configuration'})).toHaveCount(0);
  await view('Advanced').click();
  await expect(page.getByRole('region',{name:'Identifiers'})).toContainText('0x00124b0000000001');
  await expect(page.getByRole('region',{name:'output',exact:true})).toContainText('switch');
  await expect(page.getByRole('button',{name:'Read current state'})).toHaveCount(0);
  await expect(page.getByRole('region',{name:'Advanced: device settings console'})).toHaveCount(0);
  await page.screenshot({path:'test-results/device-tabs-stored-advanced.png',fullPage:true});
  // An address naming Maintenance shows the Overview while the network stays on disk.
  const plug=(await get('resources')).items.find((resource:any)=>resource.name==='Workshop plug');
  await page.goto(`${url}/#/devices/${plug.id}/maintenance`);
  await expect(view('Overview')).toHaveAttribute('aria-current','page');
  await expect(page.getByRole('region',{name:'Network stopped'})).toBeVisible();
  expect((await get('networks/'+workshop)).saved).toBe(true);
  expect(errors).toEqual([]);
});

test('the views and the device page read in German',async({page})=>{
  test.setTimeout(60000);
  const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));
  await page.setViewportSize({width:1440,height:1100});
  await signIn(page);
  await page.getByLabel('Language',{exact:true}).selectOption('de');
  await expect(page.locator('html')).toHaveAttribute('lang','de');
  await page.getByRole('button',{name:'Emulated switch',exact:true}).click();
  const views=page.getByRole('group',{name:'Ansichten von Emulated switch'});
  await expect(views.getByRole('button')).toHaveText(['Übersicht','Einstellungen','Wartung','Erweitert','Geräteunterstützung']);
  await expect(page.getByRole('button',{name:'← Alle Geräte',exact:true})).toBeVisible();
  await expect(page.getByRole('main').getByRole('heading',{level:2})).toHaveText(['Schalter','Temperatur','Luftfeuchtigkeit','Helligkeit','Batterie','Beleuchtungsstärke','Belegung','Signal und letzter Kontakt']);
  await page.screenshot({path:'test-results/device-tabs-german-overview.png',fullPage:true});
  await views.getByRole('button',{name:'Wartung',exact:true}).click();
  await expect(page.getByRole('region',{name:'Geräte-Interview'})).toBeVisible();
  await views.getByRole('button',{name:'Erweitert',exact:true}).click();
  await expect(page.getByRole('main').getByRole('heading',{level:2})).toHaveText(['Kennungen','Geräteerkennung','Geräteteile','Erweitert: Konsole für Geräteeinstellungen']);
  await page.screenshot({path:'test-results/device-tabs-german-advanced.png',fullPage:true});
  await page.setViewportSize({width:390,height:844});
  expect(await fits(page)).toBe(true);
  expect(errors).toEqual([]);
});
