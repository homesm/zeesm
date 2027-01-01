import {test,expect} from '@playwright/test';
import {spawn,type ChildProcess} from 'node:child_process';
import {mkdtemp,writeFile,rm} from 'node:fs/promises';
import {join,resolve} from 'node:path';
import {tmpdir} from 'node:os';
import {randomBytes,randomUUID} from 'node:crypto';
import {stopChildren} from './processes';
// A paired twin of the same model takes over a device: an empty picker, the picker and its
// review, a step that fails while the new device is silent, a retry and the result.
const network='fdc49662-98a4-47ed-a3ed-8dbd045c3e2d',url='http://127.0.0.1:18917';
const token=randomBytes(32).toString('hex');let dir='';const children:ChildProcess[]=[];
const headers={Authorization:'Bearer '+token,'Content-Type':'application/json'};
const get=async(path:string)=>(await fetch(`${url}/api/v1/${path}`,{headers})).json();
async function run(target:any,action:string,args:any,revision?:string){
  const r=await fetch(`${url}/api/v1/operations`,{method:'POST',headers,body:JSON.stringify({request_id:randomUUID(),admit_before:new Date(Date.now()+30000).toISOString(),target,action,arguments:args,timeout_ms:10000,...(revision?{expected_revision:revision}:{})})});
  const accepted=await r.json();if(r.status!==202)throw Error(JSON.stringify(accepted));
  for(let i=0;i<100;i++){const op=await get(`operations/${accepted.operation_id}`);if(!['queued','running'].includes(op.status)){if(op.status!=='succeeded')throw Error(JSON.stringify(op));return op}await new Promise(done=>setTimeout(done,100))}
  throw Error('setup operation did not finish');
}
let old:any,twin:any;
test.beforeAll(async()=>{
  test.setTimeout(60000);
  dir=await mkdtemp(join(tmpdir(),'zeesm-replace-ui-'));await writeFile(join(dir,'token'),token,{mode:0o600});
  children.push(spawn('../target/debug/zeesm-emulator',['--listen','127.0.0.1:19217','--network-id',network,'--twin','--delay-ms','400','--silent-file',join(dir,'silent')],{stdio:'inherit'}));
  await writeFile(join(dir,'config.toml'),`schema_version=1\ndata_dir=${JSON.stringify(join(dir,'data'))}\n[backup]\nautomatic_refresh=false\n[device_setup]\nenabled=false\n[api]\nunix_socket=""\nlisten="127.0.0.1:18917"\ntoken_file=${JSON.stringify(join(dir,'token'))}\n[ui]\nenabled=true\nassets_dir=${JSON.stringify(resolve('dist'))}\n[[networks]]\nid="${network}"\nname="Home"\nbackend="emulator"\ntransport="tcp:127.0.0.1:19217"\nmode="attach"\n`);
  children.push(spawn('../target/debug/zeesm',['serve','--config',join(dir,'config.toml')],{stdio:'inherit'}));
  await expect.poll(async()=>{try{return (await get(`networks/${network}`)).state}catch{return ''}},{timeout:30000}).toBe('ready');
  await expect.poll(async()=>(await get('resources')).items.length,{timeout:30000}).toBe(3);
  const items=(await get('resources')).items,by=(ieee:string)=>items.find((r:any)=>r.external_ids.ieee===ieee);
  old=by('0x00124b0000000001');twin=by('0x00124b0000000003');
  await run({kind:'resource',id:old.id},'device.settings',{name:'Kitchen light'},(await get(`resources/${old.id}`)).revision);
  const component=old.components[0].id;
  await run({kind:'network',id:network},'group.create',{name:'Kitchen',zigbee_group_id:71,members:[component]});
  await run({kind:'network',id:network},'binding.set',{source:component,cluster:6,destination:{kind:'network',id:network}});
  await run({kind:'network',id:network},'scene.store',{name:'Evening',execution:'host',values:[{component_id:component,values:{on:true}}]});
});
test.afterAll(async()=>{await stopChildren(children);if(dir)await rm(dir,{recursive:true,force:true})});
test('replace a device with a paired twin; a failed step is retried and the old device becomes a removed record',async({page})=>{
  test.setTimeout(90000);
  const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));await page.setViewportSize({width:1440,height:1100});
  await page.goto(url);await page.getByRole('button',{name:'Sign in with an API credential'}).click();await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();

  // A device with no compatible twin offers nothing to pick. Replacing is in the device page's Maintenance view.
  await page.getByRole('button',{name:'Emulated temperature',exact:true}).click();await page.getByRole('group',{name:'Views of Emulated temperature'}).getByRole('button',{name:'Maintenance',exact:true}).click();
  const sensor=page.getByRole('region',{name:'Replace this device'});
  await sensor.getByRole('button',{name:'Replace with a new device',exact:true}).click();
  await expect(sensor).toContainText('No matching device found. Pair a new device of the same model, then search again.');
  await expect(sensor.getByRole('button',{name:'Review replacement',exact:true})).toBeDisabled();
  await sensor.screenshot({path:'test-results/replace-picker-empty.png'});
  await sensor.getByRole('button',{name:'Cancel',exact:true}).click();
  await page.getByRole('button',{name:'← All devices',exact:true}).click();

  await page.getByRole('button',{name:'Kitchen light',exact:true}).click();await page.getByRole('group',{name:'Views of Kitchen light'}).getByRole('button',{name:'Maintenance',exact:true}).click();
  const section=page.getByRole('region',{name:'Replace this device'});
  await expect(section).toContainText('Pair the new device first. It takes over this device’s name, groups, links and scenes.');
  await section.getByRole('button',{name:'Replace with a new device',exact:true}).click();
  const picker=section.getByRole('group',{name:'Choose the new device'});
  await expect(picker.getByRole('radio',{name:/0x00124b0000000003/})).toBeChecked();
  await section.screenshot({path:'test-results/replace-picker.png'});
  await page.setViewportSize({width:390,height:844});
  expect(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth)).toBe(true);
  await section.screenshot({path:'test-results/replace-picker-mobile.png'});
  await page.setViewportSize({width:1440,height:1100});
  await picker.getByRole('button',{name:'Review replacement',exact:true}).click();
  const review=section.getByRole('region',{name:'Review the replacement'});
  await expect(review).toContainText('Emulated switch will be named “Kitchen light”.');
  await expect(review).toContainText('This device will be renamed “Kitchen light (replaced)” and moved to Removed devices.');
  await expect(review.getByRole('listitem').filter({hasText:/^Kitchen$/})).toBeVisible();
  await expect(review).toContainText('Kitchen light → Coordinator: Home');
  await expect(review.getByRole('listitem').filter({hasText:/^Evening$/})).toBeVisible();
  await section.screenshot({path:'test-results/replace-review.png'});
  // Replace device asks in the standard dialog; nothing starts before it is confirmed.
  await review.getByRole('button',{name:'Replace device',exact:true}).click();
  const question=page.getByRole('alertdialog',{name:'Replace Kitchen light with Emulated switch?',exact:true});
  await expect(question).toContainText('Emulated switch takes over as reviewed, and Kitchen light is renamed and moved to Removed devices. This cannot be undone.');
  await expect(page.getByRole('region',{name:'Device replacement'})).toHaveCount(0);
  await question.getByRole('button',{name:'Cancel',exact:true}).click();await expect(question).toHaveCount(0);
  await expect(page.getByRole('region',{name:'Device replacement'})).toHaveCount(0);
  expect((await get(`resources/${old.id}`)).name).toBe('Kitchen light');

  // The new device stops answering: its group and link steps cannot finish.
  await writeFile(join(dir,'silent'),'0x00124b0000000003');
  await review.getByRole('button',{name:'Replace device',exact:true}).click();
  await question.getByRole('button',{name:'Replace device',exact:true}).click();
  const progress=page.getByRole('region',{name:'Device replacement'});
  await expect(progress).toBeVisible();
  await progress.screenshot({path:'test-results/replace-progress.png'});
  await expect(progress.getByRole('heading',{name:'Replacement needs attention',exact:true})).toBeVisible({timeout:30000});
  await expect(progress).toContainText('Some steps did not finish. Finished steps are kept and the old device was not removed.');
  await expect(progress).toContainText('Check that Emulated switch is powered and in range, then try again.');
  await progress.screenshot({path:'test-results/replace-failed.png'});
  expect((await get(`resources/${old.id}`)).name).toBe('Kitchen light (replaced)');

  // It answers again: the retry sends only the missing steps and removes the old device.
  await writeFile(join(dir,'silent'),'');
  await progress.getByRole('button',{name:'Try again',exact:true}).click();
  await page.getByRole('alertdialog',{name:'Try the replacement again?',exact:true}).getByRole('button',{name:'Try again',exact:true}).click();
  await expect(progress.getByRole('heading',{name:'Replacement finished',exact:true})).toBeVisible({timeout:30000});
  await expect(progress).toContainText('Emulated switch has taken over from Kitchen light. The old device is listed under Removed devices.');
  await expect(progress.locator('li[data-status="done"]')).toHaveCount(6);
  await expect(progress.locator('li[data-status]:not([data-status="done"])')).toHaveCount(0);
  await progress.screenshot({path:'test-results/replace-result.png'});
  await page.setViewportSize({width:390,height:844});
  expect(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth)).toBe(true);
  await progress.screenshot({path:'test-results/replace-result-mobile.png'});
  await page.setViewportSize({width:1440,height:1100});
  expect((await get(`resources/${twin.id}`)).name).toBe('Kitchen light');
  expect((await get(`removed_devices/${old.id}`)).resource.name).toBe('Kitchen light (replaced)');
  const group=(await get('groups')).items.find((g:any)=>g.name==='Kitchen');
  expect(group.members).toEqual([twin.components[0].id]);

  // A removed record offers the same replacement for what it kept.
  await page.getByRole('button',{name:'Devices',exact:true}).click();await page.getByRole('button',{name:'Removed devices',exact:true}).click();
  const record=page.getByRole('article',{name:'Kitchen light (replaced)',exact:true});
  await record.getByRole('button',{name:'Replace with a new device',exact:true}).click();
  await expect(record.getByRole('group',{name:'Choose the new device'})).toBeVisible();
  await record.screenshot({path:'test-results/replace-removed-picker.png'});
  await record.getByRole('button',{name:'Cancel',exact:true}).click();
  await expect(record.getByRole('button',{name:'Replace with a new device',exact:true})).toBeVisible();
  expect(errors).toEqual([]);
});
