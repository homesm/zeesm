import {expect,type Locator,type Page} from '@playwright/test';
import {spawn,type ChildProcess} from 'node:child_process';
import {mkdtemp,writeFile,rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {randomBytes} from 'node:crypto';
import {connect} from 'node:net';
import {stopChildren} from './processes';

// One gateway for one test: its own data directory, radios and API port, removed afterwards.
export type Gateway={url:string;token:string;dir:string;children:ChildProcess[];headers:Record<string,string>};
export const listening=(port:number)=>new Promise<boolean>(ok=>{const s=connect(port,'127.0.0.1',()=>{s.destroy();ok(true)});s.on('error',()=>ok(false))});
/** A radio emulator process; the second argument names its `127.0.0.1:<port>`. */
export async function radio(g:Gateway,binary:string,args:string[],first=false){
  const child=spawn('../target/debug/'+binary,args,{stdio:'inherit'});
  if(first)g.children.unshift(child);else g.children.push(child);
  await expect.poll(()=>listening(Number(args[1].split(':')[1]))).toBe(true);
  return child;
}
/** Starts the daemon with these extra configuration lines (`{dir}` names its directory), extra
 * `[backup]` settings and private files after its radios are listening. */
export async function gateway(port:number,extra:string[],radios:[string,string[]][],{files={},backup=[]}:{files?:Record<string,string>;backup?:string[]}={}):Promise<Gateway>{
  const dir=await mkdtemp(join(tmpdir(),'zeesm-ui-gateway-')),token=randomBytes(32).toString('hex');
  const g:Gateway={url:`http://127.0.0.1:${port}`,token,dir,children:[],headers:{Authorization:'Bearer '+token}};
  await writeFile(join(dir,'token'),token,{mode:0o600});
  for(const [name,text] of Object.entries(files))await writeFile(join(dir,name),text,{mode:0o600});
  await writeFile(join(dir,'config.toml'),['schema_version=1','data_dir='+JSON.stringify(join(dir,'data')),'[device_setup]','enabled=false','[backup]','automatic_refresh=false',...backup,'[api]','unix_socket=""',`listen="127.0.0.1:${port}"`,'token_file='+JSON.stringify(join(dir,'token')),'[ui]','enabled=true','assets_dir='+JSON.stringify(resolve('dist')),...extra].map(line=>line.replaceAll('{dir}',dir)).join('\n'));
  for(const [binary,args] of radios)await radio(g,binary,args);
  g.children.push(spawn('../target/debug/zeesm',['serve','--config',join(dir,'config.toml')],{stdio:'inherit'}));
  await expect.poll(async()=>{try{return(await fetch(g.url+'/api/v1/health',{headers:g.headers})).status}catch{return 0}},{timeout:30000}).toBe(200);
  return g;
}
/** Stops the daemon first, then its radios, and removes the data. */
export async function close(g:Gateway){await stopChildren(g.children);await rm(g.dir,{recursive:true,force:true})}
/** A removal is an operation: its card stays, marked as being removed, until the gateway reports
 * the outcome, which arrives within the operation's deadline (the UI sends 30 s) and the delivery
 * of the change. The outcome is read first; the card is then gone. */
export const OUTCOME=35000;
export async function removed(page:Page,card:Locator,notice:string){await expect(page.locator('.feedback')).toHaveText(notice,{timeout:OUTCOME});await expect(card).toHaveCount(0)}
/** Presses a card's "Verify ..." button and waits for the check's outcome. The card's buttons are
 * disabled from the moment the check is reported as running until it has ended, so a click made
 * in between can meet a button that has just been disabled, and is lost. */
export async function verified(page:Page,card:Locator,name:string){await card.getByRole('button',{name}).click();await expect(page.locator('.feedback')).toHaveText(/^Done\./,{timeout:OUTCOME});await expect(card).toHaveAttribute('aria-busy','false')}
/** Signs in with an API credential and waits until the signed-in page shows its menu. */
export async function signIn(page:Page,g:Gateway,token=g.token){
  await page.goto(g.url);await page.getByRole('button',{name:'Sign in with an API credential'}).click();await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
  await expect(page.getByRole('navigation',{name:'Main navigation'}).getByRole('button',{name:'Devices',exact:true})).toBeVisible();
}
/** Saves the credential's appearance on the gateway, as User settings does; it applies after sign-in. */
export async function saveAppearance(g:Gateway,mode:string,style:string){
  const headers={...g.headers,'Content-Type':'application/json'};
  const stored=await(await fetch(g.url+'/api/v1/ui/settings',{headers})).json();
  const response=await fetch(g.url+'/api/v1/ui/settings',{method:'PUT',headers,body:JSON.stringify({expected_revision:stored.revision,settings:{...stored.settings,appearance:{mode,style}}})});
  expect(response.status).toBe(200);
}
export const networkNamed=async(g:Gateway,name:string)=>(await(await fetch(g.url+'/api/v1/networks',{headers:g.headers})).json()).items.find((n:{name:string})=>n.name===name);
/** Sends an operation through the API and waits for its outcome within its deadline. */
export async function operation(g:Gateway,target:{kind:string;id:string},action:string,args:object,revision?:string){
  const headers={...g.headers,'Content-Type':'application/json'};
  const receipt=await(await fetch(g.url+'/api/v1/operations',{method:'POST',headers,body:JSON.stringify({request_id:crypto.randomUUID(),admit_before:new Date(Date.now()+30000).toISOString(),target,action,arguments:args,timeout_ms:30000,...(revision?{expected_revision:revision}:{})})})).json();
  let op:{status:string}={status:'queued'};
  await expect.poll(async()=>{op=await(await fetch(g.url+'/api/v1/operations/'+receipt.operation_id,{headers})).json();return op.status},{timeout:40000}).not.toMatch(/^(queued|running)$/);
  return op;
}
