import {expect,type Locator,type Page} from '@playwright/test';
import {gateway,operation,type Gateway} from './gateways';

// The screens the accessibility, zoom and screen-reader reviews walk through, and the gateway
// they review: a running emulator network with two devices and a group, and a stopped network on
// a blank Ember radio from the coordinator registry, so the questions about a radio and about a
// network without a Zigbee network can be asked too.
export const LIVING='6c1a8e35-0f7b-4d9c-9e52-4a6b7c8d9ea5',GARDEN='6c1a8e35-0f7b-4d9c-9e52-4a6b7c8d9ea6',GARDEN_RADIO='6c1a8e35-0f7b-4d9c-9e52-4a6b7c8d9ea7';

/** Every view of every section, the device page's views and the setup guide: name, address and
 * an element that shows once the view has loaded. */
export const screens=(device:string):[string,string,string][]=>[
  ['All devices','#/devices','article.device'],['Device overview',`#/devices/${device}`,'h1'],['Device settings',`#/devices/${device}/settings`,'h1'],['Device maintenance',`#/devices/${device}/maintenance`,'h1'],['Device advanced',`#/devices/${device}/advanced`,'h1'],
  ['Batteries','#/devices/batteries','h1'],['Left the network','#/devices/left','h1'],['Interview failed','#/devices/interview-failed','h1'],['Removed devices','#/devices/removed','h1'],
  ['Network list','#/networks','article'],['Coordinators','#/networks/coordinators','article'],['Channel analyzer','#/networks/channels','h1'],['Touchlink','#/networks/touchlink','h1'],['Setup guide','#/networks/setup','.setup-steps'],
  ['Host stack','#/host-stack','section.host-stack'],
  ['Groups','#/groups','article'],['Scenes','#/groups/scenes','form'],['Direct control','#/groups/direct-control','form'],
  ['Device models','#/supported','h1'],['Profiles','#/supported/profiles','h1'],
  ['Runtime','#/diagnostics','h1'],['Live feed','#/diagnostics/live','h1'],['Operations','#/diagnostics/operations','h1'],['Logs','#/diagnostics/logs','h1'],['Traffic','#/diagnostics/traffic','section.traffic'],
  ['Gateway configuration','#/configuration','h1'],['Connectors','#/configuration/connectors','h1'],['User settings','#/settings','h1'],
];

/** Opens a view by its address and waits until it has loaded. */
export async function show(page:Page,hash:string,ready:string){
  await page.evaluate(next=>{location.hash=next},hash);
  await expect(page.locator(ready).first()).toBeVisible({timeout:15000});
  await expect(page.getByRole('status').filter({hasText:/^Loading/})).toHaveCount(0,{timeout:15000});
}

/** Opens each panel of the running network's card in place and runs `check` while it shows. */
export async function panels(page:Page,check:(name:string)=>Promise<void>){
  await show(page,'#/networks','article');
  const card=page.getByRole('article',{name:'Living room network'});
  await card.getByRole('button',{name:'Check network health',exact:true}).click();
  await expect(card.getByRole('heading',{name:'Network health',exact:true})).toBeVisible({timeout:15000});
  await check('network health');
  await card.getByRole('button',{name:'Edit network',exact:true}).click();
  await expect(page.getByRole('region',{name:'Network settings'}).getByLabel('Network name')).toBeVisible({timeout:15000});
  await check('network editor');
  await page.getByRole('button',{name:'Close editor',exact:true}).click();
  await card.getByRole('button',{name:'Backups',exact:true}).click();
  await expect(page.getByRole('region',{name:'Network backups'})).toBeVisible({timeout:15000});
  await check('backups');
  await page.getByRole('button',{name:'Back to networks',exact:true}).click();
  await card.getByRole('button',{name:'View network map',exact:true}).click();
  await expect(page.getByRole('heading',{name:'Network map',exact:true})).toBeVisible({timeout:15000});
  await check('network map');
  await show(page,'#/networks/coordinators','article');
  await page.getByRole('button',{name:'Add coordinator',exact:true}).click();
  await expect(page.getByRole('region',{name:'Coordinator settings'}).getByRole('heading',{name:'Add coordinator',exact:true})).toBeVisible({timeout:15000});
  await check('coordinator editor');
  await page.getByRole('region',{name:'Coordinator settings'}).getByRole('button',{name:'Close editor',exact:true}).click();
}

