import { test,expect } from '@playwright/test';
import { spawn,ChildProcess } from 'node:child_process';
import { mkdtemp,writeFile,readFile,rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join,resolve } from 'node:path';
import { randomBytes } from 'node:crypto';
import {stopChildren} from './processes';
import {identify,type DeviceIndex} from '../src/deviceIndex';

let children:ChildProcess[]=[];let dir='';const token=randomBytes(32).toString('hex');const url='http://127.0.0.1:18795';
test.beforeAll(async()=>{
  dir=await mkdtemp(join(tmpdir(),'zeesm-supported-'));await writeFile(join(dir,'token'),token,{mode:0o600});
  await writeFile(join(dir,'config.toml'),`schema_version=1\ndata_dir=${JSON.stringify(join(dir,'data'))}\n[api]\nunix_socket=""\nlisten="127.0.0.1:18795"\ntoken_file=${JSON.stringify(join(dir,'token'))}\n[ui]\nenabled=true\nassets_dir=${JSON.stringify(resolve('dist'))}\n[[networks]]\nid="fdc49662-98a4-47ed-a3ed-8dbd045c3e2d"\nname="Living room network"\nbackend="emulator"\ntransport="tcp:127.0.0.1:19186"\nmode="attach"\n`);
  // The first emulated device, otherwise the switch, is a Tuya TS0601 whose manufacturer name no definition lists.
  children.push(spawn('../target/debug/zeesm-emulator',['--listen','127.0.0.1:19186','--tuya','_TZE200_zeesmsupport'],{stdio:'inherit'}));
  children.push(spawn('../target/debug/zeesm',['serve','--config',join(dir,'config.toml')],{stdio:'inherit'}));
  for(let i=0;i<100;i++){try{const response=await fetch(`${url}/api/v1/resources`,{headers:{Authorization:`Bearer ${token}`}});const body=await response.json();if(body.items?.length===2)return;}catch{}await new Promise(r=>setTimeout(r,100));}throw Error('daemon startup timed out');
});
test.afterAll(async()=>{await stopChildren(children);if(dir)await rm(dir,{recursive:true,force:true})});

