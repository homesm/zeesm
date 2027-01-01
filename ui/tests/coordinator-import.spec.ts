import {test,expect} from '@playwright/test';
import {spawn,type ChildProcess} from 'node:child_process';
import {mkdtemp,writeFile,rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {randomBytes} from 'node:crypto';
import {connect} from 'node:net';
import {stopChildren} from './processes';
// A network comes over from Zigbee2MQTT with its coordinator_backup.json: the Backups screen checks
// the file and the blank Z-Stack radio before anything changes, imports it after one question,
// and the network starts. Then the network moves onto an EmberZNet radio after a review.
const children:ChildProcess[]=[],token=randomBytes(32).toString('hex'),url='http://127.0.0.1:18883';
const network='3e6a9c2d-7b14-4f58-a0c3-5d2e8f1b6a47',zstack='4f7bad3e-8c25-4069-b1d4-6e3f902c7b58',ember='508cbe4f-9d36-417a-82e5-7f40a13d8c69';
let directory='';
const listening=(port:number)=>new Promise<boolean>(ok=>{const s=connect(port,'127.0.0.1',()=>{s.destroy();ok(true)});s.on('error',()=>ok(false))});
const headers={Authorization:'Bearer '+token,'Content-Type':'application/json'};
async function settled(id:string){
 let op:{status:string}={status:'queued'};
 await expect.poll(async()=>{op=await(await fetch(url+'/api/v1/operations/'+id,{headers})).json();return op.status},{timeout:60000}).not.toMatch(/^(queued|running)$/);
 return op;
}
test.beforeAll(async()=>{
 directory=await mkdtemp(join(tmpdir(),'zeesm-coordinator-import-ui-'));await writeFile(join(directory,'token'),token,{mode:0o600});
 const config=['schema_version=1','data_dir='+JSON.stringify(join(directory,'data')),'[backup]','automatic_refresh=false','[device_setup]','enabled=false','[api]','unix_socket=""','listen="127.0.0.1:18883"','token_file='+JSON.stringify(join(directory,'token')),'[ui]','enabled=true','assets_dir='+JSON.stringify(resolve('dist')),
  '[[coordinators]]','id="'+zstack+'"','name="Z-Stack stick"','backend="znp"','transport="tcp:127.0.0.1:19403"',
  '[[coordinators]]','id="'+ember+'"','name="EmberZNet stick"','backend="ember"','transport="tcp:127.0.0.1:19404"',
  '[[networks]]','id="'+network+'"','name="Garden"','coordinator_id="'+zstack+'"','mode="attach"','autostart=false'].join('\n');
 await writeFile(join(directory,'config.toml'),config);
 // Zigbee2MQTT's file: unpadded PAN identifier and network addresses, the time it was written.
 const hex=(n:number)=>randomBytes(n).toString('hex');
 const backup={metadata:{format:'zigpy/open-coordinator-backup',version:1,source:'zigbee-herdsman@6.1.0',internal:{date:new Date(Date.now()-600000).toISOString(),znpVersion:2}},
  stack_specific:{zstack:{tclk_seed:hex(16)}},coordinator_ieee:'00124b0012345678',pan_id:'a62',extended_pan_id:'dddddddd00000001',nwk_update_id:0,security_level:5,channel:15,channel_mask:[15],
  network_key:{key:hex(16),sequence_number:0,frame_counter:10000},
  devices:[{nwk_address:'1f',ieee_address:'00158d0001020304',is_child:true,link_key:{key:hex(16),rx_counter:3,tx_counter:12000}},{nwk_address:'8a2b',ieee_address:'00158d0001020305',is_child:false}]};
 await writeFile(join(directory,'coordinator_backup.json'),JSON.stringify(backup));
 children.push(spawn('../target/debug/zeesm-znp-emulator',['--listen','127.0.0.1:19403','--formation','blank'],{stdio:'inherit'}));
 children.push(spawn('../target/debug/zeesm-ezsp-emulator',['--listen','127.0.0.1:19404','--fragment','--no-network'],{stdio:'inherit'}));
 await expect.poll(()=>listening(19403)).toBe(true);await expect.poll(()=>listening(19404)).toBe(true);
 children.push(spawn('../target/debug/zeesm',['serve','--config',join(directory,'config.toml')],{stdio:'inherit'}));
 await expect.poll(async()=>{try{return(await(await fetch(url+'/api/v1/networks/'+network,{headers})).json()).state}catch{return ''}}).toBe('stopped');
});
test.afterAll(async()=>{await stopChildren(children);if(directory)await rm(directory,{recursive:true,force:true})});
test('a Zigbee2MQTT backup is checked, imported onto a blank radio and the network moves to another radio type',async({page})=>{
 test.setTimeout(240000);
 const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));await page.setViewportSize({width:1440,height:1400});
 await page.goto(url);await page.getByRole('button',{name:'Sign in with an API credential'}).click();await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
 await page.getByRole('button',{name:'Networks',exact:true}).click();
 const card=page.getByRole('article',{name:'Garden'});
 await card.getByRole('button',{name:'Backups',exact:true}).click();
 const screen=page.getByRole('region',{name:'Network backups'}),importing=screen.getByRole('region',{name:'Import from Zigbee2MQTT or ZHA'});
 await importing.getByLabel('Backup file or Zigbee2MQTT archive').setInputFiles(join(directory,'coordinator_backup.json'));
 // The check reports what will happen and changes nothing.
 const check=importing.getByRole('group',{name:'Backup check'});
 await expect(check).toContainText('zigbee-herdsman@6.1.0',{timeout:60000});
 await expect(check).toContainText('Channel 15, PAN ID 0x0a62');
 await expect(check).toContainText('2 devices');
 await expect(check).toContainText('This radio has no network. The backup is written onto it.');
 await expect(check).toContainText("The radio takes the network's coordinator address 0x00124b0012345678, so devices keep their trust center.");
 expect((await(await fetch(url+'/api/v1/networks/'+network,{headers})).json()).coordinator_identity).toBeNull();
 const importButton=check.getByRole('button',{name:'Import backup',exact:true});
 await expect(importButton).toBeDisabled();
 await check.getByLabel('Zigbee2MQTT or ZHA no longer runs this network, and will not run it again').check();
 await page.screenshot({path:'test-results/coordinator-import-check.png',fullPage:true});
 await importButton.click();
 const question=page.getByRole('alertdialog',{name:'Import this backup into Garden?',exact:true});
 await expect(question).toContainText('Never start Zigbee2MQTT or ZHA with this network again');
 await question.getByRole('button',{name:'Import backup',exact:true}).click();
 await expect(importing.getByText('Imported. The radio holds the network and its security state was read back and verified.',{exact:true})).toBeVisible({timeout:90000});
 const imported=await(await fetch(url+'/api/v1/networks/'+network,{headers})).json();
 expect(imported.coordinator_identity).toEqual({coordinator_ieee:'0x00124b0012345678',extended_pan_id:'0xdddddddd00000001',pan_id:0x0a62});
 const devices=(await(await fetch(url+'/api/v1/resources',{headers})).json()).items;
 expect(devices.map((d:{interview:string})=>d.interview)).toEqual(['failed','failed']);
 await importing.getByRole('button',{name:'Start network',exact:true}).click();
 await expect.poll(async()=>(await(await fetch(url+'/api/v1/networks/'+network,{headers})).json()).state,{timeout:60000}).toBe('ready');
 await page.getByRole('button',{name:'Back to networks',exact:true}).click();
 // Stopping saves the snapshot the move restores; the settings then name the EmberZNet radio.
 await card.getByRole('button',{name:'Stop network',exact:true}).click();
 await expect(page.getByText('Network stopped. Coordinator snapshot saved.',{exact:true})).toBeVisible({timeout:60000});
 const current=await(await fetch(url+'/api/v1/configuration',{headers})).json();
 const settings={networks:[{id:network,name:'Garden',coordinator_id:ember,mode:'attach',autostart:false}],coordinators:[{id:zstack,name:'Z-Stack stick',backend:'znp',transport:'tcp:127.0.0.1:19403'},{id:ember,name:'EmberZNet stick',backend:'ember',transport:'tcp:127.0.0.1:19404'}]};
 const saved=await(await fetch(url+'/api/v1/operations',{method:'POST',headers,body:JSON.stringify({request_id:crypto.randomUUID(),admit_before:new Date(Date.now()+30000).toISOString(),target:{kind:'service',id:'daemon'},action:'configuration.networks.set',arguments:{settings},timeout_ms:30000,expected_revision:current.revision})})).json();
 expect((await settled(saved.operation_id)).status).toBe('succeeded');
 // Start finds the EmberZNet radio blank and offers the last backup after a review.
 await card.getByRole('button',{name:'Start network',exact:true}).click();
 const choice=card.getByRole('group',{name:'Radio without a network'});
 await expect(choice).toContainText('The last backup was taken on another radio; review moving the network to this radio before it is restored.',{timeout:60000});
 await choice.getByRole('button',{name:'Restore the last backup',exact:true}).click();
 const recovery=screen.getByRole('region',{name:'Coordinator recovery'});
 await recovery.getByRole('button',{name:'Recover coordinator',exact:true}).click();
 await page.getByRole('alertdialog',{name:'Recover the coordinator of Garden?',exact:true}).getByRole('button',{name:'Recover coordinator',exact:true}).click();
 const move=recovery.getByRole('group',{name:'Move to this radio',exact:true});
 await expect(move).toContainText('The last backup was taken with Z-Stack',{timeout:60000});
 await expect(move).toContainText('The radio attached now runs EmberZNet');
 await expect(move).toContainText("The radio takes the network's coordinator address 0x00124b0012345678");
 // The imported end device, and the device the Z-Stack emulator announces and associates when
 // the network starts.
 await expect(move).toContainText('2 devices that used the coordinator as their parent rejoin by themselves when they next wake up.');
 await expect(move).toContainText('Nothing was written yet.');
 await page.screenshot({path:'test-results/coordinator-move-review.png',fullPage:true});
 await move.getByRole('button',{name:'Move the network to this radio',exact:true}).click();
 await page.getByRole('alertdialog',{name:'Move Garden to this radio?',exact:true}).getByRole('button',{name:'Move the network to this radio',exact:true}).click();
 await expect(recovery.getByText('The network moved onto the EmberZNet radio with its keys, counters and devices.',{exact:true})).toBeVisible({timeout:90000});
 await expect(recovery.getByText("The radio took the network's coordinator address.",{exact:true})).toBeVisible();
 await recovery.getByRole('button',{name:'Start recovered network',exact:true}).click();
 await expect.poll(async()=>(await(await fetch(url+'/api/v1/networks/'+network,{headers})).json()).state,{timeout:60000}).toBe('ready');
 const moved=await(await fetch(url+'/api/v1/networks/'+network,{headers})).json();
 expect(moved.coordinator_identity.coordinator_ieee).toBe('0x00124b0012345678');expect(moved.coordinator_id).toBe(ember);
 await page.setViewportSize({width:390,height:844});expect(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth)).toBe(true);
 expect(errors).toEqual([]);
});
