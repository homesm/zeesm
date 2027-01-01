import {test,expect} from '@playwright/test';
import {spawn,type ChildProcess} from 'node:child_process';
import {mkdtemp,writeFile,rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {randomBytes} from 'node:crypto';
import {stopChildren} from './processes';

// Independently built Zigbee OTA file: 56-byte header plus one upgrade-image element.
function image(manufacturer:number,version:number,size:number):Buffer{
  const payload=Buffer.alloc(size,7),header=Buffer.alloc(62);
  header.writeUInt32LE(0x0BEEF11E,0);header.writeUInt16LE(0x0100,4);header.writeUInt16LE(56,6);header.writeUInt16LE(0,8);
  header.writeUInt16LE(manufacturer,10);header.writeUInt16LE(0x5678,12);header.writeUInt32LE(version,14);header.writeUInt16LE(2,18);
  header.write('Emulated switch 1.5',20,'ascii');header.writeUInt32LE(62+size,52);header.writeUInt16LE(0,56);header.writeUInt32LE(size,58);
  return Buffer.concat([header,payload]);
}

test('device firmware update shows validation, transfer progress, confirmation and failure',async({page})=>{
  const dir=await mkdtemp(join(tmpdir(),'zeesm-ota-ui-')),children:ChildProcess[]=[];
  const token=randomBytes(32).toString('hex'),url='http://127.0.0.1:18851';
  try{
    await writeFile(join(dir,'token'),token,{mode:0o600});
    await writeFile(join(dir,'config.toml'),`schema_version=1\ndata_dir=${JSON.stringify(join(dir,'data'))}\n[api]\nunix_socket=""\nlisten="127.0.0.1:18851"\ntoken_file=${JSON.stringify(join(dir,'token'))}\n[ui]\nenabled=true\nassets_dir=${JSON.stringify(resolve('dist'))}\n[[networks]]\nid="fdc49662-98a4-47ed-a3ed-8dbd045c3e2d"\nname="OTA fixture"\nbackend="emulator"\ntransport="tcp:127.0.0.1:19151"\nmode="attach"\n`);
    children.push(spawn('../target/debug/zeesm-emulator',['--listen','127.0.0.1:19151'],{stdio:'inherit'}));
    children.push(spawn('../target/debug/zeesm',['serve','--config',join(dir,'config.toml')],{stdio:'inherit'}));
    await expect.poll(async()=>{try{return(await(await fetch(`${url}/api/v1/resources`,{headers:{Authorization:`Bearer ${token}`}})).json()).items?.length}catch{return 0}}).toBe(2);
    const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));
    await page.setViewportSize({width:1280,height:1400});
    await page.goto(url);await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential').fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
    // Firmware updates are in the device page's Maintenance view.
    await page.getByRole('button',{name:'Emulated switch',exact:true}).click();await page.getByRole('group',{name:'Views of Emulated switch'}).getByRole('button',{name:'Maintenance',exact:true}).click();
    const update=page.getByRole('region',{name:'Firmware update'});
    // Installing a chosen file is the advanced alternative to checking the update source.
    await expect(update.getByRole('button',{name:'Check for updates'})).toBeEnabled();
    await update.getByText('Install from a file (advanced)').click();
    await expect(update.getByRole('button',{name:'Update firmware'})).toBeDisabled();
    await page.screenshot({path:'test-results/ota-ready.png',fullPage:true});
    await update.getByLabel('OTA image file').setInputFiles({name:'switch-1.5.ota',mimeType:'application/octet-stream',buffer:image(0x1234,0x01000005,2400)});
    await update.getByRole('button',{name:'Update firmware'}).click();
    const status=update.getByRole('article',{name:'Firmware update operation'}).getByRole('status');
    await expect(status).toContainText('Sending the image',{timeout:20000});
    await expect(update.getByRole('progressbar',{name:'Firmware update progress'})).toBeVisible();
    await expect(update.getByText('0x01000005',{exact:true})).toBeVisible();
    await page.screenshot({path:'test-results/ota-progress.png',fullPage:true});
    await expect(status).toHaveText('Firmware updated',{timeout:60000});
    await expect(update.getByText('Device now reports version 0x01000005 (was 0x01000000). The device details are being refreshed.')).toBeVisible();
    await page.screenshot({path:'test-results/ota-complete.png',fullPage:true});
    // An image for another manufacturer is refused without transfer.
    await update.getByLabel('OTA image file').setInputFiles({name:'other.ota',mimeType:'application/octet-stream',buffer:image(0x4321,0x01000009,200)});
    await update.getByRole('button',{name:'Update firmware'}).click();
    await expect(update.getByRole('alert')).toContainText("manufacturer, image type or hardware version does not match",{timeout:20000});
    await expect(status).toHaveText('Firmware not updated');
    await page.setViewportSize({width:390,height:844});expect(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth)).toBe(true);
    await page.screenshot({path:'test-results/ota-failure-mobile.png',fullPage:true});
    expect(errors).toEqual([]);
  }finally{
    await stopChildren(children);
    await rm(dir,{recursive:true,force:true});
  }
});

