import {test,expect} from '@playwright/test';
import {spawn,type ChildProcess} from 'node:child_process';
import {mkdtemp,writeFile,rm} from 'node:fs/promises';
import {existsSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {randomBytes} from 'node:crypto';
import {connect} from 'node:net';
import {stopChildren} from './processes';
// A host-stack network moves onto a Z-Stack radio. The move loses power after its writes and the
// radio is replaced by a blank one: the Backups screen checks the unfinished move, shows a fresh
// review and completes the move after the standard question.
const children:ChildProcess[]=[],token=randomBytes(32).toString('hex'),url='http://127.0.0.1:18947';
const network='2b7c9e41-5d3a-4f86-b0e2-7a1c4d9f3e58',host='3c8daf52-6e4b-4097-81f3-8b2d5eaf4f69',zstack='4d9eb063-7f5c-41a8-9204-9c3e6fb05a7a';
const headers={Authorization:'Bearer '+token,'Content-Type':'application/json'};
let directory='',daemon:ChildProcess|null=null,radio:ChildProcess|null=null;
const listening=(port:number)=>new Promise<boolean>(ok=>{const s=connect(port,'127.0.0.1',()=>{s.destroy();ok(true)});s.on('error',()=>ok(false))});
const configure=(coordinator:string)=>writeFile(join(directory,'config.toml'),['data_dir='+JSON.stringify(join(directory,'data')),'[host_stack]','enabled=true','[api]','unix_socket=""','listen="127.0.0.1:18947"','token_file='+JSON.stringify(join(directory,'token')),'[ui]','enabled=true','assets_dir='+JSON.stringify(resolve('dist')),
 '[[coordinators]]','id="'+host+'"','name="Host radio"','backend="zhs"','transport="tcp:127.0.0.1:19247"',
 '[[coordinators]]','id="'+zstack+'"','name="Z-Stack radio"','backend="znp"','transport="tcp:127.0.0.1:19248"',
 '[[networks]]','id="'+network+'"','name="Workshop"','coordinator_id="'+coordinator+'"','mode="attach"','autostart=false'].join('\n'));
const read=async()=>{try{return await(await fetch(url+'/api/v1/networks/'+network,{headers})).json()}catch{return {}}};
async function serve(){daemon=spawn('../target/debug/zeesm',['serve','--config',join(directory,'config.toml')],{stdio:'inherit'});await expect.poll(async()=>(await read()).state,{timeout:30000}).toBe('stopped')}
// A blank Z-Stack radio with the CC2674P10 build's tables, which can lose power after a restore's
// writes.
async function zstackRadio(powerLoss:boolean){radio=spawn('../target/debug/zeesm-znp-emulator',['--listen','127.0.0.1:19248','--formation','blank','--table-sizes','300,300,3,3',...(powerLoss?['--power-off-after-restore',join(directory,'powered-off')]:[])],{stdio:'inherit'});await expect.poll(()=>listening(19248)).toBe(true)}
async function operation(action:string,args:object,timeout=15000){
 const current=await read();
 const receipt=await(await fetch(url+'/api/v1/operations',{method:'POST',headers,body:JSON.stringify({request_id:crypto.randomUUID(),admit_before:new Date(Date.now()+30000).toISOString(),target:{kind:'network',id:network},action,arguments:args,timeout_ms:timeout,expected_revision:current.revision})})).json();
 let op:{status:string;error?:{code:string;radio_move:{from:string;to:string;radio:string}}}={status:'queued'};
 await expect.poll(async()=>{op=await(await fetch(url+'/api/v1/operations/'+receipt.operation_id,{headers})).json();return op.status},{timeout:60000}).not.toMatch(/^(queued|running)$/);
 return op;
}
test.beforeAll(async()=>{
 test.setTimeout(180000);
 directory=await mkdtemp(join(tmpdir(),'zeesm-unfinished-move-ui-'));await writeFile(join(directory,'token'),token,{mode:0o600});
 await configure(host);
 children.push(spawn('../target/debug/zeesm-rcp-emulator',['--listen','127.0.0.1:19247','--hwaddr','00:12:4b:00:00:00:0c:01','--devices','light','--seed','7','--state-dir',join(directory,'peers')],{stdio:'inherit'}));
 await expect.poll(()=>listening(19247)).toBe(true);
 await zstackRadio(true);
 await serve();
 expect((await operation('network.create',{channel:15})).status).toBe('succeeded');
 expect((await operation('network.start',{})).status).toBe('succeeded');
 const stopped=await operation('network.stop',{}) as {status:string;result?:{checkpoint_refresh:string}};
 expect(stopped.status).toBe('succeeded');expect(stopped.result?.checkpoint_refresh).toBe('saved');
 // The file gives the network the Z-Stack radio; the move is reviewed, accepted and loses power.
 await stopChildren([daemon!]);await configure(zstack);await serve();
 const review=await operation('network.recover',{});
 expect(review.error?.code).toBe('radio_type_changed');
 const move=review.error!.radio_move;
 expect((await operation('network.recover',{accept_firmware_change:{from:move.from,to:move.to},adopt_radio:move.radio})).status).toBe('unknown');
 expect(existsSync(join(directory,'powered-off'))).toBe(true);
 // The radio is replaced by a blank one: it holds nothing of the move and has its own address.
 await stopChildren([radio!]);await rm(join(directory,'powered-off'));await zstackRadio(false);
});
test.afterAll(async()=>{if(daemon)await stopChildren([daemon]);if(radio)await stopChildren([radio]);await stopChildren(children);if(directory)await rm(directory,{recursive:true,force:true})});
test('an unfinished move whose radio is blank again is reviewed and completed from the Backups screen',async({page})=>{
 test.setTimeout(120000);
 const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));await page.setViewportSize({width:1440,height:1300});
 await page.goto(url);await page.getByRole('button',{name:'Sign in with an API credential'}).click();await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
 await page.getByRole('button',{name:'Networks',exact:true}).click();
 const card=page.getByRole('article',{name:'Workshop'});
 await expect(card.getByRole('alert',{name:'Unfinished restore'})).toBeVisible({timeout:30000});
 await card.getByRole('button',{name:'Backups',exact:true}).click();
 const recovery=page.getByRole('region',{name:'Network backups'}).getByRole('region',{name:'Coordinator recovery'});
 // Checking the unfinished move writes nothing and returns a fresh review.
 await recovery.getByRole('button',{name:'Recover coordinator',exact:true}).click();
 await page.getByRole('alertdialog',{name:'Recover the coordinator of Workshop?',exact:true}).getByRole('button',{name:'Recover coordinator',exact:true}).click();
 const review=recovery.getByRole('group',{name:'Move to this radio',exact:true});
 await expect(review).toContainText('The radio takes the network\'s coordinator address 0x00124b0000000c01, so devices keep their trust center.',{timeout:30000});
 await expect(review).toContainText('Nothing was written yet.');
 await page.screenshot({path:'test-results/unfinished-move-review.png',fullPage:true});
 await review.getByRole('button',{name:'Move the network to this radio',exact:true}).click();
 await page.getByRole('alertdialog',{name:'Move Workshop to this radio?',exact:true}).getByRole('button',{name:'Move the network to this radio',exact:true}).click();
 await expect(recovery.getByText('The network moved onto the Z-Stack radio with its keys, counters and devices.',{exact:true})).toBeVisible({timeout:60000});
 await page.screenshot({path:'test-results/unfinished-move-done.png',fullPage:true});
 // The unfinished move ended failed, replaced by the reviewed one.
 const operations=await(await fetch(url+'/api/v1/operations',{headers})).json();
 const replaced=operations.items.find((o:{error?:{code:string}})=>o.error?.code==='restore_superseded');
 const moved=operations.items.find((o:{action:string;status:string})=>o.action==='network.recover'&&o.status==='succeeded');
 expect(replaced.status).toBe('failed');expect(replaced.error.replaced_by).toBe(moved.operation_id);
 await recovery.getByRole('button',{name:'Start recovered network',exact:true}).click();
 await expect(page.getByText('1 of 1 Zigbee network running',{exact:true})).toBeVisible({timeout:60000});
 expect(errors).toEqual([]);
});
