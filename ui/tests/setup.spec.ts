import {test,expect} from '@playwright/test';
import {spawn} from 'node:child_process';
import {readFile,writeFile} from 'node:fs/promises';
import {join} from 'node:path';
import {randomBytes} from 'node:crypto';
import {createServer} from 'node:http';
import {stopChildren} from './processes';
import {expectAccessible,expectNoSidewaysScroll} from './axe';
import {close,gateway,networkNamed as network,operation,signIn} from './gateways';
// The setup guide on a gateway without a Zigbee network: register the radio, name the network,
// put a Zigbee network on the radio (created, imported or the one it holds) and start it.

test('a fresh gateway gets its first network through the setup guide',async({page})=>{
  test.setTimeout(240000);
  const g=await gateway(18913,[],[['zeesm-ezsp-emulator',['--listen','127.0.0.1:19611','--no-network']]]);
  try{
    const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));await page.setViewportSize({width:1280,height:1000});
    await signIn(page,g);
    // Devices lead to the setup while no Zigbee network exists.
    await expect(page.getByText('No Zigbee network is set up yet.',{exact:true})).toBeVisible();
    await expectAccessible(page,'devices without a network');
    await page.getByRole('button',{name:'Set up a Zigbee network',exact:true}).click();
    await expect(page).toHaveURL(/#\/networks\/setup$/);
    const guide=page.getByRole('region',{name:'Set up a Zigbee network'});
    // Step 1: no coordinator is registered, so the coordinator form is open in the guide.
    await expect(guide).toContainText('No coordinator is registered yet.');
    const editor=guide.getByRole('region',{name:'Coordinator settings'});
    await editor.getByLabel('Your coordinator').selectOption('network');
    await editor.getByLabel('Coordinator name').fill('Kitchen stick');
    await editor.getByLabel('Coordinator IP address and port').fill('127.0.0.1:19611');
    await editor.getByLabel('Radio driver').selectOption('ember');
    await expectAccessible(page,'setup with the coordinator form');
    await editor.getByRole('button',{name:'Validate settings',exact:true}).click();
    await editor.getByRole('region',{name:'Coordinator validation result'}).getByRole('button',{name:'Save coordinator',exact:true}).click();
    // The new radio is chosen as soon as the registry lists it, and its firmware can be checked.
    const radio=guide.getByRole('radio',{name:/^Kitchen stick/});
    await expect(radio).toBeChecked({timeout:30000});
    await expect(editor).toHaveCount(0);
    // Saving the coordinator checks its firmware; the check can be repeated from the guide.
    const check=guide.getByRole('group',{name:'Firmware check'});
    await expect(check).toContainText(/This radio runs Zigbee coordinator firmware for Silicon Labs (Ember|EZSP)\./,{timeout:30000});
    await check.getByRole('button',{name:'Check again',exact:true}).click();
    await expect(check.getByRole('button',{name:'Check again',exact:true})).toBeEnabled({timeout:30000});
    await expect(check).toContainText('Verified');
    // Step 2: the network is saved with the radio.
    await guide.getByLabel('Network name').fill('Home');
    await guide.getByRole('button',{name:'Save and continue',exact:true}).click();
    await expect(guide.getByRole('heading',{name:'3. Put a Zigbee network on the radio'})).toBeFocused({timeout:30000});
    await expect(guide).toContainText('Home uses Kitchen stick.');
    const saved=await network(g,'Home');
    expect({radio:saved.coordinator_id!==null,identity:saved.coordinator_identity,autostart:saved.autostart}).toEqual({radio:true,identity:null,autostart:false});
    await expect(page).toHaveURL(new RegExp(`#/networks/setup\\?id=${saved.id}$`));
    // Step 3: a new Zigbee network is created on the blank radio after the standard question.
    await guide.getByRole('radio',{name:/^Create a new Zigbee network/}).check();
    const creation=guide.getByRole('region',{name:'Network creation'});
    await expect(creation.getByRole('button',{name:'Review creation',exact:true})).toBeEnabled({timeout:30000});
    await expectAccessible(page,'setup choosing how to start');
    await creation.getByRole('button',{name:'Review creation',exact:true}).click();
    await page.getByRole('alertdialog',{name:'Create Home?',exact:true}).getByRole('button',{name:'Create on blank coordinator',exact:true}).click();
    // Step 4: start it; it starts with the gateway from now on.
    const start=guide.getByRole('heading',{name:'4. Start the network'});
    await expect(start).toBeFocused({timeout:90000});
    await expect(guide.getByLabel('Start this network whenever the gateway starts')).toBeChecked();
    await guide.getByRole('button',{name:'Start the network',exact:true}).click();
    await expect(guide.getByText('Home is running.',{exact:true})).toBeVisible({timeout:60000});
    await expect.poll(async()=>(await network(g,'Home')).autostart,{timeout:30000}).toBe(true);
    await expectAccessible(page,'setup finished');
    await guide.getByRole('button',{name:'Open pairing for 1 minute',exact:true}).click();
    await expect.poll(async()=>(await network(g,'Home')).permit_join_until,{timeout:30000}).not.toBeNull();
    // The address keeps the guide: a reload shows where it stands.
    await page.reload();
    await expect(page.getByRole('region',{name:'Set up a Zigbee network'}).getByText('Home is running.',{exact:true})).toBeVisible({timeout:30000});
    await page.setViewportSize({width:390,height:844});
    await expectNoSidewaysScroll(page,'setup finished on a phone');
    await page.getByRole('button',{name:'Go to devices',exact:true}).click();
    await expect(page.getByText('No Zigbee network is set up yet.',{exact:true})).toHaveCount(0);
    expect(errors).toEqual([]);
  }finally{await close(g)}
});

