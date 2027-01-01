import {test,expect} from '@playwright/test';
import {spawn,type ChildProcess} from 'node:child_process';
import {mkdtemp,writeFile,readFile,rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {randomBytes,randomUUID} from 'node:crypto';
import {connect} from 'node:net';
import {stopChildren} from './processes';
// Storing a device scene on two host-stack lights: one takes the values with Add Scene and
// keeps its state, the other implements no add command and is set to the values and stored,
// which its outcome says in plain words.
const children:ChildProcess[]=[],token=randomBytes(32).toString('hex'),url='http://127.0.0.1:18873';
const headers={Authorization:'Bearer '+token,'Content-Type':'application/json'};
const network='3f6b9c2e-8d41-4a7e-b5c0-1e9d2a7f4c86';let directory='';
const listening=()=>new Promise<boolean>(ok=>{const s=connect(19173,'127.0.0.1',()=>{s.destroy();ok(true)});s.on('error',()=>ok(false))});
const get=async(path:string)=>(await fetch(url+'/api/v1/'+path,{headers})).json();
async function run(kind:string,id:string,action:string,args:object){
 const current=kind==='network'?(await get('networks/'+id)).revision:undefined;
 const receipt=await(await fetch(url+'/api/v1/operations',{method:'POST',headers,body:JSON.stringify({request_id:randomUUID(),admit_before:new Date(Date.now()+30000).toISOString(),target:{kind,id},action,arguments:args,timeout_ms:15000,expected_revision:current})})).json();
 let op:any={status:'queued'};
 await expect.poll(async()=>{op=await get('operations/'+receipt.operation_id);return op.status},{timeout:30000}).not.toMatch(/^(queued|running)$/);
 return op;
}
test.beforeAll(async()=>{
 directory=await mkdtemp(join(tmpdir(),'zeesm-scene-store-ui-'));await writeFile(join(directory,'token'),token,{mode:0o600});
 await writeFile(join(directory,'config.toml'),['data_dir='+JSON.stringify(join(directory,'data')),'[device_setup]','enabled=false','[host_stack]','enabled=true','[api]','unix_socket=""','listen="127.0.0.1:18873"','token_file='+JSON.stringify(join(directory,'token')),'[ui]','enabled=true','assets_dir='+JSON.stringify(resolve('dist')),'[[networks]]','id="'+network+'"','name="Hallway"','backend="zhs"','transport="tcp:127.0.0.1:19173"','mode="attach"','autostart=false'].join('\n'));
 children.push(spawn('../target/debug/zeesm-rcp-emulator',['--listen','127.0.0.1:19173','--devices','light,light','--seed','7','--state-dir',join(directory,'peers'),'--scene-add-unsupported'],{stdio:'inherit'}));
 await expect.poll(listening).toBe(true);
 children.push(spawn('../target/debug/zeesm',['serve','--config',join(directory,'config.toml')],{stdio:'inherit'}));
 await expect.poll(async()=>{try{return(await get('networks/'+network)).state}catch{return ''}},{timeout:20000}).toBe('stopped');
 for(const [action,args] of [['network.create',{channel:15}],['network.start',{}],['network.permit_join',{seconds:120}]] as const)expect((await run('network',network,action,args)).status).toBe('succeeded');
 await expect.poll(async()=>(await get('resources')).items.filter((r:any)=>r.availability==='online'&&r.components.length>0).length,{timeout:60000}).toBe(2);
});
test.afterAll(async()=>{await stopChildren(children);if(directory)await rm(directory,{recursive:true,force:true})});
test('a device scene is stored without changing a light, and a light that had to change says so',async({page})=>{
 test.setTimeout(120000);
 const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));
 // The light that takes no scene values is the emulator's first device.
 const refusing='0x'+JSON.parse(await readFile(join(directory,'peers','peer-0.json'),'utf8')).ieee;
 // Both emulated lights report the same model; distinct names tell them apart on the screen.
 for(const light of (await get('resources')).items as any[]){
  const renamed=await(await fetch(url+'/api/v1/operations',{method:'POST',headers,body:JSON.stringify({request_id:randomUUID(),admit_before:new Date(Date.now()+30000).toISOString(),target:{kind:'resource',id:light.id},action:'device.rename',arguments:{name:light.external_ids.ieee===refusing?'Porch light':'Desk light'},timeout_ms:15000,expected_revision:light.revision})})).json();
  await expect.poll(async()=>(await get('operations/'+renamed.operation_id)).status).toBe('succeeded');
 }
 const lights=(await get('resources')).items as any[];
 const output=(r:any)=>r.components.find((c:any)=>c.capabilities.some((v:any)=>v.id==='zeesm.switch'));
 const changed=lights.find(r=>r.external_ids.ieee===refusing),kept=lights.find(r=>r.external_ids.ieee!==refusing);
 expect([changed.name,kept.name]).toEqual(['Porch light','Desk light']);
 for(const light of [changed,kept])expect((await run('component',output(light).id,'switch.set',{on:true})).status).toBe('succeeded');
 expect((await run('network',network,'group.create',{name:'Hall',zigbee_group_id:31,members:lights.map(r=>output(r).id)})).status).toBe('succeeded');
 await page.goto(url);await page.getByRole('button',{name:'Sign in with an API credential'}).click();await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
 await page.getByRole('button',{name:'Groups & scenes',exact:true}).click();await page.getByRole('button',{name:'Scenes',exact:true}).click();
 await page.getByLabel('Scene name',{exact:true}).fill('Night');await page.getByLabel('Scene execution').selectOption('device');await page.getByLabel('Scene group').selectOption({label:'Hall'});
 for(const light of [changed,kept]){const label=`${light.name} · ${output(light).key}`;await page.getByLabel(label,{exact:true}).check();await page.getByLabel(`Scene value ${label}`,{exact:true}).selectOption('off')}
 await page.getByRole('button',{name:'Save scene',exact:true}).click();
 const scene=page.getByRole('article',{name:'Scene Night'});
 const note='The light was set to these values to store them, because this device does not accept scene values directly.';
 await expect(scene.getByText(`${changed.name} · ${output(changed).key}: confirmed · ${note}`,{exact:true})).toBeVisible({timeout:30000});
 await expect(scene.getByText(`${kept.name} · ${output(kept).key}: confirmed`,{exact:true})).toBeVisible();
 await expect(scene.getByText(note,{exact:false})).toHaveCount(1);
 // Storing turned only the light that takes no scene values off.
 const peers=await Promise.all([0,1].map(async i=>JSON.parse(await readFile(join(directory,'peers',`peer-${i}.json`),'utf8'))));
 expect(peers.map(p=>p.on)).toEqual([false,true]);
 await page.screenshot({path:'test-results/scene-store-light-changed.png',fullPage:true});
 expect(errors).toEqual([]);
});

