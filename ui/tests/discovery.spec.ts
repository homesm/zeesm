import {test,expect} from '@playwright/test';
import {spawn,type ChildProcess} from 'node:child_process';
import {mkdtemp,writeFile,readFile,rm,mkdir,symlink,unlink} from 'node:fs/promises';
import {createSocket,type Socket} from 'node:dgram';
import {createServer,type Server} from 'node:http';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {randomBytes} from 'node:crypto';
import {stopChildren} from './processes';
const children:ChildProcess[]=[],token=randomBytes(32).toString('hex'),url='http://127.0.0.1:18850';
const network='5d0c7a1e-3f7b-4f3e-9d55-2a8f0b6c1e42';
const byId='/dev/serial/by-id/usb-SMLIGHT_SMLIGHT_SLZB-07Mg24_ui-if00-port0';
// The MAC address the information page reports, once the test turns it on.
let directory='',responder:Socket|null=null,page80:Server|null=null,mac='';

// Coordinators announce themselves by multicast DNS and answer a query from another port by
// unicast to it; the SMLIGHT one also serves its information page on port 80.
const name=(value:string)=>Buffer.concat([...value.split('.').map(l=>Buffer.concat([Buffer.from([Buffer.byteLength(l)]),Buffer.from(l)])),Buffer.from([0])]);
function record(owner:string,kind:number,data:Buffer){const head=Buffer.alloc(10);head.writeUInt16BE(kind,0);head.writeUInt16BE(1,2);head.writeUInt32BE(10,4);head.writeUInt16BE(data.length,8);return Buffer.concat([name(owner),head,data]);}
const announced:[string,string,number,number[],string[]][]=[
  ['_slzb-06._tcp.local','SLZB-Ultima3',6638,[127,0,0,1],[]],
  ['_zigbee-coordinator._tcp.local','Attic hub',6640,[127,0,0,3],['radio_type=ezsp','serial_number=attic-1']],
];
function answer(id:Buffer){
  const records=announced.flatMap(([service,instance,port,address,txt])=>{
    const full=`${instance}.${service}`,host=`${instance.toLowerCase().replace(/ /g,'-')}.local`,srv=Buffer.alloc(6);srv.writeUInt16BE(port,4);
    return [record(service,12,name(full)),record(full,33,Buffer.concat([srv,name(host)])),record(full,16,Buffer.concat(txt.map(e=>Buffer.concat([Buffer.from([e.length]),Buffer.from(e)])))),record(host,1,Buffer.from(address))];
  });
  const head=Buffer.from([id[0],id[1],0x84,0,0,0,0,records.length,0,0,0,0]);
  return Buffer.concat([head,...records]);
}
async function announce(){
  responder=createSocket({type:'udp4',reuseAddr:true});
  responder.on('message',(message,from)=>{if(message.length>=12&&!(message[2]&0x80)&&from.port!==5353)responder!.send(answer(message.subarray(0,2)),from.port,from.address);});
  await new Promise<void>(done=>responder!.bind(5353,()=>{responder!.addMembership('224.0.0.251');done();}));
}
async function silence(){await new Promise<void>(done=>responder?responder.close(()=>done()):done());responder=null;}