test('a Zigbee2MQTT network is brought over through the setup guide after the radio turns out blank',async({page})=>{
  test.setTimeout(240000);
  const radio='7b2e4c1a-3d5f-4e6a-8b9c-0d1e2f3a4b5c';
  const g=await gateway(18914,['[[coordinators]]','id="'+radio+'"','name="Z-Stack stick"','backend="znp"','transport="tcp:127.0.0.1:19612"'],[['zeesm-znp-emulator',['--listen','127.0.0.1:19612','--formation','blank']]]);
  try{
    const hex=(n:number)=>randomBytes(n).toString('hex');
    const backup={metadata:{format:'zigpy/open-coordinator-backup',version:1,source:'zigbee-herdsman@6.1.0',internal:{date:new Date(Date.now()-600000).toISOString(),znpVersion:2}},
      stack_specific:{zstack:{tclk_seed:hex(16)}},coordinator_ieee:'00124b0012345678',pan_id:'a62',extended_pan_id:'dddddddd00000001',nwk_update_id:0,security_level:5,channel:15,channel_mask:[15],
      network_key:{key:hex(16),sequence_number:0,frame_counter:10000},
      devices:[{nwk_address:'1f',ieee_address:'00158d0001020304',is_child:true,link_key:{key:hex(16),rx_counter:3,tx_counter:12000}},{nwk_address:'8a2b',ieee_address:'00158d0001020305',is_child:false}]};
    await writeFile(join(g.dir,'coordinator_backup.json'),JSON.stringify(backup));
    const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));await page.setViewportSize({width:1280,height:1000});
    await signIn(page,g);
    await page.getByRole('button',{name:'Networks',exact:true}).click();
    // The list leads to the guide until a network holds a Zigbee network.
    const callout=page.getByRole('region',{name:'Set up your Zigbee network'});
    await expectAccessible(page,'networks before setup');
    await callout.getByRole('button',{name:'Set up a network',exact:true}).click();
    const guide=page.getByRole('region',{name:'Set up a Zigbee network'});
    await guide.getByRole('radio',{name:/^Z-Stack stick/}).check();
    await guide.getByLabel('Network name').fill('Garden');
    await guide.getByRole('button',{name:'Save and continue',exact:true}).click();
    // Using the network on the radio fails on a blank radio and says what to do instead.
    await guide.getByRole('radio',{name:/^Use the network already on this radio/}).check({timeout:30000});
    await expect(guide.getByRole('heading',{name:'4. Start the network'})).toBeFocused();
    await guide.getByRole('button',{name:'Start the network',exact:true}).click();
    await expect(guide.getByRole('alert').filter({hasText:'The radio holds no Zigbee network to use.'})).toContainText('Choose another way to start in step 3',{timeout:60000});
    await expectAccessible(page,'setup after a failed start');
    await guide.getByRole('button',{name:'Choose another way',exact:true}).click();
    await expect(guide.getByRole('heading',{name:'3. Put a Zigbee network on the radio'})).toBeFocused();
    // The Zigbee2MQTT backup is checked, confirmed once and written onto the blank radio.
    await guide.getByRole('radio',{name:/^Bring a network over from Zigbee2MQTT or ZHA/}).check();
    const importing=guide.getByRole('region',{name:'Import from Zigbee2MQTT or ZHA'});
    await importing.getByLabel('Backup file or Zigbee2MQTT archive').setInputFiles(join(g.dir,'coordinator_backup.json'));
    const report=importing.getByRole('group',{name:'Backup check'});
    await expect(report).toContainText('This radio has no network. The backup is written onto it.',{timeout:60000});
    await report.getByLabel('Zigbee2MQTT or ZHA no longer runs this network, and will not run it again').check();
    await report.getByRole('button',{name:'Import backup',exact:true}).click();
    await page.getByRole('alertdialog',{name:'Import this backup into Garden?',exact:true}).getByRole('button',{name:'Import backup',exact:true}).click();
    await expect(guide.getByRole('heading',{name:'4. Start the network'})).toBeFocused({timeout:90000});
    await expect(guide).toContainText('The radio holds the Zigbee network Garden.');
    // The guide starts the network itself; the import form offers no second Start.
    await expect(importing).toHaveCount(0);
    await guide.getByLabel('Start this network whenever the gateway starts').uncheck();
    await guide.getByRole('button',{name:'Start the network',exact:true}).click();
    await expect(guide.getByText('Garden is running.',{exact:true})).toBeVisible({timeout:60000});
    const garden=await network(g,'Garden');
    expect({identity:garden.coordinator_identity.coordinator_ieee,autostart:garden.autostart}).toEqual({identity:'0x00124b0012345678',autostart:false});
    expect(errors).toEqual([]);
  }finally{await close(g)}
});

