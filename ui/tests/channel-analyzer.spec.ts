import {test,expect,type Page} from '@playwright/test';
import {spawn,type ChildProcess} from 'node:child_process';
import {mkdtemp,writeFile,rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {randomBytes} from 'node:crypto';
import {stopChildren} from './processes';
// One daemon: a running emulator network, a blank stopped Ember radio, a blank stopped
// Z-Stack radio (scans only while running) and a stopped Ember radio that refuses scans.
const children:ChildProcess[]=[],token=randomBytes(32).toString('hex'),url='http://127.0.0.1:18881';
const living='0c1d2e3f-4a5b-4c6d-8e7f-9a0b1c2d3e41',garden='0c1d2e3f-4a5b-4c6d-8e7f-9a0b1c2d3e42',shed='0c1d2e3f-4a5b-4c6d-8e7f-9a0b1c2d3e43',attic='0c1d2e3f-4a5b-4c6d-8e7f-9a0b1c2d3e44';
let directory='';
test.beforeAll(async()=>{
  test.setTimeout(60000);
  directory=await mkdtemp(join(tmpdir(),'zeesm-channel-analyzer-ui-'));
  await writeFile(join(directory,'token'),token,{mode:0o600});
  const network=(id:string,name:string,backend:string,port:number,autostart:boolean)=>['[[networks]]','id="'+id+'"','name="'+name+'"','backend="'+backend+'"','transport="tcp:127.0.0.1:'+port+'"','mode="attach"','autostart='+autostart];
  await writeFile(join(directory,'config.toml'),[
    'schema_version=1','data_dir='+JSON.stringify(join(directory,'data')),'[backup]','automatic_refresh=false','[device_setup]','enabled=false',
    '[api]','unix_socket=""','listen="127.0.0.1:18881"','token_file='+JSON.stringify(join(directory,'token')),
    '[ui]','enabled=true','assets_dir='+JSON.stringify(resolve('dist')),
    ...network(living,'Living room network','emulator',19191,true),...network(garden,'Garden network','ember',19192,false),
    ...network(shed,'Shed network','znp',19193,false),...network(attic,'Attic network','ember',19194,false)].join('\n'));
  children.push(spawn('../target/debug/zeesm-emulator',['--listen','127.0.0.1:19191','--network-id',living,'--devices','3'],{stdio:'inherit'}));
  children.push(spawn('../target/debug/zeesm-ezsp-emulator',['--listen','127.0.0.1:19192','--no-network'],{stdio:'inherit'}));
  children.push(spawn('../target/debug/zeesm-znp-emulator',['--listen','127.0.0.1:19193','--formation','blank'],{stdio:'inherit'}));
  children.push(spawn('../target/debug/zeesm-ezsp-emulator',['--listen','127.0.0.1:19194','--no-network','--scan-mode','reject'],{stdio:'inherit'}));
  children.push(spawn('../target/debug/zeesm',['serve','--config',join(directory,'config.toml')],{stdio:'inherit'}));
  await expect.poll(async()=>{try{const items=(await(await fetch(url+'/api/v1/networks',{headers:{Authorization:'Bearer '+token}})).json()).items;return items.map((n:any)=>n.state).sort().join()}catch{return ''}},{timeout:30000}).toBe('ready,stopped,stopped,stopped');
});
test.afterAll(async()=>{await stopChildren(children);if(directory)await rm(directory,{recursive:true,force:true})});
async function signIn(page:Page){
  await page.goto(url);await page.getByRole('button',{name:'Sign in with an API credential'}).click();await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
  await page.getByRole('button',{name:'Networks',exact:true}).click();
}

test('the analyzer scans a running network after a warning and advises a channel',async({page})=>{
  test.setTimeout(60000);const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));
  await page.setViewportSize({width:1440,height:1100});await signIn(page);
  await page.getByRole('button',{name:'Channel analyzer',exact:true}).click();
  const view=page.getByRole('region',{name:'Channel analyzer',exact:true});
  await expect(view.getByText('No scan yet. A scan measures radio noise')).toBeVisible();
  await page.screenshot({path:'test-results/channel-analyzer-empty.png',fullPage:true});
  await view.getByRole('button',{name:'Scan channels',exact:true}).click();
  const warning=view.getByRole('alertdialog',{name:'Scan a running Zigbee network?',exact:true});
  await expect(warning).toContainText('its radio leaves channel 15 for about 2 seconds');
  await page.screenshot({path:'test-results/channel-analyzer-warning.png',fullPage:true});
  // Hold the operation status briefly so the scanning state can be seen.
  let held=0;await page.route('**/api/v1/operations/*',async route=>{if(held++<4)await new Promise(r=>setTimeout(r,500));await route.continue()});
  await warning.getByRole('button',{name:'Scan now',exact:true}).click();
  await expect(view.getByRole('status').filter({hasText:'Listening on all 16 channels'})).toBeVisible();
  await page.screenshot({path:'test-results/channel-analyzer-scanning.png',fullPage:true});
  const verdict=view.getByLabel('Recommendation',{exact:true});
  await expect(verdict).toContainText('Best channel: 25',{timeout:15000});
  await expect(verdict).toContainText('sits between the usual Wi-Fi channels');
  await expect(view.getByText('To move this network, use Change channel')).toBeVisible();
  await view.getByText('Channel readings',{exact:true}).click();
  await expect(view.getByRole('row').filter({hasText:/^25/})).toContainText('Quiet');
  await page.waitForTimeout(1200);
  await page.screenshot({path:'test-results/channel-analyzer-result.png',fullPage:true});
  await page.setViewportSize({width:390,height:844});
  expect(await page.evaluate(()=>document.documentElement.scrollWidth<=window.innerWidth)).toBe(true);
  await page.screenshot({path:'test-results/channel-analyzer-mobile.png',fullPage:true});
  // The latest result is shown again after navigation without a new scan.
  await page.setViewportSize({width:1440,height:1100});await page.unroute('**/api/v1/operations/*');
  await page.getByRole('button',{name:'Network list',exact:true}).click();await page.getByRole('button',{name:'Channel analyzer',exact:true}).click();
  await expect(view.getByLabel('Recommendation',{exact:true})).toContainText('Best channel: 25');
  expect(errors).toEqual([]);
});

