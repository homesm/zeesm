import {test,expect} from '@playwright/test';
import {spawn,spawnSync,type ChildProcess} from 'node:child_process';
import {mkdtemp,writeFile,readFile,rm} from 'node:fs/promises';
import {createServer,type Server} from 'node:http';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {randomBytes} from 'node:crypto';
import {stopChildren} from './processes';

// A device's own availability settings on its Settings view, the rule it follows on Overview,
// and the network's security counters after a coordinator snapshot.
const children:ChildProcess[]=[],token=randomBytes(32).toString('hex'),url='http://127.0.0.1:18995';
const network='fdc49662-98a4-47ed-a3ed-8dbd045c3e2d';
const headers={Authorization:'Bearer '+token,'Content-Type':'application/json'};
let directory='',source:Server|undefined;
async function get(path:string){return (await fetch(url+'/api/v1/'+path,{headers})).json()}
test.beforeAll(async()=>{
  test.setTimeout(60000);
  const generated=spawnSync(process.execPath,['scripts/i18n.mjs','index'],{encoding:'utf8'});expect(generated.status,generated.stderr).toBe(0);
  source=createServer(async(request,response)=>{const name=(request.url||'').replace(/^\/packs\//,'');if(!/^[A-Za-z-]+\.json$/.test(name)){response.writeHead(404).end();return;}try{response.writeHead(200,{'content-type':'application/json'}).end(await readFile(join('dist-languages',name)));}catch{response.writeHead(404).end();}});
  await new Promise<void>(done=>source!.listen(19396,'127.0.0.1',done));
  directory=await mkdtemp(join(tmpdir(),'zeesm-availability-ui-'));
  await writeFile(join(directory,'token'),token,{mode:0o600});
  await writeFile(join(directory,'config.toml'),[
    'schema_version=1','data_dir='+JSON.stringify(join(directory,'data')),
    '[backup]','automatic_refresh=false',
    '[api]','unix_socket=""','listen="127.0.0.1:18995"','token_file='+JSON.stringify(join(directory,'token')),
    '[ui]','enabled=true','assets_dir='+JSON.stringify(resolve('dist')),'language_packs_url="http://127.0.0.1:19396/packs/"',
    '[[networks]]','id="'+network+'"','name="Living room network"','backend="emulator"','transport="tcp:127.0.0.1:19395"','mode="attach"'
  ].join('\n'));
  children.push(spawn('../target/debug/zeesm-emulator',['--listen','127.0.0.1:19395','--network-id',network,'--devices','2'],{stdio:'inherit'}));
  children.push(spawn('../target/debug/zeesm',['serve','--config',join(directory,'config.toml')],{stdio:'inherit'}));
  await expect.poll(async()=>{try{return (await get('resources')).items?.length}catch{return 0}},{timeout:30000}).toBe(2);
});
test.afterAll(async()=>{await stopChildren(children);source?.close();if(directory)await rm(directory,{recursive:true,force:true})});

test('a device gets its own availability settings and the network shows its security counters',async({page})=>{
  test.setTimeout(90000);
  const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));
  const sent:any[]=[];page.on('request',r=>{if(r.method()==='POST'&&r.url().endsWith('/api/v1/operations'))sent.push(r.postDataJSON())});
  await page.setViewportSize({width:1280,height:900});
  await page.goto(url);await page.getByRole('button',{name:'Sign in with an API credential'}).click();await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
  const device=(await get('resources')).items.find((r:any)=>r.name==='Emulated switch');
  await page.goto(`${url}/#/devices/${device.id}`);
  // Overview: the rule the device follows, in words.
  const signal=page.getByRole('region',{name:'Signal and last contact'});
  await expect(signal).toContainText('Offline after 10 minutes without a frame; the gateway reads it once before then.');
  await page.getByRole('group',{name:'Views of Emulated switch'}).getByRole('button',{name:'Settings',exact:true}).click();
  const section=page.getByRole('region',{name:'Availability'});
  await expect(section.getByRole('status')).toHaveText('Offline after 10 minutes without a frame; the gateway reads it once before then. This device follows the gateway setting.');
  // Its own timeout of 2 minutes and no reads. The timeout is days, hours and minutes, and the
  // fields never hold more than 7 days in all.
  await section.getByLabel('Use its own timeout').check();
  const after=section.getByRole('group',{name:'Offline after'});
  const [days,hours,minutes]=[after.getByLabel('days',{exact:true}),after.getByLabel('hours',{exact:true}),after.getByLabel('minutes',{exact:true})];
  await minutes.fill('0');
  await expect(section.getByRole('alert')).toHaveText('Choose from 1 minute to 7 days.');
  await expect(section.getByRole('button',{name:'Save availability'})).toBeDisabled();
  await hours.fill('5');await days.fill('9');
  await expect(days).toHaveValue('7');await expect(hours).toHaveValue('0');await expect(minutes).toHaveValue('0');
  await hours.fill('3');
  await expect(hours).toHaveValue('0');
  await days.fill('6');await hours.fill('30');await minutes.fill('75');
  await expect(hours).toHaveValue('23');await expect(minutes).toHaveValue('59');
  await page.screenshot({path:'test-results/device-availability-duration.png',fullPage:true});
  await days.fill('');await hours.fill('');await minutes.fill('2');
  await section.getByLabel('Read the device before it times out').selectOption('no');
  await section.getByRole('button',{name:'Save availability'}).click();
  await expect(section.getByRole('status')).toHaveText('Offline after 2 minutes without a frame; the gateway does not read it. This device has its own settings.');
  expect(sent.find(body=>body.action==='device.availability.set')).toMatchObject({target:{kind:'resource',id:device.id},arguments:{tracked:null,timeout_seconds:120,ping:false},expected_revision:device.revision});
  expect((await get('resources/'+device.id)).availability_settings).toEqual({timeout_seconds:120,ping:false});
  await page.screenshot({path:'test-results/device-availability-own.png',fullPage:true});
  // 3 days, 7 hours and 15 minutes are saved as one timeout in seconds and read back in parts.
  await days.fill('3');await hours.fill('7');await minutes.fill('15');
  await section.getByRole('button',{name:'Save availability'}).click();
  await expect(section.getByRole('status')).toHaveText('Offline after 3 days 7 hours 15 minutes without a frame; the gateway does not read it. This device has its own settings.');
  expect((await get('resources/'+device.id)).availability_settings).toEqual({timeout_seconds:285300,ping:false});
  // Never offline for silence, then back to the gateway's rule.
  await section.getByLabel('Mark offline when silent').selectOption('no');
  await section.getByRole('button',{name:'Save availability'}).click();
  await expect(section.getByRole('status')).toHaveText('Never marked offline for being silent. This device has its own settings.');
  await section.getByLabel('Mark offline when silent').selectOption('gateway');
  await section.getByLabel('Use its own timeout').uncheck();
  await section.getByLabel('Read the device before it times out').selectOption('gateway');
  await section.getByRole('button',{name:'Save availability'}).click();
  await expect(section.getByRole('status')).toHaveText('Offline after 10 minutes without a frame; the gateway reads it once before then. This device follows the gateway setting.');
  expect((await get('resources/'+device.id)).availability_settings).toBeUndefined();
  await page.setViewportSize({width:390,height:844});
  await section.scrollIntoViewIfNeeded();
  expect(await page.evaluate(()=>document.documentElement.scrollWidth<=window.innerWidth)).toBe(true);
  await page.screenshot({path:'test-results/device-availability-mobile.png',fullPage:true});
  await page.setViewportSize({width:1280,height:900});
  // The gateway's own availability settings are one link away, opened at their section.
  await section.getByRole('link',{name:'Change gateway settings',exact:true}).click();
  await expect(page).toHaveURL(/#\/configuration\?section=devices$/);
  await expect(page.locator('#settings-devices')).toBeFocused();
  await expect(page.locator('#settings-devices')).toContainText('Track device availability');
  await page.screenshot({path:'test-results/device-availability-gateway-settings.png'});
  await page.goBack();
  await expect(section.getByRole('link',{name:'Change gateway settings',exact:true})).toBeVisible();

  // A coordinator snapshot records the network's security counters; the card shows them.
  const before=await get('networks/'+network);
  expect(before.security).toBeNull();
  const response=await fetch(url+'/api/v1/operations',{method:'POST',headers,body:JSON.stringify({request_id:crypto.randomUUID(),admit_before:new Date(Date.now()+30000).toISOString(),target:{kind:'network',id:network},action:'network.backup',arguments:{},expected_revision:before.revision,timeout_ms:30000})});
  expect(response.status).toBe(202);
  const receipt=await response.json();
  await expect.poll(async()=>(await get('operations/'+receipt.operation_id)).status,{timeout:30000}).toBe('succeeded');
  const security=(await get('networks/'+network)).security;
  expect(security).toMatchObject({network_key_sequence:expect.any(Number),nwk_frame_counter:expect.any(Number),aps_frame_counter:null,hashed_trust_center_link_key:null});
  await page.getByRole('navigation',{name:'Main navigation'}).getByRole('button',{name:'Networks',exact:true}).click();
  const card=page.getByRole('article',{name:'Living room network'});
  await card.getByText('Network security',{exact:true}).click();
  await expect(card.getByText('Network key sequence',{exact:true})).toBeVisible();
  await expect(card.locator('dd').filter({hasText:/% of the counter range is used; the network key must change before it runs out\.$/})).toBeVisible();
  await expect(card.getByText('The coordinator firmware decides who may join and rejoin.',{exact:true})).toBeVisible();
  await page.screenshot({path:'test-results/network-security.png',fullPage:true});
  expect(errors).toEqual([]);
});