/** A question the UI asks: its dialog, the control that opened it and whether it is modal. */
export type Question={name:string;dialog:Locator;opener:Locator;modal:boolean};
/** Opens each kind of question the UI asks and runs `check` while it is open; `check` closes it
 * (Escape) without answering. The standard dialog before a dangerous action (ConfirmDialog, the
 * same component for every such action) is opened for a network removal and a device leave; the
 * two questions asked in place are the channel scan of a running network and taking a radio
 * from another network. */
export async function questions(page:Page,device:string,check:(question:Question)=>Promise<void>){
  await show(page,'#/networks','article');
  const garden=page.getByRole('article',{name:'Garden',exact:true});
  await garden.getByRole('button',{name:'Remove network',exact:true}).click();
  const remove=garden.getByRole('group',{name:'Remove Garden',exact:true}).getByRole('button',{name:'Remove network',exact:true});
  await remove.click();
  await check({name:'network removal',dialog:page.getByRole('alertdialog',{name:'Remove Garden?',exact:true}),opener:remove,modal:true});
  await show(page,`#/devices/${device}/maintenance`,'h1');
  const leave=page.getByRole('region',{name:'Device lifecycle'}).getByRole('button',{name:'Ask the device to leave',exact:true});
  await leave.click();
  await check({name:'device leave',dialog:page.getByRole('alertdialog',{name:'Ask Emulated switch to leave the Zigbee network?',exact:true}),opener:leave,modal:true});
  await show(page,'#/networks/channels','h1');
  const scan=page.getByRole('region',{name:'Channel analyzer',exact:true}).getByRole('button',{name:'Scan channels',exact:true});
  await scan.click();
  await check({name:'channel scan of a running network',dialog:page.getByRole('alertdialog',{name:'Scan a running Zigbee network?',exact:true}),opener:scan,modal:false});
  await show(page,'#/networks','article');
  await page.getByRole('button',{name:'Add network',exact:true}).click();
  const picker=page.getByRole('region',{name:'Network settings',exact:true}).getByRole('combobox',{name:'Assigned coordinator',exact:true});
  await picker.selectOption(GARDEN_RADIO);
  await check({name:'radio of another network',dialog:page.getByRole('alertdialog',{name:'Use a radio from another network?',exact:true}),opener:picker,modal:false});
  await page.getByRole('button',{name:'Close editor',exact:true}).click();
}

/** Starts the review gateway on `port` with its radios on `emulator` and `ember`; returns it with
 * the switch device's id. */
export async function reviewGateway(port:number,emulator:number,ember:number):Promise<{g:Gateway;device:string}>{
  const g=await gateway(port,[
    '[[coordinators]]','id="6c1a8e35-0f7b-4d9c-9e52-4a6b7c8d9ea8"','name="Garden stick"',
    '[[coordinators.radios]]',`id="${GARDEN_RADIO}"`,'name="Silicon Labs Ember"','backend="ember"',`transport="tcp:127.0.0.1:${ember}"`,
    '[[networks]]',`id="${LIVING}"`,'name="Living room network"','backend="emulator"',`transport="tcp:127.0.0.1:${emulator}"`,'mode="attach"',
    '[[networks]]',`id="${GARDEN}"`,'name="Garden"',`coordinator_id="${GARDEN_RADIO}"`,'mode="attach"','autostart=false'],
    [['zeesm-emulator',['--listen',`127.0.0.1:${emulator}`,'--network-id',LIVING,'--devices','2']],['zeesm-ezsp-emulator',['--listen',`127.0.0.1:${ember}`,'--no-network']]]);
  let items:{id:string;name:string;components:{id:string;key:string}[]}[]=[];
  await expect.poll(async()=>{items=(await(await fetch(g.url+'/api/v1/resources',{headers:g.headers})).json()).items??[];return items.length},{timeout:30000}).toBe(2);
  const switched=items.find(r=>r.name==='Emulated switch')!;
  // A group so the group cards are reviewed too.
  expect((await operation(g,{kind:'network',id:LIVING},'group.create',{name:'Evening lights',members:[switched.components[0].id]})).status).toBe('succeeded');
  return {g,device:switched.id};
}
