import {test,expect} from '@playwright/test';
import {spawn,type ChildProcess} from 'node:child_process';
import {mkdir,mkdtemp,writeFile,rm} from 'node:fs/promises';
import {createServer,type Server} from 'node:http';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {createHash,randomBytes} from 'node:crypto';
import {stopChildren} from './processes';

// Independently built Zigbee OTA file: 56-byte header plus one upgrade-image element.
function image(version:number,size:number):Buffer{
  const payload=Buffer.alloc(size,7),header=Buffer.alloc(62);
  header.writeUInt32LE(0x0BEEF11E,0);header.writeUInt16LE(0x0100,4);header.writeUInt16LE(56,6);header.writeUInt16LE(0,8);
  header.writeUInt16LE(0x1234,10);header.writeUInt16LE(0x5678,12);header.writeUInt32LE(version,14);header.writeUInt16LE(2,18);
  header.write('Emulated switch 1.5',20,'ascii');header.writeUInt32LE(62+size,52);header.writeUInt16LE(0,56);header.writeUInt32LE(size,58);
  return Buffer.concat([header,payload]);
}

test('firmware checks show up to date, an available update, its install and a network-wide summary',async({page})=>{
  test.setTimeout(150000);
  const dir=await mkdtemp(join(tmpdir(),'zeesm-ota-index-ui-')),children:ChildProcess[]=[];
  const token=randomBytes(32).toString('hex'),url='http://127.0.0.1:18861';
  // A local update source in the index format Zigbee2MQTT uses, served over loopback HTTP.
  const files=new Map<string,Buffer>();
  const source:Server=createServer((request,response)=>{const body=files.get((request.url||'').slice(1));if(!body){response.writeHead(404).end();return;}response.writeHead(200,{'content-type':'application/octet-stream','content-length':body.length}).end(body);});
  await new Promise<void>(done=>source.listen(18862,'127.0.0.1',done));
  const firmware=image(0x01000005,2400),imageUrl='http://127.0.0.1:18862/switch-5.ota';
  const listed=(version:number)=>Buffer.from(JSON.stringify([{fileName:'switch-5.ota',fileVersion:version,fileSize:firmware.length,url:imageUrl,
    sha512:createHash('sha512').update(firmware).digest('hex'),imageType:0x5678,manufacturerCode:0x1234,releaseNotes:'https://example.org/switch/notes'}]));
  files.set('switch-5.ota',firmware);files.set('index.json',listed(0x01000000));
  try{
    await writeFile(join(dir,'token'),token,{mode:0o600});
    await writeFile(join(dir,'config.toml'),`schema_version=1\ndata_dir=${JSON.stringify(join(dir,'data'))}\n[device_setup]\nenabled=false\n[ota]\nindex_sources=["http://127.0.0.1:18862/index.json"]\n[api]\nunix_socket=""\nlisten="127.0.0.1:18861"\ntoken_file=${JSON.stringify(join(dir,'token'))}\n[ui]\nenabled=true\nassets_dir=${JSON.stringify(resolve('dist'))}\n[[networks]]\nid="fdc49662-98a4-47ed-a3ed-8dbd045c3e2d"\nname="OTA fixture"\nbackend="emulator"\ntransport="tcp:127.0.0.1:19161"\nmode="attach"\n`);
    children.push(spawn('../target/debug/zeesm-emulator',['--listen','127.0.0.1:19161'],{stdio:'inherit'}));
    children.push(spawn('../target/debug/zeesm',['serve','--config',join(dir,'config.toml')],{stdio:'inherit'}));
    await expect.poll(async()=>{try{return(await(await fetch(`${url}/api/v1/resources`,{headers:{Authorization:`Bearer ${token}`}})).json()).items?.length}catch{return 0}}).toBe(2);
    const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));
    await page.setViewportSize({width:1280,height:1400});
    await page.goto(url);await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential').fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
    // Firmware updates are in the device page's Maintenance view.
    await page.getByRole('button',{name:'Emulated switch',exact:true}).click();await page.getByRole('group',{name:'Views of Emulated switch'}).getByRole('button',{name:'Maintenance',exact:true}).click();
    const update=page.getByRole('region',{name:'Firmware update'});
    const result=update.getByRole('article',{name:'Firmware check result'});
    // Nothing is fetched until the button is pressed.
    await expect(result).toHaveCount(0);
    await page.screenshot({path:'test-results/ota-check-ready.png',fullPage:true});

    // The source lists the running version.
    await update.getByRole('button',{name:'Check for updates'}).click();
    // The version the device reports by name comes first; the OTA file version is the detail.
    await expect(result).toContainText('Up to date (version 1.2.3)',{timeout:30000});
    await expect(result).toContainText('File version 0x01000000');
    await page.screenshot({path:'test-results/ota-check-up-to-date.png',fullPage:true});

    // A newer version: size, release notes and Install, still nothing installed.
    files.set('index.json',listed(0x01000005));
    await update.getByRole('button',{name:'Check for updates'}).click();
    await expect(result).toContainText('Update available (2 KB). Installed version: 1.2.3.',{timeout:30000});
    await expect(result).toContainText('File version 0x01000000 → 0x01000005');
    await expect(result.getByRole('link',{name:'Release notes'})).toHaveAttribute('href','https://example.org/switch/notes');
    await expect(update.getByRole('article',{name:'Firmware update operation'})).toHaveCount(0);
    await page.screenshot({path:'test-results/ota-check-update-available.png',fullPage:true});

    // Install downloads and verifies the listed image, then the ordinary transfer runs.
    await result.getByRole('button',{name:'Install update'}).click();
    const status=update.getByRole('article',{name:'Firmware update operation'}).getByRole('status');
    await expect(status).toContainText(/Downloading the update|Checking the image file|Waiting for the device to request the image|Sending the image/,{timeout:20000});
    await page.screenshot({path:'test-results/ota-install-started.png',fullPage:true});
    await expect(status).toHaveText('Firmware updated',{timeout:60000});
    await expect(update.getByText('Device now reports version 0x01000005 (was 0x01000000). The device details are being refreshed.')).toBeVisible();
    await page.screenshot({path:'test-results/ota-install-complete.png',fullPage:true});

    // An unreachable list is a plain reason, not a guess.
    files.delete('index.json');
    await update.getByRole('button',{name:'Check for updates'}).click();
    await expect(result).toContainText('Couldn’t check: The update source could not be reached.',{timeout:30000});
    await page.screenshot({path:'test-results/ota-check-failed.png',fullPage:true});
    await page.setViewportSize({width:390,height:844});expect(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth)).toBe(true);
    await page.screenshot({path:'test-results/ota-check-failed-mobile.png',fullPage:true});

    // One network-wide check lists the devices with updates and why others could not be checked.
    files.set('index.json',listed(0x01000009));
    await page.setViewportSize({width:1280,height:1400});
    await page.getByRole('button',{name:'Networks',exact:true}).click();
    const card=page.getByRole('article',{name:'OTA fixture'});
    await card.getByRole('button',{name:'Check all devices for updates'}).click();
    const summary=card.getByRole('article',{name:'Firmware check results'});
    await expect(summary).toContainText('1 device has an update available.',{timeout:60000});
    // After the update the device reports its new software build.
    await expect(summary).toContainText('Emulated switch: update available (2 KB), installed version 1.0.5');
    await expect(summary).toContainText('File version 0x01000005 → 0x01000009');
    await expect(summary).toContainText('1 device couldn’t be checked: The device did not answer. Battery devices may be asleep: wake the device and check again.');
    await page.screenshot({path:'test-results/ota-network-check.png',fullPage:true});
    await page.setViewportSize({width:390,height:844});expect(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth)).toBe(true);
    await page.screenshot({path:'test-results/ota-network-check-mobile.png',fullPage:true});
    expect(errors).toEqual([]);
  }finally{
    await stopChildren(children);
    source.close();
    await rm(dir,{recursive:true,force:true});
  }
});

