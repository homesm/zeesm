import { test, expect } from '@playwright/test';
import { spawn, ChildProcess } from 'node:child_process';
import { mkdtemp, writeFile, rm } from 'node:fs/promises';
import { createServer, Server, Socket } from 'node:net';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { randomBytes } from 'node:crypto';

// Firmware checks on the Coordinators screen: a TI ZNP emulator, an OpenThread radio answering
// Spinel, a listener that never answers and a closed port.
const token=randomBytes(32).toString('hex'),url='http://127.0.0.1:18795';
const ids={ti:'6b1f8a52-0f5e-4e55-9a51-6a7f0c1d2e01',thread:'6b1f8a52-0f5e-4e55-9a51-6a7f0c1d2e02',silent:'6b1f8a52-0f5e-4e55-9a51-6a7f0c1d2e03',closed:'6b1f8a52-0f5e-4e55-9a51-6a7f0c1d2e04'};
let dir='';let daemon:ChildProcess;let radio:ChildProcess;const servers:Server[]=[];const sockets:Socket[]=[];
function fcs(data:number[]){let crc=0xffff;for(const b of data){crc^=b;for(let i=0;i<8;i++)crc=crc&1?(crc>>>1)^0x8408:crc>>>1}return ~crc&0xffff}
function hdlc(payload:number[]){const raw=[...payload];const c=fcs(payload);raw.push(c&0xff,c>>8);const out=[0x7e];for(const b of raw){if([0x7e,0x7d,0x11,0x13,0xf8].includes(b))out.push(0x7d,b^0x20);else out.push(b)}out.push(0x7e);return Buffer.from(out)}
// An OpenThread radio co-processor: protocol 4.3, its firmware name and hardware address.
function threadRadio(socket:Socket){
  sockets.push(socket);let frame:number[]=[],escaped=false;
  socket.on('data',data=>{for(const b of data){if(b===0x7e){const f=frame;frame=[];if(f.length<5||f[1]!==2)continue;
    const value=f[2]===1?[4,3]:f[2]===2?[...Buffer.from('SL-OPENTHREAD/2.4.4.0_GitHub-7074a43e4; EFR32; Mar 14 2024\0')]:f[2]===8?[0x28,0x2c,0x02,0xff,0xfe,0x01,0x02,0x03]:null;
    if(value)socket.write(hdlc([f[0],6,f[2],...value]))}else if(b===0x7d)escaped=true;else{frame.push(escaped?b^0x20:b);escaped=false}}});
  socket.on('error',()=>{});
}
async function listen(port:number,handler:(s:Socket)=>void){const server=createServer(handler);servers.push(server);await new Promise<void>(done=>server.listen(port,'127.0.0.1',done))}
async function stop(child:ChildProcess){if(child.exitCode!==null)return;await new Promise<void>(done=>{child.once('exit',()=>done());child.kill('SIGTERM')})}
const coordinator=(id:string,name:string,backend:string,port:number)=>`[[coordinators]]\nid="${id}"\nname="${name}"\nbackend="${backend}"\ntransport="tcp:127.0.0.1:${port}"\n`;
test.beforeAll(async()=>{
  dir=await mkdtemp(join(tmpdir(),'zeesm-radio-check-'));await writeFile(join(dir,'token'),token,{mode:0o600});
  await writeFile(join(dir,'config.toml'),`schema_version=1\ndata_dir=${JSON.stringify(join(dir,'data'))}\n[device_setup]\nenabled=false\n[api]\nunix_socket=""\nlisten="127.0.0.1:18795"\ntoken_file=${JSON.stringify(join(dir,'token'))}\n[ui]\nenabled=true\nassets_dir=${JSON.stringify(resolve('dist'))}\n`
    +coordinator(ids.ti,'Kitchen TI stick','znp',19095)+coordinator(ids.thread,'SLZB second radio','znp',19096)+coordinator(ids.silent,'Silent radio','deconz',19098)+coordinator(ids.closed,'Unplugged radio','znp',19097));
  await listen(19096,threadRadio);await listen(19098,socket=>{sockets.push(socket);socket.on('error',()=>{})});
  radio=spawn('../target/debug/zeesm-znp-emulator',['--listen','127.0.0.1:19095'],{stdio:'inherit'});
  daemon=spawn('../target/debug/zeesm',['serve','--config',join(dir,'config.toml')],{stdio:'inherit'});
  for(let i=0;i<100;i++){try{const response=await fetch(`${url}/api/v1/radio-checks`,{headers:{Authorization:`Bearer ${token}`}});if(response.ok)return}catch{}await new Promise(r=>setTimeout(r,100))}throw Error('daemon did not start');
});
test.afterAll(async()=>{for(const s of sockets)s.destroy();for(const s of servers)s.close();if(daemon)await stop(daemon);if(radio)await stop(radio);if(dir)await rm(dir,{recursive:true,force:true})});