test('a running firmware transfer can be cancelled before the device applies it',async({page})=>{
  const dir=await mkdtemp(join(tmpdir(),'zeesm-ota-cancel-ui-')),children:ChildProcess[]=[];
  const token=randomBytes(32).toString('hex'),url='http://127.0.0.1:18852';
  try{
    await writeFile(join(dir,'token'),token,{mode:0o600});
    await writeFile(join(dir,'config.toml'),`schema_version=1\ndata_dir=${JSON.stringify(join(dir,'data'))}\n[device_setup]\nenabled=false\n[api]\nunix_socket=""\nlisten="127.0.0.1:18852"\ntoken_file=${JSON.stringify(join(dir,'token'))}\n[ui]\nenabled=true\nassets_dir=${JSON.stringify(resolve('dist'))}\n[[networks]]\nid="fdc49662-98a4-47ed-a3ed-8dbd045c3e2d"\nname="OTA fixture"\nbackend="emulator"\ntransport="tcp:127.0.0.1:19152"\nmode="attach"\n`);
    children.push(spawn('../target/debug/zeesm-emulator',['--listen','127.0.0.1:19152'],{stdio:'inherit'}));
    children.push(spawn('../target/debug/zeesm',['serve','--config',join(dir,'config.toml')],{stdio:'inherit'}));
    await expect.poll(async()=>{try{return(await(await fetch(`${url}/api/v1/resources`,{headers:{Authorization:`Bearer ${token}`}})).json()).items?.length}catch{return 0}}).toBe(2);
    const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));
    await page.setViewportSize({width:1280,height:1400});
    await page.goto(url);await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential').fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
    // Firmware updates are in the device page's Maintenance view.
    await page.getByRole('button',{name:'Emulated switch',exact:true}).click();await page.getByRole('group',{name:'Views of Emulated switch'}).getByRole('button',{name:'Maintenance',exact:true}).click();
    const update=page.getByRole('region',{name:'Firmware update'});
    await update.getByText('Install from a file (advanced)').click();
    await update.getByLabel('OTA image file').setInputFiles({name:'switch-1.5.ota',mimeType:'application/octet-stream',buffer:image(0x1234,0x01000005,4800)});
    await update.getByRole('button',{name:'Update firmware'}).click();
    const status=update.getByRole('article',{name:'Firmware update operation'}).getByRole('status');
    await expect(status).toContainText('Sending the image',{timeout:20000});
    await page.screenshot({path:'test-results/ota-cancel-running.png',fullPage:true});
    await update.getByRole('button',{name:'Cancel update'}).click();
    await expect(status).toHaveText('Firmware not updated',{timeout:20000});
    await expect(update.getByText('Update cancelled. The device keeps its current firmware.')).toBeVisible();
    await expect(update.getByRole('button',{name:'Cancel update'})).toHaveCount(0);
    await page.screenshot({path:'test-results/ota-cancelled.png',fullPage:true});
    expect(errors).toEqual([]);
  }finally{
    await stopChildren(children);
    await rm(dir,{recursive:true,force:true});
  }
});