// A datetime-local value in the browser's own time zone.
const local=(date:Date)=>{const pad=(n:number)=>String(n).padStart(2,'0');return `${date.getFullYear()}-${pad(date.getMonth()+1)}-${pad(date.getDate())}T${pad(date.getHours())}:${pad(date.getMinutes())}`};

test('a checked update is scheduled for a window, listed on its network, removed, and runs when its window opens',async({page})=>{
  test.setTimeout(150000);
  const dir=await mkdtemp(join(tmpdir(),'zeesm-ota-schedule-ui-')),children:ChildProcess[]=[];
  const token=randomBytes(32).toString('hex'),url='http://127.0.0.1:18867';
  const files=new Map<string,Buffer>();
  const source:Server=createServer((request,response)=>{const body=files.get((request.url||'').slice(1));if(!body){response.writeHead(404).end();return;}response.writeHead(200,{'content-type':'application/octet-stream','content-length':body.length}).end(body);});
  await new Promise<void>(done=>source.listen(18868,'127.0.0.1',done));
  const firmware=image(0x01000005,1200),imageUrl='http://127.0.0.1:18868/switch-5.ota';
  files.set('switch-5.ota',firmware);
  files.set('index.json',Buffer.from(JSON.stringify([{fileName:'switch-5.ota',fileVersion:0x01000005,fileSize:firmware.length,url:imageUrl,
    sha512:createHash('sha512').update(firmware).digest('hex'),imageType:0x5678,manufacturerCode:0x1234}])));
  try{
    await writeFile(join(dir,'token'),token,{mode:0o600});
    await writeFile(join(dir,'config.toml'),`schema_version=1\ndata_dir=${JSON.stringify(join(dir,'data'))}\n[device_setup]\nenabled=false\n[ota]\nindex_sources=["http://127.0.0.1:18868/index.json"]\n[api]\nunix_socket=""\nlisten="127.0.0.1:18867"\ntoken_file=${JSON.stringify(join(dir,'token'))}\n[ui]\nenabled=true\nassets_dir=${JSON.stringify(resolve('dist'))}\n[[networks]]\nid="fdc49662-98a4-47ed-a3ed-8dbd045c3e2d"\nname="OTA fixture"\nbackend="emulator"\ntransport="tcp:127.0.0.1:19167"\nmode="attach"\n`);
    children.push(spawn('../target/debug/zeesm-emulator',['--listen','127.0.0.1:19167'],{stdio:'inherit'}));
    children.push(spawn('../target/debug/zeesm',['serve','--config',join(dir,'config.toml')],{stdio:'inherit'}));
    await expect.poll(async()=>{try{return(await(await fetch(`${url}/api/v1/resources`,{headers:{Authorization:`Bearer ${token}`}})).json()).items?.length}catch{return 0}}).toBe(2);
    const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));
    await page.setViewportSize({width:1280,height:1400});
    await page.goto(url);await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential').fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
    const openDevice=async()=>{await page.getByRole('button',{name:'Devices',exact:true}).click();await page.getByRole('button',{name:'Emulated switch',exact:true}).click();await page.getByRole('group',{name:'Views of Emulated switch'}).getByRole('button',{name:'Maintenance',exact:true}).click()};
    await openDevice();
    const update=page.getByRole('region',{name:'Firmware update'});
    await update.getByRole('button',{name:'Check for updates'}).click();
    const result=update.getByRole('article',{name:'Firmware check result'});
    await expect(result).toContainText('Update available',{timeout:30000});

    // Schedule tomorrow night: the form suggests a night window; nothing runs before it.
    await result.getByRole('button',{name:'Schedule update'}).click();
    const form=update.getByRole('form',{name:'Schedule the update'});
    await expect(form.getByLabel('From')).toHaveValue(/T02:00$/);
    await expect(form.getByLabel('Until')).toHaveValue(/T05:00$/);
    const tomorrow=new Date(Date.now()+24*3600*1000);tomorrow.setHours(3,0,0,0);
    const close=new Date(tomorrow.getTime()+2*3600*1000);
    await form.getByLabel('From').fill(local(tomorrow));await form.getByLabel('Until').fill(local(close));
    await page.screenshot({path:'test-results/ota-schedule-form.png',fullPage:true});
    await form.getByRole('button',{name:'Save schedule'}).click();
    const scheduled=update.getByRole('article',{name:'Scheduled update'});
    await expect(scheduled).toContainText('Update scheduled from',{timeout:20000});
    await expect(scheduled).toContainText('File version 0x01000000 → 0x01000005');
    await expect(form).toHaveCount(0);
    await page.screenshot({path:'test-results/ota-scheduled.png',fullPage:true});
    // The window is kept by the gateway, in UTC, two hours long.
    const listed=await(await fetch(`${url}/api/v1/ota-schedules`,{headers:{Authorization:`Bearer ${token}`}})).json();
    expect(listed.items.length).toBe(1);
    expect(new Date(listed.items[0].start).getTime()).toBe(tomorrow.getTime());
    expect(new Date(listed.items[0].end).getTime()).toBe(close.getTime());

    // The network's update panel lists the device's schedule.
    await page.getByRole('button',{name:'Networks',exact:true}).click();
    const card=page.getByRole('article',{name:'OTA fixture'});
    await card.getByRole('button',{name:'Check all devices for updates'}).click();
    const plans=card.getByRole('article',{name:'Scheduled updates'});
    await expect(plans).toContainText('1 device has a scheduled update.',{timeout:30000});
    await expect(plans).toContainText('Emulated switch: from');
    await page.setViewportSize({width:390,height:844});expect(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth)).toBe(true);
    await page.screenshot({path:'test-results/ota-network-schedules-mobile.png',fullPage:true});
    await page.setViewportSize({width:1280,height:1400});

    // Removing the schedule leaves the update available; scheduling an open window runs it now.
    await openDevice();
    await expect(scheduled).toBeVisible();
    await scheduled.getByRole('button',{name:'Remove schedule'}).click();
    await expect(scheduled).toHaveCount(0,{timeout:20000});
    await update.getByRole('button',{name:'Check for updates'}).click();
    await expect(result).toContainText('Update available',{timeout:30000});
    await result.getByRole('button',{name:'Schedule update'}).click();
    const now=new Date();
    await form.getByLabel('From').fill(local(now));await form.getByLabel('Until').fill(local(new Date(now.getTime()+30*60*1000)));
    await form.getByRole('button',{name:'Save schedule'}).click();
    const status=update.getByRole('article',{name:'Firmware update operation'}).getByRole('status');
    await expect(status).toHaveText('Firmware updated',{timeout:60000});
    await expect(update.getByText('Device now reports version 0x01000005 (was 0x01000000). The device details are being refreshed.')).toBeVisible();
    await expect(scheduled).toHaveCount(0);
    await page.screenshot({path:'test-results/ota-scheduled-run.png',fullPage:true});
    expect(errors).toEqual([]);
  }finally{
    await stopChildren(children);
    source.close();
    await rm(dir,{recursive:true,force:true});
  }
});