test('an adapter radio with OpenThread RCP firmware is found by address and gets a host-stack network through the setup guide',async({page})=>{
  test.setTimeout(240000);
  // The adapter's information page as SLZB-OS v3.4.2 reports it: Zigbee router firmware on the
  // EFR32MG24, an OpenThread RCP on the CC2674P10 and the Z-Wave chip as type 0.
  const info=createServer((request,response)=>{
    if(request.url!=='/ha_info'){response.writeHead(404).end();return;}
    response.writeHead(200,{'Content-Type':'application/json'}).end(JSON.stringify({Info:{model:'SLZB-Ultima3',hostname:'SLZB-Ultima3',radios:[{chip_index:0,zb_hw:'EFR32MG24',zb_type:1},{chip_index:1,zb_hw:'CC2674P10',zb_type:2},{chip_index:2,zb_hw:'EFR32ZG23',zb_type:0}]}}));
  });
  await new Promise<void>(done=>info.listen(18932,'127.0.0.1',done));
  // The preset serves the CC2674P10 on TCP 7638; the RCP emulator stands in for it.
  const g=await gateway(18916,['[host_stack]','enabled=true'],[['zeesm-rcp-emulator',['--listen','127.0.0.1:7638','--hwaddr','00:12:4b:00:00:00:00:31','--devices','light','--seed','13']]]);
  try{
    // Hidden tabs are emulated: the page reads document.hidden, kept across a reload.
    await page.addInitScript(()=>{
      let hidden=sessionStorage.getItem('zeesm-test-hidden')==='1';
      Object.defineProperty(document,'hidden',{configurable:true,get:()=>hidden});
      Object.defineProperty(document,'visibilityState',{configurable:true,get:()=>hidden?'hidden':'visible'});
      document.addEventListener('zeesm-test-visibility',event=>{hidden=(event as CustomEvent<boolean>).detail;sessionStorage.setItem('zeesm-test-hidden',hidden?'1':'0');document.dispatchEvent(new Event('visibilitychange'))});
    });
    const visibility=(hidden:boolean)=>page.evaluate(value=>document.dispatchEvent(new CustomEvent('zeesm-test-visibility',{detail:value})),hidden);
    const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));await page.setViewportSize({width:1280,height:1000});
    await signIn(page,g);
    await page.goto(g.url+'/#/networks/setup');
    const guide=page.getByRole('region',{name:'Set up a Zigbee network'});
    const editor=guide.getByRole('region',{name:'Coordinator settings'});
    await editor.getByLabel('Coordinator address',{exact:true}).fill('127.0.0.1:18932');
    await editor.getByRole('button',{name:'Look up',exact:true}).click();
    await editor.getByRole('button',{name:'Use SMLIGHT SLZB-Ultima3',exact:true}).click();
    // Each radio's firmware is read once and chooses its driver; a radio that cannot be read
    // keeps its suggested driver, and what the adapter reports for it is said plainly.
    await expect(editor).toContainText('Each radio needs Zigbee coordinator firmware, or OpenThread RCP firmware for ZigbeeHostStack.');
    await expect(editor.getByRole('note').filter({hasText:'CC2674P10'})).toHaveText('CC2674P10 runs OpenThread RCP firmware (zeesm-rcp-emulator/1), so its driver is ZigbeeHostStack.');
    await expect(editor.getByRole('note').filter({hasText:'EFR32MG24'})).toHaveText('EFR32MG24 could not be reached, so its driver was not changed. EFR32MG24 runs Zigbee router firmware, so it cannot be a coordinator. Flash Zigbee coordinator firmware onto it to run a network on it.');
    await editor.getByText('Advanced radio settings',{exact:true}).click();
    await expect(editor.getByRole('group',{name:'Radio CC2674P10'}).getByRole('combobox',{name:'Radio driver',exact:true})).toHaveValue('zhs');
    await expectAccessible(page,'setup with a found adapter and its radio firmware');
    await editor.getByRole('button',{name:'Validate settings',exact:true}).click();
    await editor.getByRole('region',{name:'Coordinator validation result'}).getByRole('button',{name:'Save coordinator',exact:true}).click();
    await guide.getByRole('radio',{name:/^SMLIGHT SLZB-Ultima3 · CC2674P10/}).check({timeout:30000});
    await expect(guide.getByRole('group',{name:'Firmware check'})).toContainText('This radio runs OpenThread RCP firmware, which ZigbeeHostStack runs the Zigbee network on.',{timeout:30000});
    await guide.getByLabel('Network name').fill('Home');
    await guide.getByRole('button',{name:'Save and continue',exact:true}).click();
    // The host stack holds no network for the radio: Start reports a blank radio at once,
    // without retrying, and the guide offers creating a network.
    await guide.getByRole('radio',{name:/^Use the network already on this radio/}).check({timeout:30000});
    await guide.getByRole('button',{name:'Start the network',exact:true}).click();
    await expect(guide.getByRole('alert').filter({hasText:'The radio holds no Zigbee network to use.'})).toBeVisible({timeout:30000});
    const blank=await network(g,'Home');
    expect({backend:blank.backend,state:blank.state,diagnostic:blank.diagnostic,create:blank.blank_radio?.create_new?.available}).toEqual({backend:'zhs',state:'stopped',diagnostic:'blank_radio',create:true});
    await guide.getByRole('button',{name:'Choose another way',exact:true}).click();
    await expect(guide.getByRole('radio',{name:/^Create a new Zigbee network/})).toBeChecked();
    const creation=guide.getByRole('region',{name:'Network creation'});
    await expect(creation.getByRole('button',{name:'Review creation',exact:true})).toBeEnabled({timeout:30000});
    await creation.getByRole('button',{name:'Review creation',exact:true}).click();
    await page.getByRole('alertdialog',{name:'Create Home?',exact:true}).getByRole('button',{name:'Create on blank coordinator',exact:true}).click();
    await expect(guide.getByRole('heading',{name:'4. Start the network'})).toBeFocused({timeout:90000});
    await guide.getByRole('button',{name:'Start the network',exact:true}).click();
    await expect(guide.getByText('Home is running.',{exact:true})).toBeVisible({timeout:60000});
    // A hidden tab pauses live updates: the page says so instead of loading without end, also
    // when it is opened hidden, and loads once it is shown.
    const live=page.getByLabel('Live updates from zeesm',{exact:true});
    await visibility(true);
    await expect(live).toHaveText('Live updates paused');
    await page.reload();
    await expect(page.getByRole('main').getByText('Live updates are paused while this tab is hidden. This view loads when you return to the tab.',{exact:true})).toBeVisible({timeout:30000});
    await expect(page.getByRole('main').getByText('Loading…',{exact:true})).toHaveCount(0);
    await expect(live).toHaveText('Live updates paused');
    await visibility(false);
    await expect(guide.getByText('Home is running.',{exact:true})).toBeVisible({timeout:30000});
    await expect(live).toHaveText('Live updates on');
    expect(errors).toEqual([]);
  }finally{await close(g);await new Promise<void>(done=>info.close(()=>done()))}
});

