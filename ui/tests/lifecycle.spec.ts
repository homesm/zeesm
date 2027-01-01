import {test,expect} from '@playwright/test';
import {spawn,ChildProcess} from 'node:child_process';
import {mkdtemp,writeFile,rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {randomBytes} from 'node:crypto';

for(const mode of ['normal','reject','drop','lost-admission'])test(`network leave review and ${mode} outcome`,async({page})=>{
  const dir=await mkdtemp(join(tmpdir(),'zeesm-leave-ui-')),children:ChildProcess[]=[];
  const token=randomBytes(32).toString('hex'),url='http://127.0.0.1:18794';
  try{
    await writeFile(join(dir,'token'),token,{mode:0o600});
    await writeFile(join(dir,'config.toml'),`schema_version=1\ndata_dir=${JSON.stringify(join(dir,'data'))}\n[api]\nunix_socket=""\nlisten="127.0.0.1:18794"\ntoken_file=${JSON.stringify(join(dir,'token'))}\n[ui]\nenabled=true\nassets_dir=${JSON.stringify(resolve('dist'))}\n[[networks]]\nid="fdc49662-98a4-47ed-a3ed-8dbd045c3e2d"\nname="Lifecycle fixture"\nbackend="emulator"\ntransport="tcp:127.0.0.1:19094"\nmode="attach"\n`);
    children.push(spawn('../target/debug/zeesm-emulator',['--listen','127.0.0.1:19094','--leave-response',mode==='lost-admission'?'normal':mode],{stdio:'inherit'}));
    children.push(spawn('../target/debug/zeesm',['serve','--config',join(dir,'config.toml')],{stdio:'inherit'}));
    for(let i=0;i<100;i++){try{const r=await fetch(`${url}/api/v1/resources`,{headers:{Authorization:`Bearer ${token}`}});if((await r.json()).items?.length===2)break}catch{}await new Promise(r=>setTimeout(r,100))}
    const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));
    await page.goto(url);await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential').fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
    // Leave and forget are in the device page's Maintenance view.
    await page.getByRole('button',{name:'Emulated switch',exact:true}).click();await page.getByRole('group',{name:'Views of Emulated switch'}).getByRole('button',{name:'Maintenance',exact:true}).click();const lifecycle=page.getByRole('region',{name:'Device lifecycle'});
    // The leave is asked in the standard dialog; nothing is sent until it is confirmed.
    await lifecycle.getByRole('button',{name:'Ask the device to leave',exact:true}).click();
    const question=page.getByRole('alertdialog',{name:'Ask Emulated switch to leave the Zigbee network?',exact:true});
    await expect(question).toContainText('Ask this device to leave the Zigbee network.');
    const before=await (await page.request.get(`${url}/api/v1/operations`,{headers:{Authorization:`Bearer ${token}`}})).json();expect(before.items).toHaveLength(0);
    if(mode==='lost-admission')await page.route('**/api/v1/operations',async route=>{if(route.request().method()==='POST'){await route.fetch();await route.abort();await page.unroute('**/api/v1/operations')}else await route.continue()});
    await question.getByRole('button',{name:'Ask the device to leave',exact:true}).click();
    // A lost receipt: asking again sends the same request, which the gateway runs once.
    if(mode==='lost-admission'){await expect(lifecycle.getByRole('alert')).toBeVisible();await lifecycle.getByRole('button',{name:'Ask the device to leave',exact:true}).click();await question.getByRole('button',{name:'Ask the device to leave',exact:true}).click()}
    if(['normal','lost-admission'].includes(mode))await expect(lifecycle.getByRole('status')).toHaveText('Leave request acknowledged. Local device record retained. Departure remains unverified.');
    else await expect(lifecycle.getByRole('alert')).toContainText(mode==='reject'?'failed:':'unknown:');
    const operations=await (await page.request.get(`${url}/api/v1/operations`,{headers:{Authorization:`Bearer ${token}`}})).json();
    expect(operations.items).toHaveLength(1);expect(operations.items[0]).not.toHaveProperty('confirmation');
    await page.getByRole('button',{name:'← All devices',exact:true}).click();
    // An acknowledged leave lists the retained device among those that left the network.
    if(['normal','lost-admission'].includes(mode))await page.getByRole('group',{name:'Views in Devices'}).getByRole('button',{name:/^Left the network/}).click();
    await expect(page.getByRole('button',{name:'Emulated switch',exact:true})).toBeVisible();
    expect(errors).toEqual([]);
  }finally{for(const child of children.reverse())await new Promise<void>(done=>{if(child.exitCode!==null){done();return}child.once('exit',()=>done());child.kill('SIGTERM')});await rm(dir,{recursive:true,force:true})}
});
