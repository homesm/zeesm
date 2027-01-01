import {test,expect} from '@playwright/test';
import {spawn,type ChildProcess} from 'node:child_process';
import {mkdtemp,writeFile,rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {randomBytes} from 'node:crypto';
import {connect} from 'node:net';
import {stopChildren} from './processes';
// A Z-Stack network moves to the host stack, runs there and stops; its settings then name the
// Z-Stack radio again, which still holds the network as it was before the move. Start never
// starts that older copy: the card says so and leads to the move back, whose review and result
// say that the copy is erased first.
const children:ChildProcess[]=[],token=randomBytes(32).toString('hex'),url='http://127.0.0.1:18963';
const network='5e1f0a27-8c3b-4d96-a1e4-0b7c2d9f4a61',zstack='6f201b38-9d4c-4ea7-b2f5-1c8d3eaf5b72',host='70312c49-ae5d-4fb8-83a6-2d9e4fb06c83';
const headers={Authorization:'Bearer '+token,'Content-Type':'application/json'};
let directory='',daemon:ChildProcess|null=null;
const listening=(port:number)=>new Promise<boolean>(ok=>{const s=connect(port,'127.0.0.1',()=>{s.destroy();ok(true)});s.on('error',()=>ok(false))});
const configure=(coordinator:string)=>writeFile(join(directory,'config.toml'),['data_dir='+JSON.stringify(join(directory,'data')),'[host_stack]','enabled=true','[api]','unix_socket=""','listen="127.0.0.1:18963"','token_file='+JSON.stringify(join(directory,'token')),'[ui]','enabled=true','assets_dir='+JSON.stringify(resolve('dist')),
 '[[coordinators]]','id="'+zstack+'"','name="Z-Stack radio"','backend="znp"','transport="tcp:127.0.0.1:19263"',
 '[[coordinators]]','id="'+host+'"','name="Host radio"','backend="zhs"','transport="tcp:127.0.0.1:19264"',
 '[[networks]]','id="'+network+'"','name="Workshop"','coordinator_id="'+coordinator+'"','mode="attach"','autostart=false'].join('\n'));
const read=async()=>{try{return await(await fetch(url+'/api/v1/networks/'+network,{headers})).json()}catch{return {}}};
async function serve(){daemon=spawn('../target/debug/zeesm',['serve','--config',join(directory,'config.toml')],{stdio:'inherit'});await expect.poll(async()=>(await read()).state,{timeout:30000}).toBe('stopped')}
async function operation(action:string,args:object,timeout=15000){
 const current=await read();
 const receipt=await(await fetch(url+'/api/v1/operations',{method:'POST',headers,body:JSON.stringify({request_id:crypto.randomUUID(),admit_before:new Date(Date.now()+30000).toISOString(),target:{kind:'network',id:network},action,arguments:args,timeout_ms:timeout,expected_revision:current.revision})})).json();
 let op:{status:string;error?:{code:string;radio_move:{from:string;to:string}};result?:{checkpoint_refresh?:string}}={status:'queued'};
 await expect.poll(async()=>{op=await(await fetch(url+'/api/v1/operations/'+receipt.operation_id,{headers})).json();return op.status},{timeout:60000}).not.toMatch(/^(queued|running)$/);
 return op;
}
test.beforeAll(async()=>{
 test.setTimeout(240000);
 directory=await mkdtemp(join(tmpdir(),'zeesm-outdated-copy-ui-'));await writeFile(join(directory,'token'),token,{mode:0o600});
 children.push(spawn('../target/debug/zeesm-znp-emulator',['--listen','127.0.0.1:19263','--formation','blank'],{stdio:'inherit'}));
 children.push(spawn('../target/debug/zeesm-rcp-emulator',['--listen','127.0.0.1:19264','--devices','light','--seed','7','--state-dir',join(directory,'peers')],{stdio:'inherit'}));
 await expect.poll(()=>listening(19263)).toBe(true);await expect.poll(()=>listening(19264)).toBe(true);
 await configure(zstack);await serve();
 expect((await operation('network.create',{channel:15})).status).toBe('succeeded');
 expect((await operation('network.start',{})).status).toBe('succeeded');
 expect((await operation('network.stop',{})).result?.checkpoint_refresh).toBe('saved');
 // The file gives the network the host radio; the move is reviewed and accepted, and the
 // network runs there and stops.
 await stopChildren([daemon!]);await configure(host);await serve();
 const review=await operation('network.recover',{});
 expect(review.error?.code).toBe('radio_type_changed');
 const move=review.error!.radio_move;
 expect((await operation('network.recover',{accept_firmware_change:{from:move.from,to:move.to}})).status).toBe('succeeded');
 expect((await operation('network.start',{})).status).toBe('succeeded');
 await expect.poll(async()=>(await read()).state,{timeout:30000}).toBe('ready');
 expect((await operation('network.stop',{})).result?.checkpoint_refresh).toBe('saved');
 // The file names the Z-Stack radio again, which still holds the network as it was.
 await stopChildren([daemon!]);await configure(zstack);await serve();
});
test.afterAll(async()=>{if(daemon)await stopChildren([daemon]);await stopChildren(children);if(directory)await rm(directory,{recursive:true,force:true})});
test('a radio the network moved away from is not started and the move back replaces its older copy',async({page})=>{
 test.setTimeout(120000);
 const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));await page.setViewportSize({width:1440,height:1300});
 await page.goto(url);await page.getByRole('button',{name:'Sign in with an API credential'}).click();await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
 await page.getByRole('button',{name:'Networks',exact:true}).click();
 const card=page.getByRole('article',{name:'Workshop'});
 await card.getByRole('button',{name:'Start network',exact:true}).click();
 const copy=card.getByRole('group',{name:'Radio with an older copy of the network',exact:true});
 await expect(copy).toContainText('This radio holds an older copy of this network, from before the network moved to another radio, so zeesm does not start it.',{timeout:30000});
 await expect(copy).toContainText('The last backup was taken on another radio; review moving the network to this radio before it is restored.');
 await expect(copy).toContainText('A fresh network needs a radio without a network.');
 await expect(copy.getByRole('button',{name:'Start a fresh network',exact:true})).toHaveCount(0);
 expect((await read()).state).toBe('stopped');
 await page.screenshot({path:'test-results/outdated-copy-card.png',fullPage:true});
 // The move back is reviewed on the Backups screen.
 await copy.getByRole('button',{name:'Restore the last backup',exact:true}).click();
 const recovery=page.getByRole('region',{name:'Network backups'}).getByRole('region',{name:'Coordinator recovery'});
 await recovery.getByRole('button',{name:'Recover coordinator',exact:true}).click();
 await page.getByRole('alertdialog',{name:'Recover the coordinator of Workshop?',exact:true}).getByRole('button',{name:'Recover coordinator',exact:true}).click();
 const review=recovery.getByRole('group',{name:'Move to this radio',exact:true});
 const erased='The radio holds an older copy of this network from before it moved away. That copy is erased first, because its frame counters are behind the ones the network used since.';
 await expect(review).toContainText(erased,{timeout:30000});
 await expect(review).toContainText('Nothing was written yet.');
 await page.screenshot({path:'test-results/outdated-copy-review.png',fullPage:true});
 await review.getByRole('button',{name:'Move the network to this radio',exact:true}).click();
 const confirm=page.getByRole('alertdialog',{name:'Move Workshop to this radio?',exact:true});
 await expect(confirm).toContainText(erased);
 await confirm.getByRole('button',{name:'Move the network to this radio',exact:true}).click();
 await expect(recovery.getByText('The older copy of the network on this radio was erased first.',{exact:true})).toBeVisible({timeout:60000});
 await expect(recovery.getByText('The network moved onto the Z-Stack radio with its keys, counters and devices.',{exact:true})).toBeVisible();
 await page.screenshot({path:'test-results/outdated-copy-done.png',fullPage:true});
 await recovery.getByRole('button',{name:'Start recovered network',exact:true}).click();
 await expect(page.getByText('1 of 1 Zigbee network running',{exact:true})).toBeVisible({timeout:60000});
 expect(errors).toEqual([]);
});