test('a device scene is saved from how the lights look now, without changing them',async({page})=>{
 test.setTimeout(120000);
 const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));
 const lights=(await get('resources')).items as any[];
 const output=(r:any)=>r.components.find((c:any)=>c.capabilities.some((v:any)=>v.id==='zeesm.switch'));
 // One light on, one off: the scene takes them as they are.
 const [first,second]=lights;
 expect((await run('component',output(first).id,'switch.set',{on:true})).status).toBe('succeeded');
 expect((await run('component',output(second).id,'switch.set',{on:false})).status).toBe('succeeded');
 const peers=async()=>Promise.all([0,1].map(async i=>JSON.parse(await readFile(join(directory,'peers',`peer-${i}.json`),'utf8')).on));
 const before=await peers();
 await page.goto(url);await page.getByRole('button',{name:'Sign in with an API credential'}).click();await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
 await page.getByRole('button',{name:'Groups & scenes',exact:true}).click();await page.getByRole('button',{name:'Scenes',exact:true}).click();
 await page.getByLabel('Scene name',{exact:true}).fill('As they are');await page.getByLabel('Scene execution').selectOption('device');await page.getByLabel('Scene group').selectOption({label:'Hall'});await page.getByLabel('Device scene ID').fill('2');
 await page.getByRole('button',{name:'Save how they look now',exact:true}).click();
 const scene=page.getByRole('article',{name:'Scene As they are'});
 await expect(scene.getByText(`${first.name} · ${output(first).key}: On`,{exact:true})).toBeVisible({timeout:30000});
 await expect(scene.getByText(`${second.name} · ${output(second).key}: Off`,{exact:true})).toBeVisible();
 await expect(scene.getByText(`${first.name} · ${output(first).key}: confirmed`,{exact:true})).toBeVisible();
 await expect(scene.getByText(`${second.name} · ${output(second).key}: confirmed`,{exact:true})).toBeVisible();
 // Nothing changed on the lights; each stored its own state.
 expect(await peers()).toEqual(before);
 const stored=(await get('scenes')).items.find((s:any)=>s.name==='As they are');
 expect(stored.outcomes.every((o:any)=>o.stored_with==='store_current_state'||o.stored_with==='add_scene')).toBe(true);
 await page.screenshot({path:'test-results/scene-store-as-they-are.png',fullPage:true});
 expect(errors).toEqual([]);
});