test.beforeAll(async()=>{
  directory=await mkdtemp(join(tmpdir(),'zeesm-discovery-ui-'));
  await writeFile(join(directory,'token'),token,{mode:0o600});
  await writeFile(join(directory,'config.toml'),[
    'schema_version=1','data_dir='+JSON.stringify(join(directory,'data')),
    '[api]','unix_socket=""','listen="127.0.0.1:18850"','token_file='+JSON.stringify(join(directory,'token')),
    '[ui]','enabled=true','assets_dir='+JSON.stringify(resolve('dist')),
    '[[networks]]','id="'+network+'"','name="Living room network"','backend="emulator"','transport="tcp:127.0.0.1:19150"','mode="attach"',
  ].join('\n'));
  children.push(spawn('../target/debug/zeesm-emulator',['--listen','127.0.0.1:19150','--network-id',network],{stdio:'inherit'}));
  // The SLZB-Ultima3 preset's radio ports: Z-Stack firmware on 7638, an OpenThread RCP on 6638.
  children.push(spawn('../target/debug/zeesm-znp-emulator',['--listen','127.0.0.1:7638'],{stdio:'inherit'}));
  children.push(spawn('../target/debug/zeesm-rcp-emulator',['--listen','127.0.0.1:6638','--devices','light'],{stdio:'inherit'}));
  children.push(spawn('../target/debug/zeesm',['serve','--config',join(directory,'config.toml')],{stdio:'inherit'}));
  await expect.poll(async()=>{try{return (await fetch(url+'/api/v1/info',{headers:{Authorization:'Bearer '+token}})).status}catch{return 0}}).toBe(200);
  page80=createServer((request,response)=>{
    if(request.url!=='/ha_info'){response.writeHead(404).end();return;}
    response.writeHead(200,{'Content-Type':'application/json'}).end(JSON.stringify({Info:{model:'SLZB-Ultima3',hostname:'SLZB-Ultima3',...(mac?{MAC:mac}:{}),radios:[{chip_index:0,zb_hw:'EFR32MG24',zb_type:2},{chip_index:1,zb_hw:'CC2674P10',zb_type:0},{chip_index:2,zb_hw:'EFR32ZG23'}]}}));
  });
  await new Promise<void>(done=>page80!.listen(80,'127.0.0.1',done));
  // A SMLIGHT stick by its stable path, and a USB serial port of unknown kind.
  await mkdir('/dev/serial/by-id',{recursive:true});await writeFile('/dev/ttyUSB8','');await symlink('../../ttyUSB8',byId);await writeFile('/dev/ttyACM9','');
  await announce();
});
test.afterAll(async()=>{
  await silence();await new Promise<void>(done=>page80?page80.close(()=>done()):done());
  await unlink(byId).catch(()=>{});await unlink('/dev/ttyUSB8').catch(()=>{});await unlink('/dev/ttyACM9').catch(()=>{});
  await stopChildren(children);if(directory)await rm(directory,{recursive:true,force:true});
});