test('the setup guide uses the network a radio already holds',async({page})=>{
  test.setTimeout(180000);
  const radio='9c4d2e6f-1a3b-4c5d-8e7f-a0b1c2d3e4f5';
  const g=await gateway(18915,['[[coordinators]]','id="'+radio+'"','name="Office stick"','backend="ember"','transport="tcp:127.0.0.1:19613"'],[['zeesm-ezsp-emulator',['--listen','127.0.0.1:19613']]]);
  try{
    await page.setViewportSize({width:1280,height:1000});
    await signIn(page,g);
    await page.goto(g.url+'/#/networks/setup');
    const guide=page.getByRole('region',{name:'Set up a Zigbee network'});
    await guide.getByRole('radio',{name:/^Office stick/}).check();
    await guide.getByLabel('Network name').fill('Office');
    await guide.getByRole('button',{name:'Save and continue',exact:true}).click();
    await guide.getByRole('radio',{name:/^Use the network already on this radio/}).check({timeout:30000});
    await guide.getByRole('button',{name:'Start the network',exact:true}).click();
    await expect(guide.getByText('Office is running.',{exact:true})).toBeVisible({timeout:60000});
    // Once it runs, the guide saves the choice to start it with the gateway.
    await expect.poll(async()=>(await network(g,'Office')).autostart,{timeout:30000}).toBe(true);
    expect((await network(g,'Office')).coordinator_identity).not.toBeNull();
    // With a network running, the list offers the guide beside the editor instead of the callout.
    await guide.getByRole('button',{name:'Back to networks',exact:true}).first().click();
    await expect(page.getByRole('region',{name:'Set up your Zigbee network'})).toHaveCount(0);
    await expect(page.getByRole('button',{name:'Set up a network',exact:true})).toBeVisible();
  }finally{await close(g)}
});