test('each radio shows whether it runs Zigbee coordinator firmware, with a check again button',async({page})=>{
  test.setTimeout(120000);const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));
  await page.setViewportSize({width:1440,height:1300});
  await page.goto(url);await page.getByRole('button',{name:'Sign in with an API credential'}).click();await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
  await page.getByRole('button',{name:'Networks',exact:true}).click();await page.getByRole('button',{name:'Coordinators',exact:true}).click();
  const ti=page.getByRole('article',{name:'Kitchen TI stick'}),thread=page.getByRole('article',{name:'SLZB second radio'});
  const silent=page.getByRole('article',{name:'Silent radio'}),closed=page.getByRole('article',{name:'Unplugged radio'});
  // Nothing is checked on its own at startup.
  for(const card of [ti,thread,silent,closed])await expect(card.getByText('The firmware has not been checked yet.')).toBeVisible();
  await page.screenshot({path:'test-results/radio-check-empty.png',fullPage:true});

  await ti.getByRole('button',{name:'Check firmware',exact:true}).click();
  await expect(ti.getByText('Verified',{exact:true})).toBeVisible({timeout:20000});
  await expect(ti.getByText('This radio runs Zigbee coordinator firmware for TI ZNP.')).toBeVisible();
  await expect(ti.getByText(/^Z-Stack /)).toBeVisible();await expect(ti.getByText('0x00124b0000000000',{exact:true})).toBeVisible();
  // The TI ZNP check has run on a real radio, so it carries no untested-hardware note.
  await expect(ti.getByText('This check has not yet been tested with real TI ZNP hardware.')).toHaveCount(0);

  await thread.getByRole('button',{name:'Check firmware',exact:true}).click();
  await expect(thread.getByRole('alert')).toHaveText('This radio runs Thread (OpenThread) firmware, not Zigbee coordinator firmware. Reflash it with Zigbee coordinator firmware for TI ZNP to use it here.',{timeout:30000});
  await expect(thread.getByText('Not verified',{exact:true})).toBeVisible();
  // Radios carry the use; a coordinator whose only radio runs Thread has no Zigbee radio to use.
  await expect(thread.locator(':scope > .badge')).toHaveText('No Zigbee radio');await expect(ti.locator(':scope > .badge')).toHaveText('Not in use');
  // Shared badge colours: a verified radio green, a failed check red, a coordinator with only a Thread radio amber, an unused one grey.
  await expect(ti.locator('.badge',{hasText:'Verified'})).toHaveClass('badge status success');await expect(thread.locator('.badge',{hasText:'Not verified'})).toHaveClass('badge status danger');
  await expect(thread.locator(':scope > .badge')).toHaveClass('badge status warning');await expect(ti.locator(':scope > .badge')).toHaveClass('badge status');await expect(ti.getByText('Not in use',{exact:true}).last()).toBeVisible();
  await expect(thread.getByText('SL-OPENTHREAD/2.4.4.0_GitHub-7074a43e4; EFR32; Mar 14 2024',{exact:true})).toBeVisible();
  await expect(thread.getByText('0x282c02fffe010203',{exact:true})).toBeVisible();

  // A radio that never answers is checked against every driver; the progress state shows meanwhile.
  await silent.getByRole('button',{name:'Check firmware',exact:true}).click();
  await expect(silent.getByRole('status')).toHaveText('Checking Checking the radio firmware.');
  await expect(silent.getByRole('status').locator('.badge')).toHaveClass('badge status warning');
  await expect(silent.getByRole('button',{name:'Check firmware',exact:true})).toBeDisabled();
  await page.screenshot({path:'test-results/radio-check-progress.png',fullPage:true});
  await expect(silent.getByRole('alert')).toHaveText('The radio did not answer as Zigbee coordinator firmware. Check the driver and serial speed, or reflash it with Zigbee coordinator firmware.',{timeout:60000});

  await closed.getByRole('button',{name:'Check firmware',exact:true}).click();
  await expect(closed.getByRole('alert')).toHaveText('Could not connect to the radio. Check that it is powered and that the address or port is right.',{timeout:20000});
  await page.screenshot({path:'test-results/radio-check-results.png',fullPage:true});

  // Results are kept with their date; checking again replaces them.
  await page.reload();await page.getByRole('button',{name:'Networks',exact:true}).click();await page.getByRole('button',{name:'Coordinators',exact:true}).click();
  await expect(ti.getByText('Verified',{exact:true})).toBeVisible();await expect(ti.getByText(/Checked /)).toBeVisible();
  await ti.getByRole('button',{name:'Check again',exact:true}).click();await expect(ti.getByText('Verified',{exact:true})).toBeVisible({timeout:20000});
  await page.setViewportSize({width:390,height:844});
  expect(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth)).toBe(true);
  await page.screenshot({path:'test-results/radio-check-mobile.png',fullPage:true});
  expect(errors).toEqual([]);
});
