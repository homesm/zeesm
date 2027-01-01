import {test,expect} from '@playwright/test';
import {spawn,type ChildProcess} from 'node:child_process';
import {mkdtemp,writeFile,rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {randomBytes} from 'node:crypto';
import {stopChildren} from './processes';
const children:ChildProcess[]=[],token=randomBytes(32).toString('hex'),url='http://127.0.0.1:18840';
const first='fdc49662-98a4-47ed-a3ed-8dbd045c3e2d',second='6d0d3c0e-62b5-4b7e-9b0d-6c1f6f0a2e51';
const headers={Authorization:'Bearer '+token,'Content-Type':'application/json'};
let directory='';
async function get(path:string){return (await fetch(url+'/api/v1/'+path,{headers})).json()}
async function lifecycle(network:string,action:string){
  const current=await get('networks/'+network);
  const receipt=await(await fetch(url+'/api/v1/operations',{method:'POST',headers,body:JSON.stringify({request_id:crypto.randomUUID(),admit_before:new Date(Date.now()+30000).toISOString(),target:{kind:'network',id:network},action,arguments:{},expected_revision:current.revision,timeout_ms:30000})})).json();
  await expect.poll(async()=>(await get('operations/'+receipt.operation_id)).status,{timeout:45000}).toBe('succeeded');
}
test.beforeAll(async()=>{
  directory=await mkdtemp(join(tmpdir(),'zeesm-saved-ui-'));
  await writeFile(join(directory,'token'),token,{mode:0o600});
  const config=[
    'schema_version=1','data_dir='+JSON.stringify(join(directory,'data')),
    '[api]','unix_socket=""','listen="127.0.0.1:18840"','token_file='+JSON.stringify(join(directory,'token')),
    '[ui]','enabled=true','assets_dir='+JSON.stringify(resolve('dist')),
    '[[networks]]','id="'+first+'"','name="Living room network"','backend="emulator"','transport="tcp:127.0.0.1:19140"','mode="attach"',
    '[[networks]]','id="'+second+'"','name="Workshop network"','backend="emulator"','transport="tcp:127.0.0.1:19141"','mode="attach"','autostart=false'
  ].join('\n');
  await writeFile(join(directory,'config.toml'),config);
  children.push(spawn('../target/debug/zeesm-emulator',['--listen','127.0.0.1:19140','--network-id',first,'--devices','4'],{stdio:'inherit'}));
  children.push(spawn('../target/debug/zeesm-emulator',['--listen','127.0.0.1:19141','--network-id',second,'--devices','3'],{stdio:'inherit'}));
  // Saved after five idle seconds instead of five minutes: long enough to see a loaded card.
  children.push(spawn('../target/debug/zeesm',['serve','--config',join(directory,'config.toml')],{stdio:'inherit',env:{...process.env,ZEESM_TEST_SAVE_AFTER_SECONDS:'5'}}));
  await expect.poll(async()=>{try{return (await get('resources')).items?.length}catch{return 0}},{timeout:30000}).toBe(4);
  // The workshop network runs once so its devices are known, then stops and is saved.
  await lifecycle(second,'network.start');
  await expect.poll(async()=>(await get('resources')).items.length,{timeout:30000}).toBe(7);
  await lifecycle(second,'network.stop');
  await expect.poll(async()=>(await get('networks/'+second)).saved,{timeout:30000}).toBe(true);
});
test.afterAll(async()=>{await stopChildren(children);if(directory)await rm(directory,{recursive:true,force:true})});
test('a network stored on disk is listed like any other, with its devices, and opens without a separate load step',async({page})=>{
  test.setTimeout(150000);
  const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));
  await page.setViewportSize({width:1440,height:1050});
  await page.goto(url);await page.getByRole('button',{name:'Sign in with an API credential'}).click();await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
  // Every device is listed, also those of the network stored on disk; a switch per network filters them.
  await expect(page.getByText('7 devices',{exact:true})).toBeVisible();
  const networks=page.getByRole('group',{name:'Show devices of'});
  await expect(networks.getByRole('button')).toHaveCount(3);
  await networks.getByRole('button',{name:/Workshop network/}).click();
  await expect(page.getByText('3 devices',{exact:true})).toBeVisible();
  await expect(page.locator('article.device').first()).toContainText('Workshop network is stopped. Open the device to see its last values.');
  await page.screenshot({path:'test-results/saved-networks-devices.png',fullPage:true});
  // Opening one of its devices shows the stored record without loading the network; the
  // address names the device, so a reload stays on it.
  await page.locator('article.device').first().getByRole('button',{name:/^Details and settings for /}).click();
  await expect(page.getByRole('button',{name:'← All devices',exact:true})).toBeVisible({timeout:30000});
  await expect(page.getByRole('region',{name:'Network stopped'})).toContainText('Workshop network is stopped and kept on disk.');
  await expect(page).toHaveURL(/#\/devices\/[0-9a-f-]{36}$/);
  await page.reload();
  await expect(page.getByRole('region',{name:'Network stopped'})).toBeVisible({timeout:30000});
  expect((await get('networks/'+second)).saved).toBe(true);
  // Live values load the network only when asked for; nothing reports that as a step.
  await page.getByRole('button',{name:'Load network for live values and tools',exact:true}).click();
  await expect(page.getByText('network.load',{exact:false})).toHaveCount(0);
  await expect.poll(async()=>(await get('networks/'+second)).saved??false,{timeout:30000}).toBe(false);
  await expect(page.getByRole('region',{name:'Signal and last contact'})).toBeVisible({timeout:30000});
  // A device page's address carries no list filter, so the reload above showed all networks: choose it again.
  await page.getByRole('button',{name:'← All devices',exact:true}).click();
  await networks.getByRole('button',{name:/Workshop network/}).click();
  await expect(page.getByText('3 devices',{exact:true})).toBeVisible();
  // Stored on disk again, it stays an ordinary card; its settings open directly.
  await expect.poll(async()=>(await get('networks/'+second)).saved,{timeout:60000}).toBe(true);
  await page.getByRole('button',{name:'Networks',exact:true}).click();
  await expect(page.getByRole('region',{name:'Saved networks'})).toHaveCount(0);
  await expect(page.getByRole('button',{name:'Load to change settings'})).toHaveCount(0);
  const card=page.getByRole('article',{name:'Workshop network'});
  await expect(card.locator('.badge').first()).toHaveText('Stopped');
  await page.screenshot({path:'test-results/saved-networks-list.png',fullPage:true});
  await card.getByRole('button',{name:'Edit network',exact:true}).click();
  await expect(page.getByRole('button',{name:'Close editor'})).toBeVisible({timeout:30000});
  await expect.poll(async()=>(await get('networks/'+second)).saved??false,{timeout:30000}).toBe(false);
  await page.getByRole('button',{name:'Close editor'}).click();
  // Starting it brings it up with the same devices.
  await card.getByRole('button',{name:'Start network',exact:true}).click();
  await expect(card.locator('.badge').first()).toHaveText('Running',{timeout:30000});
  await page.getByRole('button',{name:'Devices',exact:true}).click();
  // The device list keeps the network chosen before; all networks list every device again.
  await expect(networks.getByRole('button',{name:/Workshop network/})).toHaveAttribute('aria-pressed','true');
  await networks.getByRole('button',{name:/^All networks/}).click();
  await expect(page.getByText('7 devices',{exact:true})).toBeVisible();
  expect(errors).toEqual([]);
});