test('a zeesm backup is restored through the setup guide after the record takes the backup network identity',async({page})=>{
  test.setTimeout(240000);
  const archived='8d2f6b40-1c3e-4a5b-9d7f-6e0a1b2c3d4e',radio='0e1f2a3b-4c5d-4e6f-8a9b-c0d1e2f3a4b5';
  // The source gateway exports its stopped network to the restore key of the new gateway.
  const source=await gateway(18922,['[[networks]]','id="'+archived+'"','name="Living room"','backend="emulator"','transport="tcp:127.0.0.1:19626"','mode="attach"'],
    [['zeesm-emulator',['--listen','127.0.0.1:19626','--network-id',archived,'--devices','2']]]);
  let archive=Buffer.alloc(0),identity='',recipient='';
  try{
  try{
    const keygen=spawn('../target/debug/zeesm',['backup','keygen','--output',join(source.dir,'identity')]);keygen.stdout.on('data',b=>recipient+=b);
    await new Promise<void>((ok,fail)=>keygen.on('exit',code=>code===0?ok():fail(Error('key generation failed'))));
    identity=await readFile(join(source.dir,'identity'),'utf8');
    await expect.poll(async()=>(await network(source,'Living room')).state,{timeout:30000}).toBe('ready');
    expect((await operation(source,{kind:'network',id:archived},'network.stop',{},(await network(source,'Living room')).revision)).status).toBe('succeeded');
    const exported=await operation(source,{kind:'network',id:archived},'network.backup.export',{recipients:[recipient.trim()]},(await network(source,'Living room')).revision) as {status:string;operation_id:string};
    expect(exported.status).toBe('succeeded');
    archive=Buffer.from(await(await fetch(source.url+'/api/v1/artifacts/'+exported.operation_id,{headers:source.headers})).arrayBuffer());
  }finally{
    // The source daemon stops; its radio stays for the new gateway.
    await stopChildren([source.children.pop()!]);
  }
  const g=await gateway(18921,['[[coordinators]]','id="'+radio+'"','name="Living room radio"','backend="emulator"','transport="tcp:127.0.0.1:19626"'],[],{files:{identity},backup:['restore_identity_file="{dir}/identity"']});
  try{
    const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));await page.setViewportSize({width:1280,height:1000});
    await signIn(page,g);
    await page.evaluate(()=>{location.hash='#/networks/setup'});
    const guide=page.getByRole('region',{name:'Set up a Zigbee network'});
    await guide.getByRole('radio',{name:/^Living room radio/}).check();
    await guide.getByLabel('Network name').fill('Living room');
    await guide.getByRole('button',{name:'Save and continue',exact:true}).click();
    await guide.getByRole('radio',{name:/^Restore a zeesm backup file/}).check({timeout:30000});
    const restore=guide.getByRole('region',{name:'Restore gateway archive'});
    await restore.getByLabel('Encrypted archive').setInputFiles({name:'living-room.zeesm.age',mimeType:'application/octet-stream',buffer:archive});
    // The record the guide made has its own ID: it takes the backup's after one question.
    const check=restore.getByRole('group',{name:'Archive check'});
    await expect(check).toContainText('This backup belongs to another network.',{timeout:60000});
    await expectAccessible(page,'setup with a backup of another network');
    await check.getByRole('button',{name:"Use the backup's network",exact:true}).click();
    const question=page.getByRole('alertdialog',{name:"Give Living room the backup's network identity?",exact:true});
    await expect(question).toContainText('Nothing is written to the radio.');
    await question.getByRole('button',{name:"Use the backup's network",exact:true}).click();
    await expect(page).toHaveURL(new RegExp(`#/networks/setup\\?id=${archived}$`),{timeout:60000});
    await expect(check).toContainText('The archive holds 2 devices.',{timeout:60000});
    await expect(check).not.toContainText('This backup belongs to another network.');
    expect((await(await fetch(g.url+'/api/v1/networks',{headers:g.headers})).json()).items.map((n:{id:string})=>n.id)).toEqual([archived]);
    await restore.getByRole('button',{name:'Restore archive',exact:true}).click();
    await page.getByRole('alertdialog',{name:'Restore the archive into Living room?',exact:true}).getByRole('button',{name:'Restore archive',exact:true}).click();
    await expect.poll(async()=>(await(await fetch(g.url+'/api/v1/resources',{headers:g.headers})).json()).items.length,{timeout:60000}).toBe(2);
    await expect(guide.getByRole('heading',{name:'4. Start the network'})).toBeFocused({timeout:60000});
    await guide.getByRole('button',{name:'Start the network',exact:true}).click();
    await expect(guide.getByText('Living room is running.',{exact:true})).toBeVisible({timeout:60000});
    expect(errors).toEqual([]);
  }finally{await close(g)}
  }finally{await close(source)}
});
