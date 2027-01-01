import {test,expect} from '@playwright/test';
import {spawn,type ChildProcess} from 'node:child_process';
import {mkdtemp,writeFile,rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {randomBytes} from 'node:crypto';
import {stopChildren} from './processes';
// The Zigbee version each network runs as: an Ember network, a Z-Stack 1.2 network, and a blank Z-Stack 3 radio before and after creation.
// The Ember network's device is a Zigbee 4.0 device; the Z-Stack 1.2 network's a Zigbee 3.0 device.
const children:ChildProcess[]=[],token=randomBytes(32).toString('hex'),url='http://127.0.0.1:18898';
const bin=process.env.ZEESM_BIN||'../target/debug';
const ember='6c1e2a3b-4d5f-4a6b-8c7d-9e0f1a2b3c01',zstack12='6c1e2a3b-4d5f-4a6b-8c7d-9e0f1a2b3c02',blank='6c1e2a3b-4d5f-4a6b-8c7d-9e0f1a2b3c03';
let directory='';
const state=async(id:string)=>{try{return(await(await fetch(`${url}/api/v1/networks/${id}`,{headers:{Authorization:'Bearer '+token}})).json()).state}catch{return ''}};
test.beforeAll(async()=>{
  test.setTimeout(60000);
  directory=await mkdtemp(join(tmpdir(),'zeesm-zigbee-version-ui-'));
  await writeFile(join(directory,'token'),token,{mode:0o600});
  const network=(id:string,name:string,backend:string,port:number,autostart:boolean)=>['[[networks]]',`id="${id}"`,`name="${name}"`,`backend="${backend}"`,`transport="tcp:127.0.0.1:${port}"`,'mode="attach"',`autostart=${autostart}`];
  const config=[
    'schema_version=1','data_dir='+JSON.stringify(join(directory,'data')),
    '[device_setup]','enabled=false',
    '[api]','unix_socket=""','listen="127.0.0.1:18898"','token_file='+JSON.stringify(join(directory,'token')),
    '[ui]','enabled=true','assets_dir='+JSON.stringify(resolve('dist')),
    ...network(ember,'Living room','ember',19197,true),...network(zstack12,'Workshop','znp',19198,true),...network(blank,'Attic','znp',19199,false),
  ].join('\n');
  await writeFile(join(directory,'config.toml'),config);
  children.push(spawn(bin+'/zeesm-ezsp-emulator',['--listen','127.0.0.1:19197','--zigbee4-device',join(directory,'zigbee4-audit')],{stdio:'inherit'}));
  children.push(spawn(bin+'/zeesm-znp-emulator',['--listen','127.0.0.1:19198','--product','0'],{stdio:'inherit'}));
  children.push(spawn(bin+'/zeesm-znp-emulator',['--listen','127.0.0.1:19199','--formation','blank'],{stdio:'inherit'}));
  children.push(spawn(bin+'/zeesm',['serve','--config',join(directory,'config.toml')],{stdio:'inherit'}));
  await expect.poll(async()=>[await state(ember),await state(zstack12),await state(blank)].join(),{timeout:30000}).toBe('ready,ready,stopped');
});
test.afterAll(async()=>{await stopChildren(children);if(directory)await rm(directory,{recursive:true,force:true})});

test('networks show the Zigbee versions they run, and creation shows the versions it forms',async({page})=>{
  test.setTimeout(90000);
  const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));
  await page.setViewportSize({width:1440,height:1100});
  await page.goto(url);await page.getByRole('button',{name:'Sign in with an API credential'}).click();await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
  await page.getByRole('button',{name:'Networks',exact:true}).click();
  const version=(name:string)=>page.getByRole('article',{name,exact:true}).getByRole('term').filter({hasText:/^Zigbee version$/}).locator('xpath=following-sibling::dd[1]');
  await expect(version('Living room')).toHaveText('Zigbee 3.0');
  await expect(version('Workshop')).toHaveText('Zigbee PRO, before Zigbee 3.0');
  // EmberZNet 8 and Z-Stack firmware run no Zigbee 4.0 key negotiation, so they list Zigbee 3.0
  // alone; the screen carries no notes about Zigbee 4.0 support.
  await expect(page.getByRole('term').filter({hasText:/^Zigbee 4.0 key exchange$/})).toHaveCount(0);
  await expect(page.getByText(/untested|Zigbee 4\.0 devices join/)).toHaveCount(0);
  // A radio zeesm has not reached yet has no firmware to tell.
  await expect(version('Attic')).toHaveText('Unknown');
  await page.screenshot({path:'test-results/zigbee-version-networks.png',fullPage:true});

  // Creation states the versions it forms; there is nothing to choose.
  await page.getByRole('article',{name:'Attic',exact:true}).getByRole('button',{name:'Create network',exact:true}).click();
  const screen=page.getByRole('region',{name:'Network creation',exact:true});
  await expect(screen.getByRole('term').filter({hasText:/^Zigbee version$/}).locator('xpath=following-sibling::dd[1]')).toHaveText('Zigbee 3.0');
  await expect(screen.getByText(/untested|no version to choose/)).toHaveCount(0);
  await expect(screen.getByRole('combobox')).toHaveCount(1);
  await screen.getByRole('combobox',{name:'Zigbee channel',exact:true}).selectOption('25');
  await page.screenshot({path:'test-results/zigbee-version-creation.png',fullPage:true});
  await screen.getByRole('button',{name:'Review creation',exact:true}).click();await page.getByRole('alertdialog',{name:'Create Attic?',exact:true}).getByRole('button',{name:'Create on blank coordinator',exact:true}).click();
  await expect(screen.getByRole('heading',{name:'Network created',exact:true})).toBeVisible({timeout:60000});
  await screen.getByRole('button',{name:'Back to networks',exact:true}).click();
  await expect(version('Attic')).toHaveText('Zigbee 3.0');
  await page.screenshot({path:'test-results/zigbee-version-created.png',fullPage:true});

  const get=async(path:string)=>(await fetch(`${url}/api/v1/${path}`,{headers:{Authorization:'Bearer '+token}})).json();
  const api=await get('networks'),schema=(await get('schema')).components.schemas.Network;
  expect(Object.fromEntries(api.items.map((n:{name:string;zigbee_version:string|null})=>[n.name,n.zigbee_version]))).toEqual({'Living room':'3.0','Workshop':'pre-3.0','Attic':'3.0'});
  // The published Network schema requires the field and lists every field networks carry;
  // saved and device_count appear only on saved networks.
  expect(schema.required).toContain('zigbee_version');
  for(const n of api.items){
    expect(Object.keys(schema.properties)).toEqual(expect.arrayContaining(Object.keys(n)));
    expect(Object.keys(n)).toEqual(expect.arrayContaining(schema.required));
  }
  expect(errors).toEqual([]);
});

