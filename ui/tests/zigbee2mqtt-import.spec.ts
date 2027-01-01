import {test,expect} from '@playwright/test';
import {spawn,type ChildProcess} from 'node:child_process';
import {mkdtemp,mkdir,writeFile,rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {randomBytes} from 'node:crypto';
import {connect} from 'node:net';
import {stopChildren} from './processes';
// A Zigbee2MQTT installation comes over with its data folder on the gateway: the Backups screen
// checks the folder and the blank Z-Stack radio, lists what comes along and what stays behind,
// imports after one question, and the devices have their names, interviews and group.
const children:ChildProcess[]=[],token=randomBytes(32).toString('hex'),url='http://127.0.0.1:18889';
const network='5a8c0e4f-2b36-4d7a-91c5-8e3f6a2b7d10',zstack='6b9d1f50-3c47-4e8b-a2d6-9f407b3c8e21';
let directory='',folder='';
const listening=(port:number)=>new Promise<boolean>(ok=>{const s=connect(port,'127.0.0.1',()=>{s.destroy();ok(true)});s.on('error',()=>ok(false))});
const headers={Authorization:'Bearer '+token,'Content-Type':'application/json'};
const json=async(path:string)=>(await fetch(url+path,{headers})).json();
test.beforeAll(async()=>{
 directory=await mkdtemp(join(tmpdir(),'zeesm-zigbee2mqtt-import-ui-'));await writeFile(join(directory,'token'),token,{mode:0o600});
 const config=['schema_version=1','data_dir='+JSON.stringify(join(directory,'data')),'[backup]','automatic_refresh=false','[device_setup]','enabled=false','[api]','unix_socket=""','listen="127.0.0.1:18889"','token_file='+JSON.stringify(join(directory,'token')),'[ui]','enabled=true','assets_dir='+JSON.stringify(resolve('dist')),
  '[[coordinators]]','id="'+zstack+'"','name="Z-Stack stick"','backend="znp"','transport="tcp:127.0.0.1:19409"',
  '[[networks]]','id="'+network+'"','name="Cottage"','coordinator_id="'+zstack+'"','mode="attach"','autostart=false'].join('\n');
 await writeFile(join(directory,'config.toml'),config);
 // Zigbee2MQTT's data folder: its configuration with the key in secret.yaml and the names in
 // devices.yaml, zigbee-herdsman's database and the coordinator backup.
 folder=join(directory,'zigbee2mqtt');await mkdir(folder);
 const key=[...randomBytes(16)];
 await writeFile(join(folder,'configuration.yaml'),['version: 4','homeassistant:','  enabled: true','mqtt:','  base_topic: zigbee2mqtt','  server: mqtt://localhost:1883','serial:','  adapter: zstack','advanced:','  pan_id: 6754','  ext_pan_id: [221, 221, 221, 221, 0, 0, 0, 1]','  channel: 15',"  network_key: '!secret network_key'",'devices: devices.yaml','groups:',"  '1':",'    friendly_name: Living room',''].join('\n'));
 await writeFile(join(folder,'secret.yaml'),'network_key: ['+key.join(', ')+']\n');
 await writeFile(join(folder,'devices.yaml'),["'0x00158d0001020304':",'  friendly_name: Kitchen climate',"'0x00158d0001020305':",'  friendly_name: Table lamp',''].join('\n'));
 const ep=(id:number,input:number[],output:number[],reporting:object[]=[],clusters:object={})=>({profId:260,epId:id,devId:id===1?269:0,inClusterList:input,outClusterList:output,clusters,binds:[],configuredReportings:reporting,meta:{}});
 const lines=[
  {id:1,type:'Coordinator',ieeeAddr:'0x00124b0012345678',nwkAddr:0,manufId:0,epList:[1],endpoints:{'1':ep(1,[],[])},interviewCompleted:true,interviewState:'SUCCESSFUL',meta:{}},
  {id:2,type:'EndDevice',ieeeAddr:'0x00158d0001020304',nwkAddr:31,manufId:4447,manufName:'LUMI',powerSource:'Battery',modelId:'lumi.weather',epList:[1],endpoints:{'1':ep(1,[0,3,65535,1026,1027,1029],[0,4,65535],[{cluster:1026,attrId:0,minRepIntval:10,maxRepIntval:3600,repChange:100}])},appVersion:3,dateCode:'20191205',swBuildId:'3000-0001',interviewCompleted:true,interviewState:'SUCCESSFUL',meta:{}},
  {id:3,type:'Router',ieeeAddr:'0x00158d0001020305',nwkAddr:35371,manufId:4476,manufName:'IKEA of Sweden',powerSource:'Mains (single phase)',modelId:'TRADFRI bulb E27 CWS 806lm',epList:[1,242],endpoints:{'1':ep(1,[0,3,4,5,6,8,768,4096,64636],[5,25,32,4096],[{cluster:6,attrId:0,minRepIntval:0,maxRepIntval:3600,repChange:0}],{lightingColorCtrl:{attributes:{colorCapabilities:31,colorTempPhysicalMin:250,colorTempPhysicalMax:454}}}),'242':ep(242,[],[33])},appVersion:1,dateCode:'20220620',swBuildId:'1.0.012',interviewCompleted:true,interviewState:'SUCCESSFUL',meta:{}},
  {id:4,type:'Router',ieeeAddr:'0x00158d00010203aa',nwkAddr:4661,manufId:4107,endpoints:{},interviewCompleted:false,interviewState:'FAILED',meta:{}},
  {id:5,type:'Group',groupID:1,members:[{deviceIeeeAddr:'0x00158d0001020305',endpointID:1}],meta:{}},
 ];
 await writeFile(join(folder,'database.db'),lines.map(l=>JSON.stringify(l)).join('\n'));
 const hex=(n:number)=>randomBytes(n).toString('hex');
 const backup={metadata:{format:'zigpy/open-coordinator-backup',version:1,source:'zigbee-herdsman@6.1.0',internal:{date:new Date(Date.now()-600000).toISOString(),znpVersion:2}},
  stack_specific:{zstack:{tclk_seed:hex(16)}},coordinator_ieee:'00124b0012345678',pan_id:'1a62',extended_pan_id:'dddddddd00000001',nwk_update_id:0,security_level:5,channel:15,channel_mask:[15],
  network_key:{key:Buffer.from(key).toString('hex'),sequence_number:0,frame_counter:10000},
  devices:[{nwk_address:'1f',ieee_address:'00158d0001020304',is_child:true,link_key:{key:hex(16),rx_counter:3,tx_counter:12000}},{nwk_address:'8a2b',ieee_address:'00158d0001020305',is_child:false}]};
 await writeFile(join(folder,'coordinator_backup.json'),JSON.stringify(backup,null,2));
 children.push(spawn('../target/debug/zeesm-znp-emulator',['--listen','127.0.0.1:19409','--formation','blank'],{stdio:'inherit'}));
 await expect.poll(()=>listening(19409)).toBe(true);
 children.push(spawn('../target/debug/zeesm',['serve','--config',join(directory,'config.toml')],{stdio:'inherit'}));
 await expect.poll(async()=>{try{return(await json('/api/v1/networks/'+network)).state}catch{return ''}}).toBe('stopped');
});
test.afterAll(async()=>{await stopChildren(children);if(directory)await rm(directory,{recursive:true,force:true})});
test('a Zigbee2MQTT data folder is checked and imported with its names, interviews and group',async({page})=>{
 test.setTimeout(180000);
 const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));await page.setViewportSize({width:1440,height:1400});
 await page.goto(url);await page.getByRole('button',{name:'Sign in with an API credential'}).click();await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
 await page.getByRole('button',{name:'Networks',exact:true}).click();
 await page.getByRole('article',{name:'Cottage'}).getByRole('button',{name:'Backups',exact:true}).click();
 const importing=page.getByRole('region',{name:'Network backups'}).getByRole('region',{name:'Import from Zigbee2MQTT or ZHA'});
 const field=importing.getByLabel('Zigbee2MQTT data folder on this gateway');
 // A folder that holds no data directory is refused in plain words; nothing changes.
 await field.fill(join(directory,'missing'));
 await importing.getByRole('button',{name:'Check folder',exact:true}).click();
 await expect(importing.getByRole('alert')).toContainText('does not exist',{timeout:30000});
 await field.fill(folder);
 await importing.getByRole('button',{name:'Check folder',exact:true}).click();
 const check=importing.getByRole('group',{name:'Backup check'});
 await expect(check).toContainText('zigbee-herdsman@6.1.0',{timeout:60000});
 await expect(check).toContainText('Channel 15, PAN ID 0x1a62');
 const z2m=check.getByRole('group',{name:'From Zigbee2MQTT'});
 await expect(z2m).toContainText('configuration.yaml, secret.yaml, devices.yaml, database.db, coordinator_backup.json');
 await expect(z2m).toContainText('2 of 3');
 await expect(z2m).toContainText('2 device names');
 await expect(z2m).toContainText('1 group · 1 member');
 await expect(z2m).toContainText('2 reporting configurations');
 await expect(z2m).toContainText('1 device has no completed interview in Zigbee2MQTT and is interviewed again.');
 await expect(z2m).toContainText('Zigbee2MQTT published under the MQTT topic zigbee2mqtt.');
 await expect(check).toContainText('This radio has no network. The backup is written onto it.');
 await expect(check).toContainText('Devices that Zigbee2MQTT interviewed work at once with their names.');
 expect((await json('/api/v1/resources')).items).toEqual([]);
 await check.getByLabel('Zigbee2MQTT or ZHA no longer runs this network, and will not run it again').check();
 await check.getByRole('button',{name:'Import backup',exact:true}).click();
 const question=page.getByRole('alertdialog',{name:'Import this backup into Cottage?',exact:true});
 await question.getByRole('button',{name:'Import backup',exact:true}).click();
 await expect(importing.getByText('Imported. The radio holds the network and its security state was read back and verified.',{exact:true})).toBeVisible({timeout:90000});
 const devices=(await json('/api/v1/resources')).items as {name:string;interview:string;external_ids:{ieee:string}}[];
 expect(devices.map(d=>[d.external_ids.ieee,d.name,d.interview]).sort()).toEqual([
  ['0x00158d0001020304','Kitchen climate','complete'],['0x00158d0001020305','Table lamp','complete'],['0x00158d00010203aa','Unidentified Zigbee device','failed']]);
 const groups=(await json('/api/v1/groups')).items as {name:string;zigbee_group_id:number;members:string[]}[];
 expect(groups.map(g=>[g.name,g.zigbee_group_id,g.members.length])).toEqual([['Living room',1,1]]);
 // The device list shows the imported names.
 await page.getByRole('button',{name:'Devices',exact:true}).click();
 await expect(page.getByText('Table lamp',{exact:true}).first()).toBeVisible();
 await page.setViewportSize({width:390,height:844});expect(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth)).toBe(true);
 expect(errors).toEqual([]);
});
