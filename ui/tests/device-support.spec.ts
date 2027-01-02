import {test,expect,type Page} from '@playwright/test';
import {spawn,type ChildProcess} from 'node:child_process';
import {mkdtemp,writeFile,readFile,rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {randomBytes} from 'node:crypto';
import {stopChildren} from './processes';
// One emulated Tuya device whose manufacturer name no imported fingerprint knows: nothing
// interprets it until a local profile made from its recording does. A second network has a Tuya
// device the gateway's tables know, whose Device support view is shown but unavailable.
const bin=process.env.ZEESM_BIN||'../target/debug';
const children:ChildProcess[]=[],token=randomBytes(32).toString('hex'),viewer=randomBytes(32).toString('hex'),url='http://127.0.0.1:18971';
const known='5b1f0c4e-3d2a-4f6b-8c7d-9e0a1b2c3d4e';
let directory='';
const reports=(values:[number,unknown][])=>writeFile(join(directory,'attributes.json'),JSON.stringify(values.map(([dp,value])=>({endpoint:1,cluster:0xef00,attribute:dp,value}))));
test.beforeAll(async()=>{
  directory=await mkdtemp(join(tmpdir(),'zeesm-support-ui-'));
  await writeFile(join(directory,'token'),token,{mode:0o600});await writeFile(join(directory,'viewer-token'),viewer,{mode:0o600});
  await writeFile(join(directory,'attributes.json'),'[]');
  await writeFile(join(directory,'config.toml'),[
    'schema_version=1','data_dir='+JSON.stringify(join(directory,'data')),
    '[device_setup]','enabled=false',
    '[api]','unix_socket=""','listen="127.0.0.1:18971"','token_file='+JSON.stringify(join(directory,'token')),
    '[ui]','enabled=true','assets_dir='+JSON.stringify(resolve('dist')),
    '[[networks]]','id="fdc49662-98a4-47ed-a3ed-8dbd045c3e2d"','name="Workshop network"','backend="emulator"','transport="tcp:127.0.0.1:19271"','mode="attach"',
    '[[networks]]','id="'+known+'"','name="Garden network"','backend="emulator"','transport="tcp:127.0.0.1:19272"','mode="attach"',
    '[[api.credentials]]','principal="viewer"','token_file='+JSON.stringify(join(directory,'viewer-token')),'scopes=["read"]'
  ].join('\n'));
  children.push(spawn(join(bin,'zeesm-emulator'),['--listen','127.0.0.1:19271','--devices','1','--tuya','_TZE200_zeesmsupport','--attribute-file',join(directory,'attributes.json')],{stdio:'inherit'}));
  children.push(spawn(join(bin,'zeesm-emulator'),['--listen','127.0.0.1:19272','--network-id',known,'--devices','1','--tuya','_TZE204_1v1dxkck'],{stdio:'inherit'}));
  children.push(spawn(join(bin,'zeesm'),['serve','--config',join(directory,'config.toml')],{stdio:'inherit'}));
  await expect.poll(async()=>{try{return (await(await fetch(url+'/api/v1/resources',{headers:{Authorization:'Bearer '+token}})).json()).items?.length}catch{return 0}},{timeout:20000}).toBe(2);
  // Both devices are named after their model at first; the known one gets a name of its own.
  const headers={Authorization:'Bearer '+token,'Content-Type':'application/json'};
  const garden=(await(await fetch(url+'/api/v1/resources',{headers})).json()).items.find((item:{network_id:string})=>item.network_id===known);
  const renamed=await fetch(url+'/api/v1/operations',{method:'POST',headers,body:JSON.stringify({request_id:crypto.randomUUID(),admit_before:new Date(Date.now()+30000).toISOString(),target:{kind:'resource',id:garden.id},action:'device.settings',arguments:{name:'Garden valve'},expected_revision:garden.revision,timeout_ms:30000})});
  expect(renamed.status).toBe(202);
  await expect.poll(async()=>(await(await fetch(url+'/api/v1/resources/'+garden.id,{headers})).json()).name,{timeout:30000}).toBe('Garden valve');
});
test.afterAll(async()=>{await stopChildren(children);if(directory)await rm(directory,{recursive:true,force:true})});

async function signIn(page:Page,credential:string){
  await page.goto(url);await page.getByRole('button',{name:'Sign in with an API credential'}).click();await page.getByLabel('API credential',{exact:true}).fill(credential);await page.getByRole('button',{name:'Connect',exact:true}).click();
}
async function fits(page:Page){
  return page.evaluate(()=>document.documentElement.scrollWidth<=window.innerWidth);
}

test('a device is recorded, shared and made to work with a local profile from its recording',async({page})=>{
  test.setTimeout(120000);
  const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));
  await page.setViewportSize({width:1440,height:1050});
  await signIn(page,token);
  await page.getByRole('button',{name:'TS0601',exact:true}).click();
  // Nothing supports this device, so its Device support view opens; the page does not render it before.
  const views=page.getByRole('group',{name:'Views of TS0601'}),view=(name:string)=>views.getByRole('button',{name,exact:true});
  await expect(views.getByRole('button')).toHaveText(['Overview','Settings','Maintenance','Advanced','Device support']);
  const support=page.getByRole('region',{name:'Device support'});
  await expect(view('Device support')).toBeEnabled();
  await expect(support).toHaveCount(0);
  await view('Device support').click();
  await expect(page).toHaveURL(/#\/devices\/[0-9a-f-]{36}\/support$/);
  await expect(view('Device support')).toHaveAttribute('aria-current','page');
  await expect(support).toContainText('No profile describes this device.');
  await page.screenshot({path:'test-results/device-support-view.png',fullPage:true});
  await support.getByLabel('Duration').selectOption({label:'5 minutes'});
  await support.getByRole('button',{name:'Start recording',exact:true}).click();
  await expect(support.getByRole('status').filter({hasText:'Recording until'})).toBeVisible();
  // The Tuya cluster suggests changing a setting on the device itself.
  await support.getByRole('button',{name:'Change one setting on the device itself, then note which one'}).click();
  await reports([[1,true],[2,215]]);
  const traffic=support.getByLabel('Recorded traffic');
  await expect(traffic).toContainText('Reading: datapoint 2 = 215 — not understood yet',{timeout:15000});
  await expect(traffic).toContainText('Reading: datapoint 1 = true — not understood yet');
  await page.screenshot({path:'test-results/device-support-recording.png',fullPage:true});
  await support.getByRole('button',{name:'Ask the device what it supports'}).click();
  await expect(support.getByText('Discovery: 4 clusters')).toBeVisible({timeout:15000});
  // The support file downloads; sending is shown but not available.
  const [download]=await Promise.all([page.waitForEvent('download'),support.getByRole('link',{name:'Download support file'}).click()]);
  expect(download.suggestedFilename()).toMatch(/^zeesm-support-TS0601-\d{8}\.json$/);
  const file=JSON.parse(await readFile(await download.path(),'utf8'));
  expect(file.format).toBe('zeesm-support-bundle');
  expect(file.recording.steps[0].key).toBe('change_setting');
  expect(file.device.ieee_prefix).toMatch(/^[0-9a-f]{2}:[0-9a-f]{2}:[0-9a-f]{2}$/);
  const send=support.getByRole('button',{name:'Send to the zeesm project'});
  await expect(send).toBeDisabled();
  await expect(support).toContainText('Sending directly is not available yet.');
  await support.getByRole('button',{name:'Stop recording'}).click();
  await expect(support.getByText('The recording has ended.')).toBeVisible();
  // The draft composes and names the datapoints after their numbers; a person renames them.
  await support.getByRole('button',{name:'Create a profile from this recording'}).click();
  const source=support.getByLabel('Profile source (TOML)');
  await expect(source).toHaveValue(/compose = true/);
  const draft=await source.inputValue();
  expect(draft).toContain('property = "dp_2"');
  const edited=draft
    .replace('property = "dp_1"\ntype = "bool"\naccess = "read"','property = "child_lock"\ntype = "bool"\naccess = "read_write"')
    .replace('property = "dp_2"\ntype = "value"\naccess = "read"','property = "temperature"\ntype = "value"\naccess = "read"\nnumerator = 1\ndenominator = 10\nunit = "°C"');
  expect(edited).not.toBe(draft);
  await source.fill(edited.replace('type = "bool"','type = "boolean"'));
  await support.getByRole('button',{name:'Check profile'}).click();
  await expect(support.getByRole('alert')).toContainText('/datapoints/0/type');
  await expect(support.getByRole('button',{name:'Install and use for this device'})).toBeDisabled();
  await source.fill(edited);
  await support.getByRole('button',{name:'Check profile'}).click();
  await expect(support.getByText('The profile is valid.')).toBeVisible();
  await expect(support).toContainText('TS0601: used automatically');
  await page.screenshot({path:'test-results/device-support-draft.png',fullPage:true});
  await support.getByRole('button',{name:'Install and use for this device'}).click();
  const dialog=page.getByRole('alertdialog',{name:'Install this profile?'});
  await expect(dialog).toBeVisible();
  await dialog.getByRole('button',{name:'Install and use'}).click();
  await expect(support.getByText('Profile local.tze200_zeesmsupport.ts0601 is installed and in use for this device.')).toBeVisible();
  // A device with a local profile keeps the view, so it can be recorded again to refine the profile.
  await expect(view('Device support')).toBeEnabled();
  await expect(support).toContainText('This device uses a local profile installed on this gateway (local.tze200_zeesmsupport.ts0601).');
  // Overview now shows the datapoints the profile describes, with a control for the writable one.
  await view('Overview').click();
  const values=page.getByRole('region',{name:'_TZE200_zeesmsupport TS0601 of TS0601'});
  await reports([[2,230]]);
  await expect(values).toContainText('23 °C',{timeout:15000});
  // A yes/no datapoint the device has not reported yet is an unchecked switch marked unknown.
  const childLock=values.getByRole('switch',{name:'child lock for TS0601',exact:true});
  await expect(childLock).not.toBeChecked();
  await expect(values.locator('.capability-switch').filter({hasText:'child lock'})).toContainText('Unknown');
  await childLock.check();
  await expect(values.getByLabel('child_lock reading for TS0601')).toContainText('Yes',{timeout:15000});
  await expect(childLock).toBeChecked();
  await page.screenshot({path:'test-results/device-support-installed.png',fullPage:true});
  // The phone layout keeps the five views and the Device support view within the screen.
  await page.setViewportSize({width:390,height:844});
  await view('Device support').click();
  await expect(support.getByRole('button',{name:'Start a new recording'})).toBeVisible();
  expect(await fits(page)).toBe(true);
  await page.screenshot({path:'test-results/device-support-mobile.png',fullPage:true});
  await page.setViewportSize({width:1440,height:1050});
  // Supported devices → Profiles lists the local profile and removes it after confirmation.
  await page.goto(url+'#/supported/profiles');
  const local=page.getByRole('region',{name:'Local profiles'});
  await expect(local).toContainText('local.tze200_zeesmsupport.ts0601');
  await expect(local).toContainText('1 device uses it');
  await local.getByRole('button',{name:'View source'}).click();
  await expect(local.locator('pre.profile-source')).toContainText('property = "child_lock"');
  await page.screenshot({path:'test-results/device-support-profiles.png',fullPage:true});
  await local.getByRole('button',{name:'Remove',exact:true}).click();
  const remove=page.getByRole('alertdialog',{name:'Remove profile local.tze200_zeesmsupport.ts0601?'});
  await expect(remove).toContainText('1 device returns to automatic matching');
  await remove.getByRole('button',{name:'Remove profile'}).click();
  await expect(local.getByText('Profile local.tze200_zeesmsupport.ts0601 was removed.')).toBeVisible();
  await expect(local.getByText('No local profiles are installed.')).toBeVisible();
  expect(errors).toEqual([]);
});