test('add coordinator offers found network and USB coordinators pre-filled, skips added ones and looks up an address',async({page})=>{
  test.setTimeout(60000);
  const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));
  await page.setViewportSize({width:1440,height:1100});
  await page.goto(url);await page.getByRole('button',{name:'Sign in with an API credential'}).click();await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
  await page.getByRole('button',{name:'Networks',exact:true}).click();await page.getByRole('button',{name:'Coordinators',exact:true}).click();
  await page.getByRole('button',{name:'Add coordinator',exact:true}).click();
  const editor=page.getByRole('region',{name:'Coordinator settings'}),list=editor.getByRole('list',{name:'Found coordinators'});
  // Nothing is scanned until the user asks.
  await expect(editor.getByText('Scan your local network and USB ports for coordinators that are ready to add. Nothing is scanned until you ask.')).toBeVisible();
  await expect(list).toHaveCount(0);
  await page.screenshot({path:'test-results/coordinator-discovery-idle.png',fullPage:true});
  await editor.getByRole('button',{name:'Scan for coordinators',exact:true}).click();
  await expect(editor.getByText('Searching your local network and USB ports for coordinators.')).toBeVisible();
  await page.screenshot({path:'test-results/coordinator-discovery-searching.png',fullPage:true});
  await expect(list.getByRole('listitem')).toHaveCount(4);
  await expect(list.getByRole('listitem').filter({hasText:'SMLIGHT SLZB-Ultima3'})).toContainText('slzb-ultima3.local · 127.0.0.1');
  await expect(list.getByRole('listitem').filter({hasText:'SMLIGHT SLZB-Ultima3'})).toContainText('Radio chips: EFR32MG24, CC2674P10.');
  await expect(list.getByRole('listitem').filter({hasText:'Attic hub'})).toContainText('Driver: Silicon Labs Ember (EZSP)');
  await expect(list.getByRole('listitem').filter({hasText:'SMLIGHT SLZB-07Mg24'})).toContainText(byId);
  await page.screenshot({path:'test-results/coordinator-discovery-found.png',fullPage:true});
  // Each found radio's firmware is read right away, the most likely driver first: Z-Stack on the
  // Ultima3's TI radio, an OpenThread RCP on its EFR32; nothing answers at the Attic hub or on
  // the stick, which is no serial device here.
  const ultima=list.getByRole('listitem').filter({hasText:'SMLIGHT SLZB-Ultima3'});
  await expect(ultima.locator('.found-check[data-state=ok]')).toHaveCount(2,{timeout:30000});
  // The firmware in words with when it was read, then the verified settings in boxes.
  await expect(ultima).toContainText(/CC2674P10: Zigbee coordinator firmware .+, checked .+\./);
  await expect(ultima).toContainText(/EFR32MG24: OpenThread RCP firmware .+ for ZigbeeHostStack, checked .+\./);
  await expect(ultima.locator('.sweep-verified b')).toHaveText([/:7638$/,'TI ZNP',/:6638$/,/ZigbeeHostStack/]);
  // A network radio has no baud rate or flow control in zeesm; each block says why.
  await expect(ultima.locator('.sweep-verified .sweep-note')).toHaveText(Array(2).fill('A network radio: zeesm reaches it over the network, so its baud rate and flow control are set on the adapter, not here.'));
  await expect(list.getByRole('listitem').filter({hasText:'Attic hub'}).locator('.found-check[data-state=bad]')).toHaveText('Attic hub: could not be reached.',{timeout:30000});
  await expect(list.getByRole('listitem').filter({hasText:'SMLIGHT SLZB-07Mg24'}).locator('.found-check[data-state=bad]')).toHaveCount(1,{timeout:30000});
  // A USB device of unknown kind is asked only when the user turns that on.
  const bare=list.getByRole('listitem').filter({hasText:'/dev/ttyACM9'});
  await expect(bare).toContainText('A USB device of unknown kind: its firmware is read only when you turn that on below.');
  await expect(bare.locator('.found-check')).toHaveCount(0);
  await page.screenshot({path:'test-results/coordinator-discovery-checked.png',fullPage:true});
  await editor.getByRole('checkbox',{name:'Also read the firmware of USB devices of unknown kind',exact:true}).check();
  await expect(bare.locator('.found-check[data-state=bad]')).toHaveCount(1,{timeout:40000});
  await expect(bare).not.toContainText('A USB device of unknown kind');

  // A generic announced coordinator: its address, port and driver are filled in.
  await editor.getByRole('button',{name:'Use Attic hub',exact:true}).click();
  await expect(editor.getByLabel('Coordinator name',{exact:true})).toHaveValue('Attic hub');
  await expect(editor.getByLabel('Coordinator IP address and port',{exact:true})).toHaveValue('127.0.0.3:6640');
  await expect(editor.getByRole('combobox',{name:'Radio driver',exact:true})).toHaveValue('ember');
  await expect(editor.getByText('Filled in from the found coordinator. Check the settings, then validate and save.')).toBeVisible();
  // Its firmware was read after the search; nothing listens there, so the announced driver stays.
  await expect(editor.getByText('This radio could not be reached, so its driver was not changed.')).toBeVisible();
  await expect(editor.getByRole('combobox',{name:'Radio driver',exact:true})).toHaveValue('ember');
  await editor.getByRole('button',{name:'Validate settings'}).click();await expect(editor.getByText('Settings ready to save')).toBeVisible();
  await editor.getByRole('button',{name:'Save coordinator'}).click();
  await expect(editor.getByText('Coordinator settings saved. Other running networks remain connected.')).toBeVisible();
  await editor.getByRole('button',{name:'Close editor'}).click();
  await expect(page.getByRole('article',{name:'Attic hub'})).toContainText('tcp:127.0.0.3:6640');

  // Added coordinators are not offered again.
  await page.getByRole('button',{name:'Add coordinator',exact:true}).click();
  await editor.getByRole('button',{name:'Scan for coordinators',exact:true}).click();
  await expect(list.getByRole('listitem')).toHaveCount(3);
  const added=editor.getByRole('list',{name:'Coordinators already added'});
  await expect(added.getByRole('listitem').filter({hasText:'Attic hub: already added'})).toContainText('127.0.0.3');

  // A known model: the preset fills both radios and their ports at the found address.
  await editor.getByRole('button',{name:'Use SMLIGHT SLZB-Ultima3',exact:true}).click();
  await expect(editor.getByRole('combobox',{name:'Your coordinator',exact:true})).toHaveValue('smlight-slzb-ultima3');
  await expect(editor.getByLabel('Coordinator name',{exact:true})).toHaveValue('SMLIGHT SLZB-Ultima3');
  await expect(editor.getByLabel('IP address or host name',{exact:true})).toHaveValue('127.0.0.1');
  await editor.getByText('Advanced radio settings',{exact:true}).click();
  await expect(editor.getByRole('group',{name:'Radio CC2674P10'}).getByLabel('Port',{exact:true})).toHaveValue('7638');
  await expect(editor.getByRole('group',{name:'Radio EFR32MG24'}).getByLabel('Port',{exact:true})).toHaveValue('6638');
  // Each radio's firmware is read once and chooses its driver: the preset's Ember driver gives
  // way to ZigbeeHostStack for the OpenThread RCP.
  await expect(editor.getByRole('note').filter({hasText:/^CC2674P10 answered with .+, so its driver is TI ZNP\.$/})).toBeVisible();
  await expect(editor.getByRole('note').filter({hasText:/^EFR32MG24 runs OpenThread RCP firmware \(.+\), so its driver is ZigbeeHostStack\. ZigbeeHostStack is off\./})).toBeVisible();
  await expect(editor.getByRole('group',{name:'Radio CC2674P10'}).getByRole('combobox',{name:'Radio driver',exact:true})).toHaveValue('znp');
  await expect(editor.getByRole('group',{name:'Radio EFR32MG24'}).getByRole('combobox',{name:'Radio driver',exact:true})).toHaveValue('zhs');
  await page.screenshot({path:'test-results/coordinator-discovery-used.png',fullPage:true});
  await editor.getByRole('button',{name:'Validate settings'}).click();await expect(editor.getByText('Settings ready to save')).toBeVisible();

  // A USB coordinator: its stable serial path and model preset.
  await editor.getByRole('button',{name:'Use SMLIGHT SLZB-07Mg24',exact:true}).click();
  await expect(editor.getByRole('combobox',{name:'Your coordinator',exact:true})).toHaveValue('smlight-slzb-07mg24');
  await expect(editor.getByLabel('Serial device path',{exact:true})).toHaveValue(byId);
  await page.screenshot({path:'test-results/coordinator-discovery-usb.png',fullPage:true});

  // Looking up an address finds a coordinator that the network search cannot reach.
  await editor.getByLabel('Coordinator address',{exact:true}).fill('127.0.0.2');
  await editor.getByRole('button',{name:'Look up',exact:true}).click();
  await expect(editor.getByText('No coordinator information was found at 127.0.0.2. Choose your coordinator below and enter its address.')).toBeVisible();
  await page.screenshot({path:'test-results/coordinator-discovery-lookup-missing.png',fullPage:true});
  await silence();await unlink(byId);await unlink('/dev/ttyUSB8');await unlink('/dev/ttyACM9');
  await editor.getByRole('button',{name:'Search again',exact:true}).click();
  await expect(editor.getByText('No new coordinators were found.')).toBeVisible();
  await page.screenshot({path:'test-results/coordinator-discovery-empty.png',fullPage:true});
  await editor.getByLabel('Coordinator address',{exact:true}).fill('127.0.0.1');
  await editor.getByLabel('Coordinator address',{exact:true}).press('Enter');
  await expect(list.getByRole('listitem').filter({hasText:'SMLIGHT SLZB-Ultima3'})).toBeVisible();
  await page.screenshot({path:'test-results/coordinator-discovery-lookup.png',fullPage:true});
  // An adapter whose information page reports the MAC address that the page at a configured
  // address reports is the configured one; remembering it records that address.
  mac='58:E6:C5:12:34:56';
  await editor.getByLabel('Coordinator address',{exact:true}).press('Enter');
  const known=added.getByRole('listitem').filter({hasText:'Living room network radio: already added'});
  await expect(known).toBeVisible();
  await known.getByRole('button',{name:'Remember this device',exact:true}).click();
  await expect(known).toContainText('Remembered: later searches recognize this device wherever it is found.');
  await expect(known.getByRole('button',{name:'Remember this device',exact:true})).toHaveCount(0);
  expect(await readFile(join(directory,'config.toml'),'utf8')).toContain('mac = "58:e6:c5:12:34:56"');
  await page.screenshot({path:'test-results/coordinator-discovery-remembered.png',fullPage:true});
  await page.setViewportSize({width:390,height:844});
  expect(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth)).toBe(true);
  await page.screenshot({path:'test-results/coordinator-discovery-mobile.png',fullPage:true});
  expect(errors).toEqual([]);
});