test('creating a network advises the best channel from a stopped Ember radio',async({page})=>{
  test.setTimeout(60000);const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));
  await page.setViewportSize({width:1440,height:1100});await signIn(page);
  await page.getByRole('article',{name:'Garden network',exact:true}).getByRole('button',{name:'Create network',exact:true}).click();
  const screen=page.getByRole('region',{name:'Network creation',exact:true});const channel=screen.getByRole('combobox',{name:'Zigbee channel',exact:true});
  await expect(channel).toHaveValue('20');
  await screen.getByRole('button',{name:'Advise the best channel',exact:true}).click();
  await expect(screen.getByRole('status').filter({hasText:'Channel 25 selected.'})).toBeVisible({timeout:15000});
  await expect(channel).toHaveValue('25');
  await page.waitForTimeout(1200);
  await page.screenshot({path:'test-results/channel-advice-ready.png',fullPage:true});
  // The advice only fills the field; creation still goes through review on the advised channel.
  await screen.getByRole('button',{name:'Review creation',exact:true}).click();
  const review=page.getByRole('alertdialog',{name:'Create Garden network?',exact:true});
  await expect(review).toContainText('Channel 25');
  await review.getByRole('button',{name:'Create on blank coordinator',exact:true}).click();
  await expect(screen.getByRole('heading',{name:'Network created',exact:true})).toBeVisible({timeout:30000});
  await expect(screen.locator('dd').filter({hasText:/^25$/})).toBeVisible();
  expect(errors).toEqual([]);
});

test('radios that cannot scan now say so, and a refused scan reports the failure',async({page})=>{
  test.setTimeout(60000);const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));
  await page.setViewportSize({width:1440,height:1100});await signIn(page);
  await page.getByRole('article',{name:'Shed network',exact:true}).getByRole('button',{name:'Create network',exact:true}).click();
  const screen=page.getByRole('region',{name:'Network creation',exact:true});
  await expect(screen.getByRole('button',{name:'Advise the best channel',exact:true})).toBeDisabled();
  await expect(screen.getByText('This radio can measure channels only while a network is running on it.')).toBeVisible();
  await page.screenshot({path:'test-results/channel-advice-unavailable.png',fullPage:true});
  await screen.getByRole('button',{name:'Back to networks',exact:true}).click();
  await page.getByRole('button',{name:'Channel analyzer',exact:true}).click();
  const view=page.getByRole('region',{name:'Channel analyzer',exact:true});
  await view.getByRole('combobox',{name:'Radio',exact:true}).selectOption({label:'Attic network · stopped'});
  // A stopped radio scans without the running-network warning.
  await view.getByRole('button',{name:'Scan channels',exact:true}).click();
  await expect(view.getByRole('alertdialog')).toHaveCount(0);
  await expect(view.getByRole('alert')).toContainText('did not complete the energy scan',{timeout:15000});
  await page.screenshot({path:'test-results/channel-analyzer-failure.png',fullPage:true});
  expect(errors).toEqual([]);
});
