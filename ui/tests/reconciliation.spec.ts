import {test,expect,type Page} from '@playwright/test';
import {spawn,type ChildProcess} from 'node:child_process';
import {mkdtemp,writeFile,rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {randomBytes,randomUUID} from 'node:crypto';
import {stopChildren} from './processes';
import {removed} from './gateways';
// A device that lost its stored scene: the scene shows the drift, the device page's Check now
// puts it back, and removing the group also removes the scene and the binding to the group.
const children:ChildProcess[]=[],token=randomBytes(32).toString('hex'),url='http://127.0.0.1:18981';
const headers={Authorization:'Bearer '+token,'Content-Type':'application/json'};
const network='fdc49662-98a4-47ed-a3ed-8dbd045c3e2d',switchIeee='0x00124b0000000001';
let directory='';
test.beforeAll(async()=>{
  directory=await mkdtemp(join(tmpdir(),'zeesm-reconciliation-ui-'));
  await writeFile(join(directory,'token'),token,{mode:0o600});
  await writeFile(join(directory,'config.toml'),[
    'schema_version=1','data_dir='+JSON.stringify(join(directory,'data')),
    '[api]','unix_socket=""','listen="127.0.0.1:18981"','token_file='+JSON.stringify(join(directory,'token')),
    '[ui]','enabled=true','assets_dir='+JSON.stringify(resolve('dist')),
    '[[networks]]','id="'+network+'"','name="Living room network"','backend="emulator"','transport="tcp:127.0.0.1:19281"','mode="attach"'
  ].join('\n'));
  children.push(spawn('../target/debug/zeesm-emulator',['--listen','127.0.0.1:19281','--devices','2','--reset-file',join(directory,'reset'),'--silent-file',join(directory,'silent')],{stdio:'inherit'}));
  children.push(spawn('../target/debug/zeesm',['serve','--config',join(directory,'config.toml')],{stdio:'inherit'}));
  await expect.poll(async()=>{try{return (await(await fetch(url+'/api/v1/resources',{headers})).json()).items?.length===2}catch{return false}},{timeout:20000}).toBe(true);
});
test.afterAll(async()=>{await stopChildren(children);if(directory)await rm(directory,{recursive:true,force:true})});

const get=async(path:string)=>(await fetch(url+'/api/v1/'+path,{headers})).json();
/** Run one operation through the API and return its final record. */
async function run(kind:string,id:string,action:string,args:Record<string,unknown>){
  const body={request_id:randomUUID(),admit_before:new Date(Date.now()+30000).toISOString(),target:{kind,id},action,arguments:args,timeout_ms:5000};
  const accepted=await(await fetch(url+'/api/v1/operations',{method:'POST',headers,body:JSON.stringify(body)})).json();
  let op:any;
  await expect.poll(async()=>{op=await get('operations/'+accepted.operation_id);return op.status},{timeout:15000}).not.toMatch(/^(queued|running)$/);
  return op;
}
async function signIn(page:Page){
  await page.goto(url);await page.getByRole('button',{name:'Sign in with an API credential'}).click();await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
}

test('a drifted scene is shown, put back from the device page, and removed with its group',async({page})=>{
  test.setTimeout(120000);
  const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));
  const sent:Record<string,any>[]=[];page.on('request',r=>{if(r.method()==='POST'&&r.url().endsWith('/api/v1/operations'))sent.push(r.postDataJSON());});
  const device=(await get('resources')).items.find((r:any)=>r.external_ids.ieee===switchIeee);
  const output=device.components[0].id;
  const group=(await run('network',network,'group.create',{name:'Hall',members:[output]})).result.group_id;
  expect((await run('network',network,'binding.set',{source:output,cluster:6,destination:{kind:'group',id:group}})).status).toBe('succeeded');
  const scene=(await run('network',network,'scene.store',{name:'Night',execution:'device',group_id:group,zigbee_scene_id:3,values:[{component_id:output,values:{on:false}}]})).result.scene_id;
  // The switch loses its tables and stops answering; a read of the scene finds it gone.
  await writeFile(join(directory,'reset'),switchIeee);await writeFile(join(directory,'silent'),switchIeee);
  expect((await run('scene',scene,'scene.read',{})).status).toBe('failed');
  // The drift starts a reconciliation on its own; the silent switch leaves it unknown.
  await expect.poll(async()=>(await get('operations?limit=100')).items.find((o:any)=>o.action==='device.reconcile')?.status,{timeout:15000}).toBe('unknown');
  expect((await get('scenes/'+scene)).status).toBe('drifted');

  await page.setViewportSize({width:1440,height:1000});
  await signIn(page);
  await page.getByRole('button',{name:'Groups & scenes',exact:true}).click();await page.getByRole('button',{name:'Scenes',exact:true}).click();
  const night=page.getByRole('article',{name:'Scene Night'});
  await expect(night.locator('.badge')).toHaveText('lost on the device');
  await expect(night.getByText('A device lost this stored scene. zeesm stores it again when the device answers.')).toBeVisible();
  await page.screenshot({path:'test-results/reconciliation-drifted-scene.png',fullPage:true});

  // The switch answers again; Check now on its page puts the scene back.
  await rm(join(directory,'silent'));
  await page.getByRole('button',{name:'Devices',exact:true}).click();await page.getByRole('button',{name:'Emulated switch',exact:true}).click();
  await page.getByRole('group',{name:'Views of Emulated switch'}).getByRole('button',{name:'Maintenance',exact:true}).click();
  const records=page.getByRole('region',{name:'Groups, bindings and scenes on the device'});
  await expect(records.getByText('zeesm checks them by itself when the device joins again or a check finds something missing, and puts back what the device lost.')).toBeVisible();
  await page.screenshot({path:'test-results/reconciliation-device-check.png',fullPage:true});
  await records.getByRole('button',{name:'Check now',exact:true}).click();
  await expect.poll(()=>sent.find(b=>b.action==='device.reconcile')?.target).toEqual({kind:'resource',id:device.id});
  await expect.poll(async()=>(await get('scenes/'+scene)).status,{timeout:15000}).toBe('confirmed');
  const checked=(await get('operations?limit=100')).items.find((o:any)=>o.action==='device.reconcile'&&o.target.id===device.id&&o.status==='succeeded');
  expect(checked.outcomes.find((o:any)=>o.kind==='scene').status).toBe('reapplied');
  await page.getByRole('button',{name:'Groups & scenes',exact:true}).click();await page.getByRole('button',{name:'Scenes',exact:true}).click();
  await expect(night.locator('.badge')).toHaveText('confirmed');

  // Removing the group says what goes with it and removes the binding and the scene too.
  await page.getByRole('button',{name:'Groups',exact:true}).click();
  const hall=page.getByRole('article',{name:'Group Hall'});
  await hall.getByRole('button',{name:'Remove group',exact:true}).click();
  await expect(hall.getByText('Remove this group from its devices? Bindings to the group and its device scenes are removed too. Individual devices remain paired.')).toBeVisible();
  await page.screenshot({path:'test-results/reconciliation-group-removal.png',fullPage:true});
  await hall.getByRole('button',{name:'Confirm removal',exact:true}).click();
  await removed(page,hall,'Group removed.');
  expect(sent.find(b=>b.action==='group.remove')?.arguments).toEqual({detach:true});
  expect((await get('scenes')).items.some((s:any)=>s.id===scene)).toBe(false);
  expect((await get('bindings')).items.some((b:any)=>b.destination.id===group)).toBe(false);

  // Narrow screens keep the device check readable.
  await page.setViewportSize({width:390,height:844});
  await page.goto(`${url}/#/devices/${device.id}/maintenance`);
  await expect(records.getByRole('button',{name:'Check now',exact:true})).toBeVisible();
  expect(await page.evaluate(()=>document.documentElement.scrollWidth<=window.innerWidth)).toBe(true);
  await page.screenshot({path:'test-results/reconciliation-device-check-mobile.png',fullPage:true});
  expect(errors).toEqual([]);
});