test('a USB radio is asked at each speed and flow control until it answers, and its settings take what answered',async({page})=>{
  test.setTimeout(90000);
  const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));
  // An SLZB-07p10 whose Z-Stack answers only at 460800 baud with hardware flow control.
  const tty='/dev/ttyUSB7',stick='/dev/serial/by-id/usb-SMLIGHT_SMLIGHT_SLZB-07p10_sweep-if00-port0';
  children.push(spawn('../target/debug/zeesm-znp-emulator',['--listen','127.0.0.1:7640'],{stdio:'inherit'}));
  const radio=spawn('python3',['tests/serial-radio.py',tty,stick,'7640','460800','hardware'],{stdio:['pipe','pipe','inherit']});children.push(radio);
  await new Promise<void>((ready,fail)=>{radio.stdout!.on('data',data=>{if(String(data).includes('ready'))ready();});radio.on('exit',code=>fail(new Error(`serial radio exited with ${code}`)));});
  try {
    await page.setViewportSize({width:1440,height:1100});
    await page.goto(url);await page.getByRole('button',{name:'Sign in with an API credential'}).click();await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
    await page.getByRole('button',{name:'Networks',exact:true}).click();await page.getByRole('button',{name:'Coordinators',exact:true}).click();
    await page.getByRole('button',{name:'Add coordinator',exact:true}).click();
    const editor=page.getByRole('region',{name:'Coordinator settings'}),list=editor.getByRole('list',{name:'Found coordinators'});
    await editor.getByRole('button',{name:'Scan for coordinators',exact:true}).click();
    const found=list.getByRole('listitem').filter({hasText:'SMLIGHT SLZB-07p10'});
    // Each step shows what it asks in boxes of their own: Z-Stack at its model's speed without
    // flow control first, every speed without flow control before RTS/CTS, then the OpenThread
    // RCP a TI chip may run, then the text console.
    await expect(found.locator('.found-check[data-state=checking]')).toHaveText('CC2674P10: reading its firmware…',{timeout:20000});
    const asked=found.locator('.sweep-now b');
    // The boxes of a step with their values, read at one moment.
    const boxes=()=>found.evaluateHandle(item=>{const nodes=[...item.querySelectorAll('.sweep-now b')];return {nodes,texts:nodes.map(n=>n.textContent)};});
    let first=await boxes();
    await expect.poll(async()=>{first=await boxes();return first.evaluate(b=>b.texts);}).toEqual([stick,'Z-Stack (ZNP)','115200','None','1 / 21']);
    await expect(asked).toHaveText([stick,'Z-Stack (ZNP)','230400','None','2 / 21'],{timeout:10000});
    // Only the values that changed are drawn anew, so only they play the change animation: a
    // fading ring around the box and a slide of the value, of which reduced motion keeps the ring.
    expect(await first.evaluate(b=>b.nodes.map(n=>n.isConnected))).toEqual([true,true,false,true,false]);
    const animations=()=>asked.nth(2).evaluate(e=>[getComputedStyle(e).animationName,getComputedStyle(e.firstElementChild!).animationName]);
    expect(await animations()).toEqual(['sweep-mark','sweep-value-in']);
    await page.emulateMedia({reducedMotion:'reduce'});
    expect(await animations()).toEqual(['sweep-mark','none']);
    await page.emulateMedia({reducedMotion:null});
    await expect(asked).toHaveText([stick,'Z-Stack (ZNP)','460800','None','3 / 21'],{timeout:10000});
    await expect(found.locator('.sweep-now .sweep-field').first()).toContainText('Port');
    await expect(found.locator('.found-check[data-state=ok]')).toHaveText(/^CC2674P10: Zigbee coordinator firmware .+, checked .+\.$/,{timeout:10000});
    // The speed and flow control it answered with, which its settings will use, marked verified.
    await expect(found.locator('.sweep-verified b')).toHaveText([stick,'TI ZNP','460800','Hardware (RTS/CTS)']);
    await expect(found.locator('.sweep-now:not(.sweep-verified)')).toHaveCount(0);
    await editor.getByRole('button',{name:'Use SMLIGHT SLZB-07p10',exact:true}).click();
    await editor.getByText('Advanced radio settings',{exact:true}).click();
    await expect(editor.getByRole('combobox',{name:'Baud rate',exact:true})).toHaveValue('460800');
    await expect(editor.getByRole('combobox',{name:'Flow control',exact:true})).toHaveValue('hardware');
    // Z-Stack frames do not escape XON and XOFF, so its radio is not offered software flow control.
    await expect(editor.getByRole('combobox',{name:'Flow control',exact:true}).locator('option')).toHaveText(['None','Hardware (RTS/CTS)']);
    // Saved and checked, the radio is listed as added, in the same layout: its firmware with the
    // check's time, then its settings as boxes, marked verified.
    await editor.getByRole('button',{name:'Validate settings'}).click();await expect(editor.getByText('Settings ready to save')).toBeVisible();
    await editor.getByRole('button',{name:'Save coordinator'}).click();
    await expect(editor.getByText(/^Coordinator settings saved\./)).toBeVisible();
    await editor.getByRole('button',{name:'Close editor'}).click();
    // Saving checks the radio's firmware.
    const card=page.getByRole('article',{name:'SMLIGHT SLZB-07p10'});
    await expect(card.getByText('Verified',{exact:true})).toBeVisible({timeout:20000});
    await page.getByRole('button',{name:'Add coordinator',exact:true}).click();
    await editor.getByRole('button',{name:'Scan for coordinators',exact:true}).click();
    const added=editor.getByRole('list',{name:'Coordinators already added'}).getByRole('listitem').filter({hasText:'SMLIGHT SLZB-07p10: already added'});
    await expect(added.locator('.found-check[data-state=ok]')).toHaveText(/: Zigbee coordinator firmware .+, checked .+\.$/,{timeout:20000});
    await expect(added.locator('.sweep-verified b')).toHaveText([stick,'TI ZNP','460800','Hardware (RTS/CTS)']);
    expect(errors).toEqual([]);
  } finally {
    // The radio removes its paths when its input closes.
    const exited=new Promise(done=>radio.exitCode!==null?done(null):radio.once('exit',done));
    radio.stdin!.end();await exited;
  }
});

