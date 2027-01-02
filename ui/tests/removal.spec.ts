import {test,expect} from '@playwright/test';
import {spawn,ChildProcess} from 'node:child_process';
import {mkdtemp,writeFile,rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {randomBytes} from 'node:crypto';

test('review local deletion, restart, restore identity and re-interview before control',async({page})=>{
  const dir=await mkdtemp(join(tmpdir(),'zeesm-remove-ui-')),children:ChildProcess[]=[];
  const token=randomBytes(32).toString('hex'),url='http://127.0.0.1:18795';
  const stop=async(child:ChildProcess)=>new Promise<void>(done=>{if(child.exitCode!==null){done();return}child.once('exit',()=>done());child.kill('SIGTERM')});
  const start=()=>spawn('../target/debug/zeesm',['serve','--config',join(dir,'config.toml')],{stdio:'inherit'});
  const ready=async(count:number)=>{for(let i=0;i<100;i++){try{const r=await fetch(`${url}/api/v1/resources`,{headers:{Authorization:`Bearer ${token}`}});if((await r.json()).items?.length===count)return}catch{}await new Promise(r=>setTimeout(r,100))}throw Error('daemon did not become ready')};
  const login=async()=>{await page.goto(url);const signIn=page.getByRole('button',{name:'Sign in with an API credential'});await page.getByRole('heading',{name:'Devices',exact:true}).or(signIn).first().waitFor();if(await signIn.isVisible()){await signIn.click();await page.getByLabel('API credential').fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click()}};
  try{
    await writeFile(join(dir,'token'),token,{mode:0o600});
    await writeFile(join(dir,'config.toml'),`schema_version=1\ndata_dir=${JSON.stringify(join(dir,'data'))}\n[api]\nunix_socket=""\nlisten="127.0.0.1:18795"\ntoken_file=${JSON.stringify(join(dir,'token'))}\n[ui]\nenabled=true\nassets_dir=${JSON.stringify(resolve('dist'))}\n[[networks]]\nid="fdc49662-98a4-47ed-a3ed-8dbd045c3e2d"\nname="Recovery fixture"\nbackend="emulator"\ntransport="tcp:127.0.0.1:19095"\nmode="attach"\n`);
    children.push(spawn('../target/debug/zeesm-emulator',['--listen','127.0.0.1:19095'],{stdio:'inherit'}));children.push(start());await ready(2);
    const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));await login();
    // Deleting the local record is in the device page's Maintenance view.
    await page.getByRole('button',{name:'Emulated switch',exact:true}).click();await page.getByRole('group',{name:'Views of Emulated switch'}).getByRole('button',{name:'Maintenance',exact:true}).click();
    const before=await (await page.request.get(`${url}/api/v1/resources`,{headers:{Authorization:`Bearer ${token}`}})).json();const device=before.items.find((r:any)=>r.name==='Emulated switch');
    const lifecycle=page.getByRole('region',{name:'Device lifecycle'});await lifecycle.getByRole('button',{name:'Delete local record',exact:true}).click();
    await page.getByRole('alertdialog',{name:'Delete the local record of Emulated switch?',exact:true}).getByRole('button',{name:'Delete local record',exact:true}).click();
    await expect(page.getByRole('button',{name:'← All devices',exact:true})).not.toBeVisible();await ready(1);
    await expect(page.getByRole('button',{name:'Emulated switch',exact:true})).not.toBeVisible();
    await stop(children.pop()!);children.push(start());await ready(1);await login();
    await page.getByRole('button',{name:'Removed devices',exact:true}).click();const removed=page.getByRole('region',{name:'Removed devices'});
    await expect(removed.getByText('0x00124b0000000001',{exact:true})).toBeVisible();
    // The removed record in the list and compact views, then back to the cards.
    const layout=removed.getByRole('group',{name:'Layout',exact:true});
    await layout.getByRole('button',{name:'List',exact:true}).click();const listed=removed.getByRole('listitem',{name:'Emulated switch',exact:true});
    await expect(listed.getByText('0x00124b0000000001',{exact:true})).toBeVisible();await expect(listed.getByRole('button',{name:'Restore Emulated switch',exact:true})).toBeVisible();await expect(removed.getByRole('article')).toHaveCount(0);
    await layout.getByRole('button',{name:'Compact',exact:true}).click();await expect(removed.locator('.removed-grid.compact').getByRole('article',{name:'Emulated switch',exact:true}).getByText('0x00124b0000000001',{exact:true})).toBeVisible();
    await layout.getByRole('button',{name:'Default',exact:true}).click();await expect(removed.locator('.removed-grid')).toHaveCount(0);
    await removed.getByRole('button',{name:'Restore Emulated switch',exact:true}).click();
    await expect(page.getByText('Record restored. Re-interview this device before control.')).toBeVisible();
    // The restored device opens in Maintenance, where its re-interview is.
    await expect(page).toHaveURL(new RegExp(`#/devices/${device.id}/maintenance$`));
    const resource=await (await page.request.get(`${url}/api/v1/resources/${device.id}`,{headers:{Authorization:`Bearer ${token}`}})).json();expect(resource.components).toEqual(device.components);expect(resource.availability).toBe('unavailable');
    await page.getByRole('region',{name:'Device interview'}).getByRole('button',{name:'Re-interview',exact:true}).click();await page.getByRole('region',{name:'Device interview'}).getByRole('button',{name:'Keep name, groups and settings',exact:true}).click();
    await expect(page.getByText(/^Interview finished/)).toBeVisible();
    await page.getByRole('button',{name:'← All devices',exact:true}).click();await expect(page.getByRole('button',{name:'Emulated switch',exact:true})).toBeVisible();
    await page.getByRole('button',{name:'Removed devices',exact:true}).click();await expect(page.getByText('No removed devices.')).toBeVisible();
    await page.setViewportSize({width:390,height:844});expect(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth)).toBe(true);expect(errors).toEqual([]);
  }finally{for(const child of children.reverse())await stop(child);await rm(dir,{recursive:true,force:true})}
});