test('an update waiting for a sleeping device says when it was last heard and the update last offered',async({page})=>{
  const dir=await mkdtemp(join(tmpdir(),'zeesm-ota-sleepy-ui-')),children:ChildProcess[]=[];
  const token=randomBytes(32).toString('hex'),url='http://127.0.0.1:18858',headers={Authorization:`Bearer ${token}`};
  try{
    await writeFile(join(dir,'token'),token,{mode:0o600});
    await writeFile(join(dir,'config.toml'),`schema_version=1\ndata_dir=${JSON.stringify(join(dir,'data'))}\n[device_setup]\nenabled=false\n[api]\nunix_socket=""\nlisten="127.0.0.1:18858"\ntoken_file=${JSON.stringify(join(dir,'token'))}\n[ui]\nenabled=true\nassets_dir=${JSON.stringify(resolve('dist'))}\n[[networks]]\nid="fdc49662-98a4-47ed-a3ed-8dbd045c3e2d"\nname="OTA fixture"\nbackend="emulator"\ntransport="tcp:127.0.0.1:19158"\nmode="attach"\n`);
    // The device never asks for the image, as a sleeping one that missed the offer.
    children.push(spawn('../target/debug/zeesm-emulator',['--listen','127.0.0.1:19158','--ota-mode','none'],{stdio:'inherit'}));
    children.push(spawn('../target/debug/zeesm',['serve','--config',join(dir,'config.toml')],{stdio:'inherit'}));
    await expect.poll(async()=>{try{return(await(await fetch(`${url}/api/v1/resources`,{headers})).json()).items?.length}catch{return 0}}).toBe(2);
    const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));
    await page.setViewportSize({width:1280,height:1400});
    await page.goto(url);await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential').fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
    await page.getByRole('button',{name:'Emulated switch',exact:true}).click();await page.getByRole('group',{name:'Views of Emulated switch'}).getByRole('button',{name:'Maintenance',exact:true}).click();
    const update=page.getByRole('region',{name:'Firmware update'});
    await update.getByText('Install from a file (advanced)').click();
    await update.getByLabel('OTA image file').setInputFiles({name:'switch-1.5.ota',mimeType:'application/octet-stream',buffer:image(0x1234,0x01000005,600)});
    await update.getByRole('button',{name:'Update firmware'}).click();
    const operation=update.getByRole('article',{name:'Firmware update operation'});
    await expect(operation.getByRole('status')).toContainText('Waiting for the device to request the image',{timeout:20000});
    await expect(operation.getByText('Battery devices sleep most of the time. The update is offered again right after each message the device sends, so it starts when the device next wakes up.')).toBeVisible();
    // Offered once, not heard since: nothing from the device yet.
    const contact=operation.getByLabel('Device contact');
    await expect(contact).toContainText('Not heard from the device since the update started.');
    await expect(contact).toContainText('Update last offered:',{timeout:10000});
    await page.screenshot({path:'test-results/ota-sleepy-waiting.png',fullPage:true});
    // The device sends something (its switch reports the state it was set to): it is heard.
    const resources=(await(await fetch(`${url}/api/v1/resources`,{headers})).json()).items;
    const component=resources.find((r:any)=>r.name==='Emulated switch').components[0].id;
    const accepted=await fetch(`${url}/api/v1/operations`,{method:'POST',headers:{...headers,'content-type':'application/json'},body:JSON.stringify({request_id:crypto.randomUUID(),admit_before:new Date(Date.now()+30000).toISOString(),target:{kind:'component',id:component},action:'switch.set',arguments:{on:true},timeout_ms:5000})});
    expect(accepted.status).toBe(202);
    await expect(contact).toContainText('Last heard from the device:',{timeout:10000});
    await expect(contact).not.toContainText('Not heard from the device');
    await expect(operation.getByText('At its check-in the device was asked to stay awake for the update.')).toHaveCount(0);
    // The frame was followed by Image Notify: the first offer and this one were transmitted.
    const id=(await(await fetch(`${url}/api/v1/operations`,{headers})).json()).items.find((o:any)=>o.action==='device.ota.update').operation_id;
    await expect.poll(async()=>(await(await fetch(`${url}/api/v1/operations/${id}`,{headers})).json()).result?.device_contact?.notifies_sent,{timeout:10000}).toBe(2);
    await page.setViewportSize({width:390,height:844});expect(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth)).toBe(true);
    await page.screenshot({path:'test-results/ota-sleepy-heard-mobile.png',fullPage:true});
    await update.getByRole('button',{name:'Cancel update'}).click();
    await expect(operation.getByRole('status')).toHaveText('Firmware not updated',{timeout:20000});
    await expect(contact).toHaveCount(0);
    expect(errors).toEqual([]);
  }finally{
    await stopChildren(children);
    await rm(dir,{recursive:true,force:true});
  }
});
