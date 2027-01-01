import {test,expect} from '@playwright/test';
import {writeFile} from 'node:fs/promises';
import {join} from 'node:path';
import {gateway,close,signIn} from './gateways';

// A stored (uncompressed) ZIP archive of named files, as people zip Home Assistant's .storage
// folder; CRC-32 as the ZIP format defines it (PKWARE APPNOTE 4.4.7).
function crc32(bytes:Buffer){let c=~0;for(const b of bytes){c^=b;for(let k=0;k<8;k++)c=(c>>>1)^(0xedb88320&-(c&1))}return ~c>>>0}
function zip(files:[string,unknown][]){
  const parts:Buffer[]=[],directory:Buffer[]=[];let offset=0;
  for(const [name,value] of files){
    const data=Buffer.from(JSON.stringify(value)),file=Buffer.from(name),common=Buffer.alloc(26);
    common.writeUInt16LE(20,0);common.writeUInt32LE(crc32(data),10);common.writeUInt32LE(data.length,14);common.writeUInt32LE(data.length,18);common.writeUInt16LE(file.length,22);
    const local=Buffer.concat([Buffer.from([0x50,0x4b,0x03,0x04]),common,file,data]);
    // Comment length, first disk, internal and external attributes, then the local header's offset.
    const central=Buffer.alloc(14);central.writeUInt32LE(offset,10);
    directory.push(Buffer.concat([Buffer.from([0x50,0x4b,0x01,0x02,20,0]),common,central,file]));
    parts.push(local);offset+=local.length;
  }
  const listing=Buffer.concat(directory),end=Buffer.alloc(22);
  end.writeUInt32LE(0x06054b50,0);end.writeUInt16LE(files.length,8);end.writeUInt16LE(files.length,10);end.writeUInt32LE(listing.length,12);end.writeUInt32LE(offset,16);
  return Buffer.concat([...parts,listing,end]);
}
const network='3f1e2d4c-5b6a-4789-8a1b-2c3d4e5f6a7b';
// What Home Assistant's registries say about the emulator's two devices after ZHA ran them,
// with a third ZHA device that is not in this network.
const registries=():[string,unknown][]=>[
  ['.storage/core.device_registry',{version:1,minor_version:10,key:'core.device_registry',data:{devices:[
    {id:'d1',identifiers:[['zha','00:12:4b:00:00:00:00:01']],name:'zeesm emulator',name_by_user:'Hall plug',area_id:'hall'},
    {id:'d2',identifiers:[['zha','00:12:4b:00:00:00:00:02']],name:'zeesm emulator',name_by_user:null,area_id:'attic'},
    {id:'d3',identifiers:[['zha','00:12:4b:00:00:00:00:09']],name:'Gone',name_by_user:'Gone',area_id:null}],deleted_devices:[]}}],
  ['.storage/core.entity_registry',{version:1,minor_version:23,key:'core.entity_registry',data:{entities:[
    {entity_id:'switch.hall_plug',platform:'zha',unique_id:'00:12:4b:00:00:00:00:01-1-6',device_id:'d1',aliases:['entrance']},
    {entity_id:'sensor.attic_temperature',platform:'zha',unique_id:'00:12:4b:00:00:00:00:02-1-1026',device_id:'d2',aliases:[]},
    {entity_id:'device_tracker.attic',platform:'zha',unique_id:'00:12:4b:00:00:00:00:02-1',device_id:'d2',aliases:[]}],deleted_entities:[]}}],
  ['.storage/core.area_registry',{version:1,minor_version:9,key:'core.area_registry',data:{areas:[{id:'hall',name:'Hall'}]}}],
];

test('Home Assistant records from ZHA are checked, then name devices and keep entity IDs',async({page})=>{
  test.setTimeout(120000);
  const g=await gateway(18903,['[[networks]]','id="'+network+'"','name="Living room"','backend="emulator"','transport="tcp:127.0.0.1:19303"','mode="attach"'],
    [['zeesm-emulator',['--listen','127.0.0.1:19303','--network-id',network]]]);
  try{
    await expect.poll(async()=>(await(await fetch(g.url+'/api/v1/resources',{headers:g.headers})).json()).items?.length,{timeout:30000}).toBe(2);
    const archive=join(g.dir,'ha-storage.zip');await writeFile(archive,zip(registries()));
    await signIn(page,g);
    await page.getByRole('button',{name:'Networks',exact:true}).click();await page.getByRole('button',{name:'Backups',exact:true}).click();
    const section=page.getByRole('region',{name:'Keep Home Assistant entities from ZHA'});
    await section.getByLabel('Archive of Home Assistant\'s .storage folder').setInputFiles(archive);
    const records=section.getByRole('group',{name:'Home Assistant records'});
    await expect(records.getByText('2 of 3',{exact:true})).toBeVisible();
    await expect(records.getByText('1 device takes its Home Assistant name',{exact:true})).toBeVisible();
    await expect(records.getByText('1 device keeps its area',{exact:true})).toBeVisible();
    await expect(records.getByText('2 entity IDs',{exact:true})).toBeVisible();
    await expect(records.getByText('1 ZHA device is not in this network.',{exact:true})).toBeVisible();
    await expect(records.getByText('1 entity has no counterpart that this gateway publishes.',{exact:true})).toBeVisible();
    await expect(records.getByText('1 device is in an area the records do not name. Include core.area_registry to keep it.',{exact:true})).toBeVisible();
    await expect(records.getByText(/^1 entity has voice assistant aliases/)).toBeVisible();
    // The check changed nothing.
    const names=async()=>(await(await fetch(g.url+'/api/v1/resources',{headers:g.headers})).json()).items.map((r:{name:string})=>r.name).sort();
    expect(await names()).toEqual(['Emulated switch','Emulated temperature']);
    await page.screenshot({path:'test-results/home-assistant-records-check.png',fullPage:true});
    await records.getByRole('button',{name:'Import Home Assistant records',exact:true}).click();
    await expect(section.getByRole('status')).toHaveText('Imported. The MQTT connector publishes the devices again with these entity IDs and areas.');
    expect(await names()).toEqual(['Emulated temperature','Hall plug']);
    // A folder that is not Home Assistant's is refused with the reason.
    await section.getByLabel('Home Assistant .storage folder on this gateway').fill(g.dir);
    await section.getByRole('button',{name:'Check folder',exact:true}).click();
    await expect(section.getByRole('alert')).toContainText('the folder holds no core.entity_registry');
    await page.setViewportSize({width:390,height:844});expect(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth)).toBe(true);
  }finally{await close(g)}
});
