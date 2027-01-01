import {test,expect} from '@playwright/test';
import {spawn,type ChildProcess} from 'node:child_process';
import {mkdtemp,writeFile,rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {randomBytes} from 'node:crypto';
import {stopChildren} from './processes';
const children:ChildProcess[]=[],token=randomBytes(32).toString('hex'),url='http://127.0.0.1:18852';
let directory='',attributes='';
test.beforeAll(async()=>{
  directory=await mkdtemp(join(tmpdir(),'zeesm-tuya-ui-'));attributes=join(directory,'attributes.json');
  await writeFile(join(directory,'token'),token,{mode:0o600});await writeFile(attributes,'[]');
  await writeFile(join(directory,'config.toml'),[
    'schema_version=1','data_dir='+JSON.stringify(join(directory,'data')),
    '[api]','unix_socket=""','listen="127.0.0.1:18852"','token_file='+JSON.stringify(join(directory,'token')),
    '[ui]','enabled=true','assets_dir='+JSON.stringify(resolve('dist')),
    '[[networks]]','id="fdc49662-98a4-47ed-a3ed-8dbd045c3e2d"','name="Living room network"','backend="emulator"','transport="tcp:127.0.0.1:19152"','mode="attach"'
  ].join('\n'));
  // An imported three-gang Tuya dimmer (TS0601_dimmer_3).
  children.push(spawn('../target/debug/zeesm-emulator',['--listen','127.0.0.1:19152','--devices','1','--tuya','_TZE204_1v1dxkck','--attribute-file',attributes],{stdio:'inherit'}));
  children.push(spawn('../target/debug/zeesm',['serve','--config',join(directory,'config.toml')],{stdio:'inherit'}));
  await expect.poll(async()=>{try{return (await(await fetch(url+'/api/v1/resources',{headers:{Authorization:'Bearer '+token}})).json()).items?.length}catch{return 0}},{timeout:20000}).toBe(1);
});
test.afterAll(async()=>{await stopChildren(children);if(directory)await rm(directory,{recursive:true,force:true})});

test('an imported Tuya device shows datapoints and writes them from device details',async({page})=>{
  test.setTimeout(60000);
  const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));
  await page.setViewportSize({width:1440,height:1050});
  await page.goto(url);await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
  const resource=(await(await fetch(url+'/api/v1/resources',{headers:{Authorization:'Bearer '+token}})).json()).items[0];
  expect(resource.profile_id).toBe('tuya.tuya_ts0601_dimmer_3');
  const name=resource.name;
  await page.getByRole('button',{name,exact:true}).first().click();
  const controls=page.getByRole('group',{name:`Tuya TS0601_dimmer_3 controls for ${name}`});
  await expect(controls).toBeVisible();
  await expect(page.getByLabel(`state_l1 reading for ${name}`,{exact:true})).toContainText('Waiting for a report');
  await writeFile(attributes,JSON.stringify([
    {endpoint:1,cluster:0xef00,attribute:1,value:true},{endpoint:1,cluster:0xef00,attribute:2,value:500},{endpoint:1,cluster:0xef00,attribute:21,value:1}
  ]));
  await expect(page.getByLabel(`state_l1 reading for ${name}`,{exact:true})).toContainText('ON');
  await expect(page.getByLabel(`brightness_l1 reading for ${name}`,{exact:true})).toContainText('127');
  await expect(page.getByLabel(`backlight_mode reading for ${name}`,{exact:true})).toContainText('normal');
  // An ON/OFF datapoint is a switch that shows the reported state and sends at once.
  const stateL1=controls.getByRole('switch',{name:`state l1 for ${name}`,exact:true});
  await expect(stateL1).toBeChecked();
  await expect(controls.getByRole('button',{name:`Set state l1 for ${name}`,exact:true})).toHaveCount(0);
  await stateL1.uncheck();
  await expect(page.getByLabel(`state_l1 reading for ${name}`,{exact:true})).toContainText('OFF');
  await expect(stateL1).not.toBeChecked();
  await expect(controls.getByText('Waiting for the device to confirm.')).toHaveCount(0);
  await controls.getByLabel(`brightness l1 for ${name}`,{exact:true}).fill('200');
  await controls.getByRole('button',{name:`Set brightness l1 for ${name}`,exact:true}).click();
  // 0–254 maps onto the device's 0–1000 and back, rounded to an integer each way as upstream's
  // mapNumberRange: 200 is written as 787, which reads back as 199.9 and shows as 200.
  await expect(page.getByLabel(`brightness_l1 reading for ${name}`,{exact:true})).toHaveText('brightness l1: 200');
  await page.screenshot({path:'test-results/tuya-ready.png',fullPage:true});
  await page.setViewportSize({width:390,height:844});
  expect(await page.evaluate(()=>document.documentElement.scrollWidth<=window.innerWidth)).toBe(true);
  await page.screenshot({path:'test-results/tuya-mobile.png',fullPage:true});
  expect(errors).toEqual([]);
});