test('a firmware folder on the gateway: its setting, the folder as source, files it ignores and a missing folder',async({page})=>{
  test.setTimeout(150000);
  const dir=await mkdtemp(join(tmpdir(),'zeesm-ota-folder-ui-')),children:ChildProcess[]=[];
  const token=randomBytes(32).toString('hex'),url='http://127.0.0.1:18863';
  const folder=join(dir,'firmware');
  try{
    await mkdir(folder);
    await writeFile(join(folder,'switch-5.ota'),image(0x01000005,1600));
    await writeFile(join(folder,'readme.txt'),'Zigbee OTA files go here');
    await writeFile(join(dir,'token'),token,{mode:0o600});
    await writeFile(join(dir,'config.toml'),`schema_version=1\ndata_dir=${JSON.stringify(join(dir,'data'))}\n[device_setup]\nenabled=false\n[ota]\nindex_sources=[]\nlocal_directories=[${JSON.stringify(folder)}]\n[api]\nunix_socket=""\nlisten="127.0.0.1:18863"\ntoken_file=${JSON.stringify(join(dir,'token'))}\n[ui]\nenabled=true\nassets_dir=${JSON.stringify(resolve('dist'))}\n[[networks]]\nid="fdc49662-98a4-47ed-a3ed-8dbd045c3e2d"\nname="OTA fixture"\nbackend="emulator"\ntransport="tcp:127.0.0.1:19163"\nmode="attach"\n`);
    children.push(spawn('../target/debug/zeesm-emulator',['--listen','127.0.0.1:19163'],{stdio:'inherit'}));
    children.push(spawn('../target/debug/zeesm',['serve','--config',join(dir,'config.toml')],{stdio:'inherit'}));
    await expect.poll(async()=>{try{return(await(await fetch(`${url}/api/v1/resources`,{headers:{Authorization:`Bearer ${token}`}})).json()).items?.length}catch{return 0}}).toBe(2);
    const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));
    await page.setViewportSize({width:1280,height:1400});
    await page.goto(url);await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential').fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
    await page.getByRole('button',{name:'Emulated switch',exact:true}).click();await page.getByRole('group',{name:'Views of Emulated switch'}).getByRole('button',{name:'Maintenance',exact:true}).click();
    const update=page.getByRole('region',{name:'Firmware update'});
    const result=update.getByRole('article',{name:'Firmware check result'});
    // The folder's image is the update; the folder is named as its source, and the file that
    // is not firmware is said to be left out.
    await update.getByRole('button',{name:'Check for updates'}).click();
    await expect(result).toContainText('Update available (2 KB). Installed version: 1.2.3.',{timeout:30000});
    await expect(result).toContainText(`Source: ${folder}`);
    await expect(result).toContainText(`1 file in ${folder} is not offered: not a Zigbee OTA image`);
    await page.screenshot({path:'test-results/ota-folder-update-available.png',fullPage:true});
    await result.getByRole('button',{name:'Install update'}).click();
    const status=update.getByRole('article',{name:'Firmware update operation'}).getByRole('status');
    await expect(status).toHaveText('Firmware updated',{timeout:60000});
    await expect(update.getByText('Device now reports version 0x01000005 (was 0x01000000). The device details are being refreshed.')).toBeVisible();

    // A folder that is gone is a plain reason.
    await rm(folder,{recursive:true,force:true});
    await update.getByRole('button',{name:'Check for updates'}).click();
    await expect(result).toContainText('Couldn’t check: A firmware folder configured on the gateway does not exist.',{timeout:30000});
    await page.screenshot({path:'test-results/ota-folder-missing.png',fullPage:true});
    await page.setViewportSize({width:390,height:844});expect(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth)).toBe(true);
    await page.setViewportSize({width:1280,height:1400});

    // The settings form lists the folder and asks for full locations.
    await page.getByRole('button',{name:'Configuration',exact:true}).click();
    const folders=page.getByLabel(/^Firmware folders on this gateway/);
    await expect(folders).toHaveValue(folder);
    await expect(page.getByText('Folders on the gateway where you place Zigbee OTA files, one full location per line.',{exact:false})).toBeVisible();
    await folders.fill(`${folder}\nfirmware`);
    await expect(page.getByText('Enter the full location, starting from the top folder.',{exact:true})).toBeVisible();
    await expect(folders).toHaveAttribute('aria-invalid','true');
    await page.screenshot({path:'test-results/ota-folder-setting-invalid.png',fullPage:true});
    expect(errors).toEqual([]);
  }finally{
    await stopChildren(children);
    await rm(dir,{recursive:true,force:true});
  }
});