test('a USB radio whose firmware zeesm cannot run shows the settings it answered with, marked unsupported',async({page})=>{
  test.setTimeout(90000);
  const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));
  // An SLZB-07 running EmberZNet with EZSP 12, older than zeesm runs, at its usual 115200 baud
  // with software flow control: the first step asks exactly that.
  const tty='/dev/ttyUSB6',stick='/dev/serial/by-id/usb-SMLIGHT_SMLIGHT_SLZB-07_unsupported-if00-port0';
  children.push(spawn('../target/debug/zeesm-ezsp-emulator',['--listen','127.0.0.1:7641','--protocol-version','12'],{stdio:'inherit'}));
  const radio=spawn('python3',['tests/serial-radio.py',tty,stick,'7641','115200','software'],{stdio:['pipe','pipe','inherit']});children.push(radio);
  await new Promise<void>((ready,fail)=>{radio.stdout!.on('data',data=>{if(String(data).includes('ready'))ready();});radio.on('exit',code=>fail(new Error(`serial radio exited with ${code}`)));});
  try {
    await page.setViewportSize({width:1440,height:1100});
    await page.goto(url);await page.getByRole('button',{name:'Sign in with an API credential'}).click();await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
    await page.getByRole('button',{name:'Networks',exact:true}).click();await page.getByRole('button',{name:'Coordinators',exact:true}).click();
    await page.getByRole('button',{name:'Add coordinator',exact:true}).click();
    const editor=page.getByRole('region',{name:'Coordinator settings'}),list=editor.getByRole('list',{name:'Found coordinators'});
    await editor.getByRole('button',{name:'Scan for coordinators',exact:true}).click();
    const found=list.getByRole('listitem').filter({hasText:'SLZB-07_unsupported'});
    // The cross and the reason stay; the settings it answered with are boxes marked unsupported.
    await expect(found.locator('.found-check[data-state=bad]')).toHaveText(/^EFR32MG21: .+ \(EZSP 12\), a version zeesm cannot run\. Update its firmware\.$/,{timeout:20000});
    await expect(found.locator('.sweep-unsupported b')).toHaveText([stick,'Silicon Labs Ember (EZSP)','115200','Software (XON/XOFF)']);
    await expect(found.locator('.sweep-verified')).toHaveCount(0);
    expect(errors).toEqual([]);
  } finally {
    const exited=new Promise(done=>radio.exitCode!==null?done(null):radio.once('exit',done));
    radio.stdin!.end();await exited;
  }
});
