import {test,expect} from '@playwright/test';
import {spawn,type ChildProcess} from 'node:child_process';
import {mkdtemp,writeFile,rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {randomBytes} from 'node:crypto';
import {connect} from 'node:net';
import {stopChildren} from './processes';
// A configuration file that gives an established network a radio its coordinator state cannot
// move to: the gateway still starts, keeps the network stopped and says why and how back.
const children:ChildProcess[]=[],token=randomBytes(32).toString('hex'),url='http://127.0.0.1:18937';
const network='8d2f4a61-7c3e-4b5a-9e1d-0f6a2b4c8e17',headers={Authorization:'Bearer '+token,'Content-Type':'application/json'};
let directory='',daemon:ChildProcess|null=null;
const listening=()=>new Promise<boolean>(ok=>{const s=connect(19237,'127.0.0.1',()=>{s.destroy();ok(true)});s.on('error',()=>ok(false))});
const configure=(radio:string[])=>writeFile(join(directory,'config.toml'),['data_dir='+JSON.stringify(join(directory,'data')),'[host_stack]','enabled=true','[api]','unix_socket=""','listen="127.0.0.1:18937"','token_file='+JSON.stringify(join(directory,'token')),'[ui]','enabled=true','assets_dir='+JSON.stringify(resolve('dist')),'[[networks]]','id="'+network+'"','name="Workshop"',...radio,'mode="attach"','autostart=false'].join('\n'));
const read=async()=>{try{return await(await fetch(url+'/api/v1/networks/'+network,{headers})).json()}catch{return {}}};
async function serve(){daemon=spawn('../target/debug/zeesm',['serve','--config',join(directory,'config.toml')],{stdio:'inherit'});await expect.poll(async()=>(await read()).state,{timeout:30000}).toBe('stopped')}
async function submit(action:string,args:object){
 const current=await read();
 return fetch(url+'/api/v1/operations',{method:'POST',headers,body:JSON.stringify({request_id:crypto.randomUUID(),admit_before:new Date(Date.now()+30000).toISOString(),target:{kind:'network',id:network},action,arguments:args,timeout_ms:15000,expected_revision:current.revision})});
}
test.beforeAll(async()=>{
 directory=await mkdtemp(join(tmpdir(),'zeesm-migration-required-ui-'));await writeFile(join(directory,'token'),token,{mode:0o600});
 await configure(['backend="zhs"','transport="tcp:127.0.0.1:19237"']);
 children.push(spawn('../target/debug/zeesm-rcp-emulator',['--listen','127.0.0.1:19237','--devices','light','--seed','7','--state-dir',join(directory,'peers')],{stdio:'inherit'}));
 await expect.poll(listening).toBe(true);
 await serve();
 const receipt=await(await submit('network.create',{channel:15})).json();
 await expect.poll(async()=>(await(await fetch(url+'/api/v1/operations/'+receipt.operation_id,{headers})).json()).status,{timeout:30000}).toBe('succeeded');
});
test.afterAll(async()=>{if(daemon)await stopChildren([daemon]);await stopChildren(children);if(directory)await rm(directory,{recursive:true,force:true})});
test('a configuration file with a radio the network cannot move to keeps it stopped and explains the way back',async({page})=>{
 test.setTimeout(120000);
 const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));await page.setViewportSize({width:1440,height:1100});
 // The file now names a radio type no restore writer serves; the gateway starts anyway.
 await stopChildren([daemon!]);
 await configure(['backend="emulator"','transport="tcp:127.0.0.1:9"']);
 await serve();
 const stored=await read();
 expect(stored.diagnostic).toBe('migration_required');expect(stored.backend).toBe('zhs');expect(stored.coordinator_identity).not.toBeNull();
 const start=await submit('network.start',{});
 expect(start.status).toBe(422);expect((await start.json()).code).toBe('migration_required');
 await page.goto(url);await page.getByRole('button',{name:'Sign in with an API credential'}).click();await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
 await page.getByRole('button',{name:'Networks',exact:true}).click();
 const notice=page.getByRole('article',{name:'Workshop'}).getByRole('alert');
 await expect(notice).toContainText('The configuration file gives Workshop a radio that cannot take its Zigbee network, so the network stays stopped and nothing is written to that radio.',{timeout:30000});
 await expect(notice).toContainText('Assign its previous radio again in the network settings, or a Z-Stack, EmberZNet, ZigbeeHostStack, deCONZ or ESPZB radio, which the network can then move to.');
 await expect(notice.getByRole('button',{name:'Edit network',exact:true})).toBeVisible();
 // The gateway's own words stay under Technical details.
 await expect(page.getByText('network.recover').filter({visible:true})).toHaveCount(0);
 await page.screenshot({path:'test-results/migration-required.png',fullPage:true});
 await page.setViewportSize({width:390,height:844});expect(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth)).toBe(true);
 expect(errors).toEqual([]);
});
