import {test,expect} from '@playwright/test';
import {spawn,type ChildProcess} from 'node:child_process';
import {mkdtemp,writeFile,rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {randomBytes} from 'node:crypto';
import {connect} from 'node:net';
import {stopChildren} from './processes';
// A Z-Stack network runs and stops; then another application forms its own network on the radio.
// Start changes nothing on that radio: the card shows the network the radio holds and asks before
// overwriting it. Cancelled, nothing is written; confirmed, the other network is erased, the
// network's last backup is written onto the radio and the network starts.
const children:ChildProcess[]=[],token=randomBytes(32).toString('hex'),url='http://127.0.0.1:18975';
const network='81423d5a-bf6e-4c09-94b7-3e0f5ac17d94',radio='92534e6b-c07f-4d1a-a5c8-4f1a6bd28ea5';
const headers={Authorization:'Bearer '+token,'Content-Type':'application/json'};
let directory='',daemon:ChildProcess|null=null,saved:Record<string,unknown>={};
const listening=(port:number)=>new Promise<boolean>(ok=>{const s=connect(port,'127.0.0.1',()=>{s.destroy();ok(true)});s.on('error',()=>ok(false))});
const read=async()=>{try{return await(await fetch(url+'/api/v1/networks/'+network,{headers})).json()}catch{return {}}};
const emulator=(formation:string)=>{const child=spawn('../target/debug/zeesm-znp-emulator',['--listen','127.0.0.1:19275','--formation',formation],{stdio:'inherit'});children.push(child);return child};
async function operation(action:string,args:object,timeout=15000){
 const current=await read();
 const receipt=await(await fetch(url+'/api/v1/operations',{method:'POST',headers,body:JSON.stringify({request_id:crypto.randomUUID(),admit_before:new Date(Date.now()+30000).toISOString(),target:{kind:'network',id:network},action,arguments:args,timeout_ms:timeout,expected_revision:current.revision})})).json();
 let op:{status:string;result?:{checkpoint_refresh?:string}}={status:'queued'};
 await expect.poll(async()=>{op=await(await fetch(url+'/api/v1/operations/'+receipt.operation_id,{headers})).json();return op.status},{timeout:60000}).not.toMatch(/^(queued|running)$/);
 return op;
}
test.beforeAll(async()=>{
 test.setTimeout(180000);
 directory=await mkdtemp(join(tmpdir(),'zeesm-other-network-ui-'));await writeFile(join(directory,'token'),token,{mode:0o600});
 const blank=emulator('blank');await expect.poll(()=>listening(19275)).toBe(true);
 await writeFile(join(directory,'config.toml'),['data_dir='+JSON.stringify(join(directory,'data')),'[api]','unix_socket=""','listen="127.0.0.1:18975"','token_file='+JSON.stringify(join(directory,'token')),'[ui]','enabled=true','assets_dir='+JSON.stringify(resolve('dist')),
  '[[coordinators]]','id="'+radio+'"','name="SMHUB radio"','backend="znp"','transport="tcp:127.0.0.1:19275"',
  '[[networks]]','id="'+network+'"','name="SMHUB test network"','coordinator_id="'+radio+'"','mode="attach"','autostart=false'].join('\n'));
 daemon=spawn('../target/debug/zeesm',['serve','--config',join(directory,'config.toml')],{stdio:'inherit'});
 await expect.poll(async()=>(await read()).state,{timeout:30000}).toBe('stopped');
 expect((await operation('network.create',{channel:15})).status).toBe('succeeded');
 expect((await operation('network.start',{})).status).toBe('succeeded');
 await expect.poll(async()=>(await read()).state,{timeout:30000}).toBe('ready');
 expect((await operation('network.stop',{})).result?.checkpoint_refresh).toBe('saved');
 saved=(await read()).coordinator_identity;
 // Another application formed its own network on the radio.
 await stopChildren([blank]);await expect.poll(()=>listening(19275)).toBe(false);
 emulator('occupied');await expect.poll(()=>listening(19275)).toBe(true);
});
test.afterAll(async()=>{if(daemon)await stopChildren([daemon]);await stopChildren(children);if(directory)await rm(directory,{recursive:true,force:true})});
test('a radio holding another network is overwritten with the network only after the user agrees',async({page})=>{
 test.setTimeout(120000);
 const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));await page.setViewportSize({width:1440,height:1300});
 await page.goto(url);await page.getByRole('button',{name:'Sign in with an API credential'}).click();await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
 await page.getByRole('button',{name:'Networks',exact:true}).click();
 const card=page.getByRole('article',{name:'SMHUB test network'});
 await card.getByRole('button',{name:'Start network',exact:true}).click();
 const other=card.getByRole('group',{name:'Radio with another Zigbee network',exact:true});
 await expect(other).toContainText('The radio holds a different Zigbee network than the one saved for SMHUB test network, so zeesm did not start it and changed nothing on the radio.',{timeout:30000});
 // The card shows the network the radio reported, not the saved one.
 const held=(await read()).blank_radio.other_network;
 expect(held.extended_pan_id).not.toBe((saved as {extended_pan_id:string}).extended_pan_id);
 const shown=other.getByRole('definition');
 await expect(shown).toHaveText(['0x1111',held.extended_pan_id,held.coordinator_ieee]);
 await expect(other.getByRole('button',{name:'Start a fresh network',exact:true})).toHaveCount(0);
 await page.screenshot({path:'test-results/other-network-card.png',fullPage:true});
 // Cancelled, nothing is written.
 await other.getByRole('button',{name:'Overwrite the radio',exact:true}).click();
 const confirm=page.getByRole('alertdialog',{name:'Overwrite the radio with SMHUB test network?',exact:true});
 await expect(confirm).toContainText(`PAN ID 0x1111, extended PAN ID ${held.extended_pan_id}`);
 await expect(confirm).toContainText('No backup of the erased network is kept, and its devices lose their coordinator.');
 await page.screenshot({path:'test-results/other-network-confirm.png',fullPage:true});
 await confirm.getByRole('button',{name:'Cancel',exact:true}).click();
 await expect(confirm).toHaveCount(0);
 const after=await read();
 expect(after.state).toBe('stopped');expect(after.blank_radio.other_network).toEqual(held);
 // Confirmed, the radio takes the network and the network starts.
 await other.getByRole('button',{name:'Overwrite the radio',exact:true}).click();
 await confirm.getByRole('button',{name:'Overwrite the radio',exact:true}).click();
 await expect(page.getByText('1 of 1 Zigbee network running',{exact:true})).toBeVisible({timeout:90000});
 const ready=await read();
 expect(ready.state).toBe('ready');expect(ready.coordinator_identity).toEqual(saved);expect(ready.blank_radio).toBeUndefined();
 await expect(card.getByRole('group',{name:'Radio with another Zigbee network',exact:true})).toHaveCount(0);
 await page.screenshot({path:'test-results/other-network-running.png',fullPage:true});
 expect(errors).toEqual([]);
});
