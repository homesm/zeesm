import {test,expect} from '@playwright/test';
import {spawn,type ChildProcess} from 'node:child_process';
import {mkdtemp,writeFile,rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {randomBytes} from 'node:crypto';
import {connect} from 'node:net';
import {stopChildren} from './processes';
// A host-stack network whose radio co-processor is replaced: the gateway still holds the network,
// so Start refuses the unknown radio and the user moves the network to it, keeping its devices
// paired, after reviewing both addresses.
const children:ChildProcess[]=[],token=randomBytes(32).toString('hex'),url='http://127.0.0.1:18861';
const network='5c1e8a2f-3b7d-4e9a-a6c4-2d0f1e8b7a63';let directory='';
const listening=()=>new Promise<boolean>(ok=>{const s=connect(19161,'127.0.0.1',()=>{s.destroy();ok(true)});s.on('error',()=>ok(false))});
const radio=(hwaddr:string)=>spawn('../target/debug/zeesm-rcp-emulator',['--listen','127.0.0.1:19161','--hwaddr',hwaddr,'--devices','light','--seed','7','--state-dir',join(directory,'peers')],{stdio:'inherit'});
async function operation(action:string,args:object){
 const headers={Authorization:'Bearer '+token,'Content-Type':'application/json'};
 const current=await(await fetch(url+'/api/v1/networks/'+network,{headers})).json();
 const receipt=await(await fetch(url+'/api/v1/operations',{method:'POST',headers,body:JSON.stringify({request_id:crypto.randomUUID(),admit_before:new Date(Date.now()+30000).toISOString(),target:{kind:'network',id:network},action,arguments:args,timeout_ms:15000,expected_revision:current.revision})})).json();
 let op:{status:string}={status:'queued'};
 await expect.poll(async()=>{op=await(await fetch(url+'/api/v1/operations/'+receipt.operation_id,{headers})).json();return op.status},{timeout:30000}).not.toMatch(/^(queued|running)$/);
 return op;
}
test.beforeAll(async()=>{
 directory=await mkdtemp(join(tmpdir(),'zeesm-host-stack-move-ui-'));await writeFile(join(directory,'token'),token,{mode:0o600});
 const config=['data_dir='+JSON.stringify(join(directory,'data')),'[host_stack]','enabled=true','[api]','unix_socket=""','listen="127.0.0.1:18861"','token_file='+JSON.stringify(join(directory,'token')),'[ui]','enabled=true','assets_dir='+JSON.stringify(resolve('dist')),'[[networks]]','id="'+network+'"','name="Workshop"','backend="zhs"','transport="tcp:127.0.0.1:19161"','mode="attach"','autostart=false'].join('\n');
 await writeFile(join(directory,'config.toml'),config);
 children.push(radio('00:12:4b:00:00:00:00:01'));
 await expect.poll(listening).toBe(true);
 children.push(spawn('../target/debug/zeesm',['serve','--config',join(directory,'config.toml')],{stdio:'inherit'}));
 await expect.poll(async()=>{try{return(await(await fetch(url+'/api/v1/networks/'+network,{headers:{Authorization:'Bearer '+token}})).json()).state}catch{return ''}}).toBe('stopped');
 expect((await operation('network.create',{channel:15})).status).toBe('succeeded');
});
test.afterAll(async()=>{await stopChildren(children);if(directory)await rm(directory,{recursive:true,force:true})});
test('a host-stack network moves to a replaced radio after the user reviews both addresses',async({page})=>{
 test.setTimeout(120000);
 const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));await page.setViewportSize({width:1440,height:1300});
 // The radio co-processor is replaced by one with another address.
 const first=children.shift()!;await stopChildren([first]);
 children.unshift(radio('00:12:4b:00:00:00:00:02'));
 await expect.poll(listening).toBe(true);
 await page.goto(url);await page.getByRole('button',{name:'Sign in with an API credential'}).click();await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
 await page.getByRole('button',{name:'Networks',exact:true}).click();
 const card=page.getByRole('article',{name:'Workshop'});
 await card.getByRole('button',{name:'Start network',exact:true}).click();
 const refusal=card.getByRole('alert');
 await expect(refusal).toContainText("This radio does not match the network's saved coordinator. If you replaced the radio, the gateway can move the network to it and keep its devices paired.",{timeout:30000});
 await page.screenshot({path:'test-results/host-stack-move-refused.png',fullPage:true});
 await refusal.getByRole('button',{name:'Review moving the network',exact:true}).click();
 const screen=page.getByRole('region',{name:'Network backups'}),recovery=screen.getByRole('region',{name:'Coordinator recovery'});
 await recovery.getByRole('button',{name:'Recover coordinator',exact:true}).click();
 await page.getByRole('alertdialog',{name:'Recover the coordinator of Workshop?',exact:true}).getByRole('button',{name:'Recover coordinator',exact:true}).click();
 const review=recovery.getByRole('group',{name:'Another radio',exact:true});
 await expect(review.getByRole('heading',{name:'Another radio is attached',exact:true})).toBeVisible({timeout:30000});
 await expect(review).toContainText('This network uses the coordinator address 0x00124b0000000001. The radio attached now is 0x00124b0000000002.');
 await expect(review).toContainText('Nothing was changed yet.');
 // The card explains it; no notice repeats the API wording, which stays in Technical details.
 await expect(page.getByText('adopt_radio').filter({visible:true})).toHaveCount(0);
 await page.screenshot({path:'test-results/host-stack-move-review.png',fullPage:true});
 // Nothing is changed until the move is confirmed in the standard dialog.
 await review.getByRole('button',{name:'Move the network to this radio',exact:true}).click();
 const question=page.getByRole('alertdialog',{name:'Move the network to this radio?',exact:true});
 await expect(question).toContainText('devices stay paired');
 await question.getByRole('button',{name:'Move the network to this radio',exact:true}).click();
 await expect(recovery.getByText('The network moved to the radio 0x00124b0000000002.',{exact:true})).toBeVisible({timeout:30000});
 await expect(review).toHaveCount(0);
 await page.screenshot({path:'test-results/host-stack-move-done.png',fullPage:true});
 await recovery.getByRole('button',{name:'Start recovered network',exact:true}).click();
 await expect(page.getByText('1 of 1 Zigbee network running',{exact:true})).toBeVisible({timeout:30000});
 // The move records the adopted radio; operations carry no confirmation record.
 const operations=await(await fetch(url+'/api/v1/operations',{headers:{Authorization:'Bearer '+token}})).json();
 const moved=operations.items.find((o:{action:string;status:string})=>o.action==='network.recover'&&o.status==='succeeded');
 expect(moved.result.radio_adopted).toBe('0x00124b0000000002');expect(moved).not.toHaveProperty('confirmation');
 await page.setViewportSize({width:390,height:844});expect(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth)).toBe(true);
 expect(errors).toEqual([]);
});
