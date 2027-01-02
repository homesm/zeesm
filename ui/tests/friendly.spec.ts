import {test,expect} from '@playwright/test';
import {spawn,type ChildProcess} from 'node:child_process';
import {mkdtemp,writeFile,rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {randomBytes} from 'node:crypto';
import {stopChildren} from './processes';
const children:ChildProcess[]=[],token=randomBytes(32).toString('hex'),url='http://127.0.0.1:18851';
let directory='',attributes='';
test.beforeAll(async()=>{
  directory=await mkdtemp(join(tmpdir(),'zeesm-friendly-ui-'));attributes=join(directory,'attributes.json');
  await writeFile(join(directory,'token'),token,{mode:0o600});await writeFile(attributes,'[]');
  await writeFile(join(directory,'config.toml'),[
    'schema_version=1','data_dir='+JSON.stringify(join(directory,'data')),
    '[api]','unix_socket=""','listen="127.0.0.1:18851"','token_file='+JSON.stringify(join(directory,'token')),
    '[ui]','enabled=true','assets_dir='+JSON.stringify(resolve('dist')),
    '[[networks]]','id="fdc49662-98a4-47ed-a3ed-8dbd045c3e2d"','name="Living room network"','backend="emulator"','transport="tcp:127.0.0.1:19151"','mode="attach"'
  ].join('\n'));
  children.push(spawn('../target/debug/zeesm-emulator',['--listen','127.0.0.1:19151','--devices','1','--extra-clusters','0500,0101,0102,0201,040d','--attribute-file',attributes],{stdio:'inherit'}));
  children.push(spawn('../target/debug/zeesm',['serve','--config',join(directory,'config.toml')],{stdio:'inherit'}));
  await expect.poll(async()=>{try{return (await(await fetch(url+'/api/v1/resources',{headers:{Authorization:'Bearer '+token}})).json()).items?.length}catch{return 0}},{timeout:20000}).toBe(1);
});
test.afterAll(async()=>{await stopChildren(children);if(directory)await rm(directory,{recursive:true,force:true})});

test('friendly standard capabilities show readings and send commands from device details',async({page})=>{
  test.setTimeout(60000);
  const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));
  let rejectMode=true;
  await page.route('**/api/v1/operations',async route=>{
    const body=route.request().method()==='POST'?route.request().postDataJSON():null;
    if(body?.action==='thermostat.mode.set'&&rejectMode){rejectMode=false;return route.fulfill({status:422,contentType:'application/json',body:JSON.stringify({code:'invalid_argument',message:'The thermostat refused this mode.'})});}
    await route.continue();
  });
  await page.setViewportSize({width:1440,height:1050});
  await page.goto(url);await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
  const name=(await(await fetch(url+'/api/v1/resources',{headers:{Authorization:'Bearer '+token}})).json()).items[0].name;
  await page.getByRole('button',{name,exact:true}).first().click();
  // Automatic setup enrolls the security sensor; other readings wait for reports.
  await expect(page.getByLabel(`enrolled reading for ${name}`,{exact:true})).toContainText('enrolled',{timeout:20000});
  await expect(page.getByLabel(`co2 reading for ${name}`,{exact:true})).toContainText('Waiting for a report');
  await page.screenshot({path:'test-results/friendly-waiting.png',fullPage:true});
  await writeFile(attributes,JSON.stringify([
    {endpoint:1,cluster:0x0500,attribute:1,value:0x15},{endpoint:1,cluster:0x0500,attribute:2,value:0b101},
    {endpoint:1,cluster:0x040d,attribute:0,value:0.000412},{endpoint:1,cluster:0x0201,attribute:0,value:2034}
  ]));
  await expect(page.getByLabel(`zone_type reading for ${name}`,{exact:true})).toContainText('contact');
  await expect(page.getByLabel(`alarm reading for ${name}`,{exact:true})).toContainText('Yes');
  await expect(page.getByLabel(`tamper reading for ${name}`,{exact:true})).toContainText('Yes');
  await expect(page.getByLabel(`co2 reading for ${name}`,{exact:true})).toContainText('412 ppm');
  await expect(page.getByLabel(`local_temperature reading for ${name}`,{exact:true})).toContainText('20.34 °C');
  const cover=page.getByRole('group',{name:`Window covering controls for ${name}`});
  await cover.getByRole('button',{name:`Open the covering for ${name}`,exact:true}).click();
  await expect(page.getByLabel(`position reading for ${name}`,{exact:true})).toContainText('100 %');
  await cover.getByLabel(`Position for ${name}`,{exact:true}).fill('70');await cover.getByRole('button',{name:`Set position for ${name}`}).click();
  await expect(page.getByLabel(`position reading for ${name}`,{exact:true})).toContainText('70 %');
  const lock=page.getByRole('group',{name:`Door lock controls for ${name}`});
  await lock.getByRole('button',{name:`Lock the door for ${name}`,exact:true}).click();
  await expect(page.getByLabel(`lock_state reading for ${name}`,{exact:true})).toContainText('Lock: locked');
  const thermostat=page.getByRole('group',{name:`Thermostat controls for ${name}`});
  await thermostat.getByLabel(`Heating setpoint for ${name}`,{exact:true}).fill('21.5');await thermostat.getByRole('button',{name:`Set heating setpoint for ${name}`}).click();
  await expect(page.getByLabel(`heating_setpoint reading for ${name}`,{exact:true})).toContainText('21.5 °C');
  await thermostat.getByLabel(`Mode for ${name}`,{exact:true}).selectOption('heat');await thermostat.getByRole('button',{name:`Set mode for ${name}`}).click();
  await expect(page.getByRole('alert')).toContainText('refused this mode');
  await page.screenshot({path:'test-results/friendly-failure.png',fullPage:true});
  await thermostat.getByRole('button',{name:`Set mode for ${name}`}).click();
  await expect(page.getByLabel(`system_mode reading for ${name}`,{exact:true})).toContainText('Mode: heat');
  await page.screenshot({path:'test-results/friendly-ready.png',fullPage:true});
  await page.setViewportSize({width:390,height:844});
  expect(await page.evaluate(()=>document.documentElement.scrollWidth<=window.innerWidth)).toBe(true);
  await page.screenshot({path:'test-results/friendly-mobile.png',fullPage:true});
  expect(errors).toEqual([]);
});