test('a principal without diagnostics sees no recording controls',async({page})=>{
  await page.setViewportSize({width:1440,height:1050});
  await signIn(page,viewer);
  await page.getByRole('button',{name:'TS0601',exact:true}).click();
  await page.getByRole('group',{name:'Views of TS0601'}).getByRole('button',{name:'Device support',exact:true}).click();
  const support=page.getByRole('region',{name:'Device support'});
  await expect(support).toContainText('Recording a device needs diagnostics permission.');
  await expect(support.getByRole('button',{name:'Start recording'})).toHaveCount(0);
  await expect(support.getByRole('link',{name:'Download support file'})).toHaveCount(0);
  await page.screenshot({path:'test-results/device-support-read-only.png',fullPage:true});
});

test('a supported device shows Device support but it cannot be opened',async({page})=>{
  await page.setViewportSize({width:1440,height:1050});
  const items=(await(await fetch(url+'/api/v1/resources',{headers:{Authorization:'Bearer '+token}})).json()).items;
  const device=items.find((item:{network_id:string})=>item.network_id===known);
  expect(device.components.some((component:{capabilities:{id:string}[]})=>component.capabilities.some(capability=>capability.id.startsWith('zeesm.tuya.')))).toBe(true);
  await signIn(page,token);
  await page.getByRole('button',{name:device.name,exact:true}).click();
  const views=page.getByRole('group',{name:`Views of ${device.name}`}),supportView=views.getByRole('button',{name:'Device support',exact:true});
  await expect(supportView).toBeDisabled();
  await expect(supportView).toHaveAttribute('title','This device is supported already. Device support is for devices that are not supported yet.');
  await page.screenshot({path:'test-results/device-support-supported.png',fullPage:true});
  // An address naming the view shows the device's Overview instead.
  await page.goto(`${url}/#/devices/${device.id}/support`);
  await expect(views.getByRole('button',{name:'Overview',exact:true})).toHaveAttribute('aria-current','page');
  await expect(page.getByRole('region',{name:'Device support'})).toHaveCount(0);
});