test('each device shows the Zigbee version its stack reports',async({page})=>{
  test.setTimeout(60000);
  const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));
  await page.setViewportSize({width:1440,height:1100});
  await page.goto(url);await page.getByRole('button',{name:'Sign in with an API credential'}).click();await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
  const version=async(device:string)=>{
    await page.getByRole('button',{name:'Devices',exact:true}).click();
    await page.getByRole('button',{name:device,exact:true}).click();
    // The interview is in the device page's Maintenance view.
    await page.getByRole('group',{name:`Views of ${device}`}).getByRole('button',{name:'Maintenance',exact:true}).click();
    const interview=page.getByRole('region',{name:'Device interview',exact:true});
    return interview.getByRole('term').filter({hasText:/^Zigbee version$/}).locator('xpath=following-sibling::dd[1]');
  };
  // The Ember network's device reports a Zigbee PRO 2023 stack: a Zigbee 4.0 device.
  await expect(await version('EZSP two-channel relay')).toHaveText('Zigbee 4.0 (Zigbee PRO 2023)');
  await page.screenshot({path:'test-results/zigbee-version-device-4.png',fullPage:true});
  await expect(await version('ZNP two-channel relay')).toHaveText('Zigbee 3.0 (Zigbee PRO 2017)');
  await page.setViewportSize({width:390,height:844});expect(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth)).toBe(true);
  await page.screenshot({path:'test-results/zigbee-version-device-3-mobile.png',fullPage:true});
  expect(errors).toEqual([]);
});
