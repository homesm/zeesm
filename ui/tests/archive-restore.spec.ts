import {test,expect} from '@playwright/test';
import {spawn,type ChildProcess} from 'node:child_process';
import {mkdtemp,writeFile,rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {randomBytes} from 'node:crypto';
import {stopChildren} from './processes';
const token=randomBytes(32).toString('hex'),url='http://127.0.0.1:18853';
const network='fdc49662-98a4-47ed-a3ed-8dbd045c3e2d';
const headers={Authorization:'Bearer '+token,'Content-Type':'application/json'};
async function api(path:string,init:RequestInit={}){const r=await fetch(url+'/api/v1/'+path,{...init,headers:{...headers,...(init.headers||{})}});if(!r.ok)throw Error(`${path}: ${r.status} ${await r.text()}`);return r.headers.get('content-type')?.includes('json')?r.json():r.arrayBuffer()}
async function operation(action:string,args:object){
  const n=await api('networks/'+network);
  const receipt=await api('operations',{method:'POST',body:JSON.stringify({request_id:crypto.randomUUID(),admit_before:new Date(Date.now()+30000).toISOString(),target:{kind:'network',id:network},action,arguments:args,expected_revision:n.revision,timeout_ms:30000})});
  for(;;){const op=await api('operations/'+receipt.operation_id);if(!['queued','running'].includes(op.status))return op;await new Promise(r=>setTimeout(r,200))}
}
async function daemon(config:string,children:ChildProcess[]){
  children.push(spawn('../target/debug/zeesm',['serve','--config',config],{stdio:'inherit'}));
  await expect.poll(async()=>{try{return (await fetch(url+'/api/v1/health',{headers})).status}catch{return 0}},{timeout:20000}).toBe(200);
}

test('an uploaded gateway archive is restored into an empty stopped network',async({page})=>{
  test.setTimeout(90000);
  const dir=await mkdtemp(join(tmpdir(),'zeesm-archive-restore-ui-')),children:ChildProcess[]=[],source:ChildProcess[]=[];
  try{
    await writeFile(join(dir,'token'),token,{mode:0o600});
    const keygen=spawn('../target/debug/zeesm',['backup','keygen','--output',join(dir,'identity')]);let recipient='';keygen.stdout.on('data',b=>recipient+=b);
    await new Promise<void>((ok,fail)=>keygen.on('exit',code=>code===0?ok():fail(Error('key generation failed'))));
    const base=(data:string,extra:string[])=>['schema_version=1','data_dir='+JSON.stringify(join(dir,data)),'[device_setup]','enabled=false','[backup]','automatic_refresh=false',...extra,'[api]','unix_socket=""','listen="127.0.0.1:18853"','token_file='+JSON.stringify(join(dir,'token')),'[ui]','enabled=true','assets_dir='+JSON.stringify(resolve('dist')),'[[networks]]','id="'+network+'"','name="Living room network"','backend="emulator"','transport="tcp:127.0.0.1:19153"','mode="attach"'].join('\n');
    children.push(spawn('../target/debug/zeesm-emulator',['--listen','127.0.0.1:19153','--network-id',network,'--devices','2'],{stdio:'inherit'}));
    // Source gateway: stop the network and export an encrypted archive.
    await writeFile(join(dir,'source.toml'),base('source',[]));
    await daemon(join(dir,'source.toml'),source);
    await expect.poll(async()=>(await api('networks/'+network)).state,{timeout:20000}).toBe('ready');
    expect((await operation('network.stop',{})).status).toBe('succeeded');
    const exported=await operation('network.backup.export',{recipients:[recipient.trim()]});
    expect(exported.status).toBe('succeeded');
    const archive=Buffer.from(await api('artifacts/'+exported.operation_id) as ArrayBuffer);
    await stopChildren(source);
    // A new gateway with the network configured, stopped and empty.
    await writeFile(join(dir,'target.toml'),base('target',['restore_identity_file='+JSON.stringify(join(dir,'identity'))]).replace('mode="attach"','mode="attach"\nautostart=false'));
    await daemon(join(dir,'target.toml'),children);
    const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));
    await page.setViewportSize({width:1280,height:1300});
    await page.goto(url);await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential').fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
    await page.getByRole('button',{name:'Networks',exact:true}).click();
    await page.getByRole('article',{name:'Living room network'}).getByRole('button',{name:'Backups',exact:true}).click();
    const section=page.getByRole('region',{name:'Restore gateway archive'});
    await expect(section).toBeVisible();
    await page.screenshot({path:'test-results/archive-restore-ready.png',fullPage:true});
    await section.getByLabel('Encrypted archive').setInputFiles({name:'gateway.zeesm-backup',mimeType:'application/octet-stream',buffer:archive});
    await section.getByRole('button',{name:'Restore archive',exact:true}).click();
    const question=page.getByRole('alertdialog',{name:'Restore the archive into Living room network?',exact:true});
    await expect(question).toContainText('Existing records are never overwritten');
    await page.screenshot({path:'test-results/archive-restore-review.png',fullPage:true});
    await question.getByRole('button',{name:'Restore archive',exact:true}).click();
    await expect(section.getByRole('article',{name:'Archive restore outcome'})).toContainText('Restored 2 devices.',{timeout:30000});
    await expect(section.getByRole('article',{name:'Archive restore outcome'})).toContainText('evidence only');
    await page.screenshot({path:'test-results/archive-restore-complete.png',fullPage:true});
    expect((await api('resources')).items.length).toBe(2);
    await page.setViewportSize({width:390,height:844});expect(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth)).toBe(true);
    await page.screenshot({path:'test-results/archive-restore-mobile.png',fullPage:true});
    expect(errors).toEqual([]);
  }finally{
    await stopChildren(source);await stopChildren(children);
    await rm(dir,{recursive:true,force:true});
  }
});