test('supported devices are searchable by level and identify a paired device',async({page})=>{
  const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));
  let indexLoads=0;page.on('response',r=>{if(/devices-.*\.js$/.test(r.url()))indexLoads++;});
  await page.setViewportSize({width:1280,height:1000});
  await page.goto(url);await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential').fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
  await expect(page.getByRole('heading',{name:'Devices',exact:true})).toBeVisible();
  expect(indexLoads).toBe(0);
  await page.getByRole('button',{name:'Supported devices',exact:true}).click();
  const view=page.getByRole('region',{name:'Supported devices'});
  await expect(view.getByText(/devices from \d+ vendors are known/)).toBeVisible();
  await view.getByLabel('Search supported devices').fill('tradfri globe 980');
  const bulb=view.getByRole('listitem').filter({hasText:'LED1545G12'});
  await expect(bulb.getByText('Supported',{exact:true})).toBeVisible();
  // The SOMRIG's dot presses are implemented; the TRADFRI on/off switch still lacks its remote setup.
  await view.getByLabel('Search supported devices').fill('E2213');
  await expect(view.getByRole('listitem').filter({hasText:'SOMRIG shortcut button'}).getByText('Supported',{exact:true})).toBeVisible();
  await view.getByLabel('Search supported devices').fill('E1743');
  const remote=view.getByRole('listitem').filter({hasText:'TRADFRI on/off switch'});
  await expect(remote.getByText('Partly supported',{exact:true})).toBeVisible();
  await expect(remote.getByText(/Not yet implemented: .*ikeaConfigureRemote/)).toBeVisible();
  await view.getByLabel('Search supported devices').fill('');
  // Two groups: devices read through standard clusters, and devices needing brand extensions,
  // split into Tuya datapoints, extra brand features and support in progress; each group's count
  // is the sum of its levels.
  // Switches are found within their row: brand names on the cards are buttons too.
  const support=view.getByRole('group',{name:'Filter by support level'}),features=view.getByRole('group',{name:'Filter by feature'});
  const count=async(name:RegExp)=>Number((await support.getByRole('button',{name}).locator('span').innerText()).replace(/\D/g,''));
  const [all,standard,brand,tuya,extra,pipeline]=await Promise.all([/^All/,/^Standard clusters/,/^Brand extensions/,/^Tuya datapoints/,/^Extra brand features/,/^Support in progress/].map(count));
  expect(standard+brand).toBe(all);expect(tuya+extra+pipeline).toBe(brand);expect(pipeline).toBeGreaterThan(0);
  await support.getByRole('button',{name:/^Standard clusters/}).click();
  await expect(view.getByRole('status')).toHaveText(`${standard.toLocaleString('en')} matching devices`);
  await expect(view.getByRole('listitem').first().getByText('Supported',{exact:true})).toBeVisible();
  await support.getByRole('button',{name:/^Tuya datapoints/}).click();
  await expect(view.getByRole('listitem').first().getByText('Supported (Tuya)',{exact:true})).toBeVisible();
  await support.getByRole('button',{name:/^Support in progress/}).click();
  await expect(view.getByRole('status')).toHaveText(`${pipeline.toLocaleString('en')} matching devices`);
  await expect(view.getByRole('listitem').filter({hasText:'Partly supported'}).first()).toBeVisible();
  await view.getByLabel('Search supported devices').fill('E1743');
  await expect(remote.getByText('Partly supported',{exact:true})).toBeVisible();
  // The legacy Tuya thermostat converter is not transcribed; the smoke detector's legacy converter is.
  await view.getByLabel('Search supported devices').fill('SMART-HEAT10');
  await expect(view.getByRole('listitem').filter({hasText:'Radiator valve with thermostat'}).getByText('Not supported yet',{exact:true})).toBeVisible();
  await support.getByRole('button',{name:/^All/}).click();
  await view.getByLabel('Search supported devices').fill('SMART-SMOKE10');
  await expect(view.getByRole('listitem').filter({hasText:'Smoke detector'}).getByText('Supported (Tuya)',{exact:true})).toBeVisible();
  await support.getByRole('button',{name:/^Support in progress/}).click();
  await view.getByLabel('Search supported devices').fill('');
  await page.screenshot({path:'test-results/supported-devices-pipeline.png'});
  await support.getByRole('button',{name:/^Brand extensions/}).click();
  await expect(view.getByRole('status')).toHaveText(`${brand.toLocaleString('en')} matching devices`);
  await support.getByRole('button',{name:/^All/}).click();
  // Features come from what zeesm offers for each device; a Tuya variant is found by its manufacturer ID.
  // The feature row folds chips behind "+N more" beside its group; device cards fold long ID lists the same way.
  const more=features.locator('xpath=..').getByRole('button',{name:/^\+\d+ more$/});
  if(await more.count())await more.click();
  await features.getByRole('button',{name:/^Humidity/}).click();
  const humid=view.getByRole('listitem').first();
  await expect(humid.getByText(/^Reports and controls: .*Humidity/)).toBeVisible();
  await features.getByRole('button',{name:/^Any feature/}).click();
  await view.getByLabel('Search supported devices').fill('_TZE204_mul9abs3');
  await expect(view.getByRole('status')).toHaveText('1 matching device');
  await expect(view.getByRole('listitem').first().getByText(/Manufacturer IDs: .*_TZE204_mul9abs3/)).toBeVisible();
  await view.getByLabel('Search supported devices').fill('');
  // A brand name on a card filters by that brand, together with the other filters.
  await view.getByLabel('Search supported devices').fill('LED1545G12');
  await view.getByRole('listitem').first().getByRole('button',{name:'IKEA',exact:true}).click();
  await view.getByLabel('Search supported devices').fill('');
  const brandFilter=view.getByRole('group',{name:'Filter by brand'});
  await expect(brandFilter.getByRole('button')).toContainText('IKEA');
  await expect(view.getByRole('listitem').first()).toContainText('IKEA');
  await brandFilter.getByRole('button').click();
  await expect(brandFilter).toHaveCount(0);
  await page.screenshot({path:'test-results/supported-devices.png'});
  await page.setViewportSize({width:390,height:844});await page.screenshot({path:'test-results/supported-devices-mobile.png'});
  await page.setViewportSize({width:1280,height:1000});
  // Device identification is in the device page's Advanced view.
  await page.getByRole('button',{name:'Devices',exact:true}).click();await page.getByRole('button',{name:'Emulated temperature',exact:true}).click();await page.getByRole('group',{name:'Views of Emulated temperature'}).getByRole('button',{name:'Advanced',exact:true}).click();
  await expect(page.getByRole('region',{name:'Device identification'}).getByText('This model is not in the device index. Standard Zigbee features still work.')).toBeVisible();
  // Hundreds of products share TS0601; one whose manufacturer none of them lists is not named
  // after any of them, as the gateway does not interpret it either.
  const unlisted=(await(await fetch(`${url}/api/v1/resources`,{headers:{Authorization:`Bearer ${token}`}})).json()).items.find((r:{model?:string})=>r.model==='TS0601');
  expect(unlisted.manufacturer).toBe('_TZE200_zeesmsupport');expect(unlisted.profile_id).toBe('unresolved');
  await page.getByRole('button',{name:'Devices',exact:true}).click();await page.getByRole('button',{name:unlisted.name,exact:true}).first().click();await page.getByRole('group',{name:`Views of ${unlisted.name}`}).getByRole('button',{name:'Advanced',exact:true}).click();
  const identification=page.getByRole('region',{name:'Device identification'});
  await expect(identification.getByText('Several products in the device index report model TS0601, and none of them lists manufacturer _TZE200_zeesmsupport, so the exact product is not known. Standard Zigbee features still work.')).toBeVisible();
  await expect(identification.locator('.badge')).toHaveCount(0);
  await page.screenshot({path:'test-results/supported-unknown-tuya.png'});
  expect(indexLoads).toBe(1);
  expect(errors).toEqual([]);
});

test('a paired device is named only after a definition that fits its model and manufacturer',async()=>{
  const index=JSON.parse(await readFile(resolve('src/generated/devices.json'),'utf8')) as DeviceIndex;
  const named=(model:string,manufacturer:string)=>{const known=identify(index,model,manufacturer);return known&&`${known.v} ${known.m}`;};
  // A listed manufacturer names its own product rather than the model's first definition (ACMELEC AE-669K).
  expect(named('TS0601','_TZE204_1v1dxkck')).toBe('Tuya TS0601_dimmer_3');
  // TS0601 definitions are told apart by manufacturer only: an unlisted or missing one names none.
  expect(named('TS0601','_TZE200_zeesmsupport')).toBeUndefined();
  expect(named('TS0601','')).toBeUndefined();
  expect(named('TS011F','_TZ3000_zeesmsupport')).toBeUndefined();
  // A definition that matches the model alone applies to every manufacturer.
  expect(named('TS0001','_TZ3000_zeesmsupport')).toBe('Tuya TS0001');
  // A model's only definition applies although it lists another manufacturer.
  expect(named('SNZB-03','SONOFF')).toBe('SONOFF SNZB-03');
  expect(named('Emulated temperature','zeesm emulator')).toBeUndefined();
});
