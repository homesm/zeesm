import {test,expect} from '@playwright/test';
import {spawn,type ChildProcess} from 'node:child_process';
import {mkdtemp,writeFile,rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {randomBytes} from 'node:crypto';
import {connect} from 'node:net';
import {stopChildren} from './processes';
// Two networks on the two radios of one adapter exchange them: after the settings swap the
// assignments, the Backups screen of the first network finds its new radio holding the second
// network, offers to take it from that network after one question, reviews the move and writes
// it; the second network then moves onto the radio the first one left.
const children:ChildProcess[]=[],token=randomBytes(32).toString('hex'),url='http://127.0.0.1:18893';
const garden='6a1f0c3e-2b5d-4c7e-9f81-0a2b3c4d5e6f',patio='7b2e1d4f-3c6e-4d8f-a092-1b3c4d5e6f70';
const zstack='8c3f2e50-4d7f-4e90-b1a3-2c4d5e6f7081',ember='9d4a3f61-5e80-4fa1-82b4-3d5e6f708192';
let directory='';
const listening=(port:number)=>new Promise<boolean>(ok=>{const s=connect(port,'127.0.0.1',()=>{s.destroy();ok(true)});s.on('error',()=>ok(false))});
const headers={Authorization:'Bearer '+token,'Content-Type':'application/json'};
const network=async(id:string)=>(await fetch(url+'/api/v1/networks/'+id,{headers})).json();
async function settled(id:string){
 let op:{status:string}={status:'queued'};
 await expect.poll(async()=>{op=await(await fetch(url+'/api/v1/operations/'+id,{headers})).json();return op.status},{timeout:90000}).not.toMatch(/^(queued|running)$/);
 return op;
}
async function run(id:string,action:string,args:object){
 const revision=(await network(id)).revision;
 const receipt=await(await fetch(url+'/api/v1/operations',{method:'POST',headers,body:JSON.stringify({request_id:crypto.randomUUID(),admit_before:new Date(Date.now()+30000).toISOString(),target:{kind:'network',id},action,arguments:args,timeout_ms:90000,expected_revision:revision})})).json();
 const op=await settled(receipt.operation_id);expect(op.status,JSON.stringify(op)).toBe('succeeded');
}
const coordinators=[{id:zstack,name:'Ultima Z-Stack',backend:'znp',transport:'tcp:127.0.0.1:19413'},{id:ember,name:'Ultima EmberZNet',backend:'ember',transport:'tcp:127.0.0.1:19414'}];
test.beforeAll(async()=>{
 directory=await mkdtemp(join(tmpdir(),'zeesm-radio-exchange-ui-'));await writeFile(join(directory,'token'),token,{mode:0o600});
 const config=['schema_version=1','data_dir='+JSON.stringify(join(directory,'data')),'[backup]','automatic_refresh=false','[device_setup]','enabled=false','[api]','unix_socket=""','listen="127.0.0.1:18893"','token_file='+JSON.stringify(join(directory,'token')),'[ui]','enabled=true','assets_dir='+JSON.stringify(resolve('dist')),
  ...coordinators.flatMap(c=>['[[coordinators]]','id="'+c.id+'"','name="'+c.name+'"','backend="'+c.backend+'"','transport="'+c.transport+'"']),
  '[[networks]]','id="'+garden+'"','name="Garden"','coordinator_id="'+zstack+'"','mode="attach"','autostart=false',
  '[[networks]]','id="'+patio+'"','name="Patio"','coordinator_id="'+ember+'"','mode="attach"','autostart=false'].join('\n');
 await writeFile(join(directory,'config.toml'),config);
 children.push(spawn('../target/debug/zeesm-znp-emulator',['--listen','127.0.0.1:19413','--formation','blank'],{stdio:'inherit'}));
 children.push(spawn('../target/debug/zeesm-ezsp-emulator',['--listen','127.0.0.1:19414','--fragment','--no-network'],{stdio:'inherit'}));
 await expect.poll(()=>listening(19413)).toBe(true);await expect.poll(()=>listening(19414)).toBe(true);
 children.push(spawn('../target/debug/zeesm',['serve','--config',join(directory,'config.toml')],{stdio:'inherit'}));
 await expect.poll(async()=>{try{return(await network(garden)).state}catch{return ''}}).toBe('stopped');
});
test.afterAll(async()=>{await stopChildren(children);if(directory)await rm(directory,{recursive:true,force:true})});
test('two networks exchange the radios of one adapter after one question each',async({page})=>{
 test.setTimeout(300000);
 // Each network forms on its radio, runs and stops, which saves its snapshot.
 for(const [id,channel] of [[garden,20],[patio,25]] as const){
  await run(id,'network.create',{channel});await run(id,'network.start',{});
  await expect.poll(async()=>(await network(id)).state,{timeout:60000}).toBe('ready');
  await run(id,'network.stop',{});
 }
 const before={garden:(await network(garden)).coordinator_identity,patio:(await network(patio)).coordinator_identity};
 // One settings change swaps the assignments; each radio still holds the other network.
 const current=await(await fetch(url+'/api/v1/configuration',{headers})).json();
 const settings={networks:[{id:garden,name:'Garden',coordinator_id:ember,mode:'attach',autostart:false},{id:patio,name:'Patio',coordinator_id:zstack,mode:'attach',autostart:false}],coordinators};
 const saved=await(await fetch(url+'/api/v1/operations',{method:'POST',headers,body:JSON.stringify({request_id:crypto.randomUUID(),admit_before:new Date(Date.now()+30000).toISOString(),target:{kind:'service',id:'daemon'},action:'configuration.networks.set',arguments:{settings},timeout_ms:30000,expected_revision:current.revision})})).json();
 expect((await settled(saved.operation_id)).status).toBe('succeeded');

 const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));await page.setViewportSize({width:1440,height:1400});
 await page.goto(url);await page.getByRole('button',{name:'Sign in with an API credential'}).click();await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
 await page.getByRole('button',{name:'Networks',exact:true}).click();
 await page.getByRole('article',{name:'Garden'}).getByRole('button',{name:'Backups',exact:true}).click();
 let screen=page.getByRole('region',{name:'Network backups'}),recovery=screen.getByRole('region',{name:'Coordinator recovery'});
 await recovery.getByRole('button',{name:'Recover coordinator',exact:true}).click();
 await page.getByRole('alertdialog',{name:'Recover the coordinator of Garden?',exact:true}).getByRole('button',{name:'Recover coordinator',exact:true}).click();
 // The EmberZNet radio holds Patio, which no longer uses it.
 const holder=recovery.getByRole('group',{name:'Radio of another network',exact:true});
 await expect(holder).toContainText('This radio holds Patio',{timeout:60000});
 await expect(holder).toContainText('Nothing was written yet.');
 await page.screenshot({path:'test-results/radio-exchange-holder.png',fullPage:true});
 await holder.getByRole('button',{name:'Take this radio from Patio',exact:true}).click();
 const question=page.getByRole('alertdialog',{name:'Erase Patio from this radio?',exact:true});
 await expect(question).toContainText('Patio keeps its devices and its last backup');
 await question.getByRole('button',{name:'Take this radio from Patio',exact:true}).click();
 // Taking the radio is a move onto another radio type, reviewed before anything is written.
 let move=recovery.getByRole('group',{name:'Move to this radio',exact:true});
 await expect(move).toContainText('The last backup was taken with Z-Stack',{timeout:60000});
 await expect(move).toContainText('The radio attached now runs EmberZNet');
 expect((await network(patio)).coordinator_identity).toEqual(before.patio);
 await move.getByRole('button',{name:'Move the network to this radio',exact:true}).click();
 await page.getByRole('alertdialog',{name:'Move Garden to this radio?',exact:true}).getByRole('button',{name:'Move the network to this radio',exact:true}).click();
 await expect(recovery.getByText('The network moved onto the EmberZNet radio with its keys, counters and devices.',{exact:true})).toBeVisible({timeout:90000});
 await expect(recovery.getByText('The copy of Patio on this radio was erased first. Recover Patio on its new radio next.',{exact:true})).toBeVisible();

 // Patio moves onto the Z-Stack radio Garden left.
 await page.getByRole('button',{name:'Back to networks',exact:true}).click();
 await page.getByRole('article',{name:'Patio'}).getByRole('button',{name:'Backups',exact:true}).click();
 screen=page.getByRole('region',{name:'Network backups'});recovery=screen.getByRole('region',{name:'Coordinator recovery'});
 await recovery.getByRole('button',{name:'Recover coordinator',exact:true}).click();
 await page.getByRole('alertdialog',{name:'Recover the coordinator of Patio?',exact:true}).getByRole('button',{name:'Recover coordinator',exact:true}).click();
 move=recovery.getByRole('group',{name:'Move to this radio',exact:true});
 await expect(move).toContainText('The last backup was taken with EmberZNet',{timeout:60000});
 await move.getByRole('button',{name:'Move the network to this radio',exact:true}).click();
 await page.getByRole('alertdialog',{name:'Move Patio to this radio?',exact:true}).getByRole('button',{name:'Move the network to this radio',exact:true}).click();
 await expect(recovery.getByText('The network moved onto the Z-Stack radio with its keys, counters and devices.',{exact:true})).toBeVisible({timeout:90000});
 for(const id of [garden,patio]){
  await run(id,'network.start',{});
  await expect.poll(async()=>(await network(id)).state,{timeout:60000}).toBe('ready');
 }
 expect((await network(garden)).coordinator_identity).toEqual(before.garden);
 expect((await network(patio)).coordinator_identity).toEqual(before.patio);
 expect((await network(garden)).coordinator_id).toBe(ember);
 await page.setViewportSize({width:390,height:844});expect(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth)).toBe(true);
 expect(errors).toEqual([]);
});
