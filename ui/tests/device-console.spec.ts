import {test,expect,type Page} from '@playwright/test';
import {spawn,type ChildProcess} from 'node:child_process';
import {mkdtemp,writeFile,rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {randomBytes} from 'node:crypto';
import {stopChildren} from './processes';
// The first emulated device gets Identify and Thermostat clusters next to its profiled
// switch; it lacks the thermostat's local temperature calibration attribute (0x0010).
const children:ChildProcess[]=[],token=randomBytes(32).toString('hex'),viewer=randomBytes(32).toString('hex'),url='http://127.0.0.1:18917';
let directory='';
test.beforeAll(async()=>{
  directory=await mkdtemp(join(tmpdir(),'zeesm-console-ui-'));
  await writeFile(join(directory,'token'),token,{mode:0o600});await writeFile(join(directory,'viewer-token'),viewer,{mode:0o600});
  await writeFile(join(directory,'config.toml'),[
    'schema_version=1','data_dir='+JSON.stringify(join(directory,'data')),
    '[device_setup]','enabled=false',
    '[api]','unix_socket=""','listen="127.0.0.1:18917"','token_file='+JSON.stringify(join(directory,'token')),
    '[ui]','enabled=true','assets_dir='+JSON.stringify(resolve('dist')),
    '[[networks]]','id="fdc49662-98a4-47ed-a3ed-8dbd045c3e2d"','name="Living room network"','backend="emulator"','transport="tcp:127.0.0.1:19217"','mode="attach"',
    '[[api.credentials]]','principal="viewer"','token_file='+JSON.stringify(join(directory,'viewer-token')),'scopes=["read"]'
  ].join('\n'));
  children.push(spawn('../target/debug/zeesm-emulator',['--listen','127.0.0.1:19217','--devices','2','--extra-clusters','0003,0201','--unsupported-attributes','0201:0010'],{stdio:'inherit'}));
  children.push(spawn('../target/debug/zeesm',['serve','--config',join(directory,'config.toml')],{stdio:'inherit'}));
  await expect.poll(async()=>{try{return (await(await fetch(url+'/api/v1/resources',{headers:{Authorization:'Bearer '+token}})).json()).items?.length}catch{return 0}},{timeout:20000}).toBe(2);
});
test.afterAll(async()=>{await stopChildren(children);if(directory)await rm(directory,{recursive:true,force:true})});

async function signIn(page:Page,credential:string){
  await page.goto(url);await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential',{exact:true}).fill(credential);await page.getByRole('button',{name:'Connect',exact:true}).click();
}
// The console is in the device page's Advanced view.
async function openAdvanced(page:Page,device:string){
  await page.getByRole('button',{name:device,exact:true}).click();
  await page.getByRole('group',{name:`Views of ${device}`}).getByRole('button',{name:'Advanced',exact:true}).click();
}

test('the advanced console reads, writes after review, shows a device refusal and sends a command',async({page})=>{
  test.setTimeout(60000);
  const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));
  const posted:any[]=[];page.on('request',request=>{if(request.method()==='POST'&&request.url().endsWith('/api/v1/operations'))posted.push(request.postDataJSON())});
  await page.setViewportSize({width:1440,height:1050});
  await signIn(page,token);
  await openAdvanced(page,'Emulated switch');
  const advanced=page.getByRole('region',{name:'Advanced: device settings console'});
  await expect(advanced.getByText('Changing values here can change how the device behaves.',{exact:false})).toBeVisible();
  // Collapsed by default: nothing of the console is loaded or rendered yet.
  const open=advanced.getByRole('button',{name:'Open console',exact:true});
  await expect(open).toHaveAttribute('aria-expanded','false');
  await expect(advanced.getByLabel('Part of the device',{exact:true})).toHaveCount(0);
  await advanced.scrollIntoViewIfNeeded();
  await page.screenshot({path:'test-results/device-console-collapsed.png',fullPage:true});
  await open.click();
  await expect(advanced.getByRole('button',{name:'Hide console',exact:true})).toHaveAttribute('aria-expanded','true');
  // The profiled on/off output keeps its own controls and is listed as such.
  await expect(advanced).toContainText('Handled by their own controls on Overview, not in this console: output (endpoint 1).');
  const part=advanced.getByLabel('Part of the device',{exact:true});
  await expect(part.locator('option')).toHaveText(['gen identify (endpoint 1)','thermostat (endpoint 1)']);
  await part.selectOption({label:'thermostat (endpoint 1)'});

  // Read two settings: one value, one the device does not have.
  const table=advanced.getByRole('region',{name:'Settings of thermostat (endpoint 1)'});
  const row=(setting:string)=>table.getByRole('row').filter({has:page.getByLabel(`Select ${setting}`,{exact:true})});
  await expect(row('occupied heating setpoint')).toContainText('int16');
  await expect(row('occupied heating setpoint')).toContainText('Read and change');
  await expect(row('local temp')).toContainText('Read only');
  await table.getByLabel('Select occupied heating setpoint',{exact:true}).check();
  await table.getByLabel('Select local temperature calibration',{exact:true}).check();
  await advanced.getByRole('button',{name:'Read 2 selected settings',exact:true}).click();
  const read=advanced.getByRole('status',{name:'Read outcome'});
  await expect(read).toContainText('Read 1 value. 1 setting is not supported by the device.');
  await expect(row('occupied heating setpoint').locator('td').last()).toHaveText('0');
  await expect(row('local temperature calibration')).toContainText('The device does not have this setting.');
  await expect(row('local temperature calibration')).toContainText('Device status 0x86');
  expect(posted.filter(body=>body.action==='zcl.read').at(-1).arguments).toEqual({attributes:['occupied_heating_setpoint','local_temperature_calibration']});
  await page.screenshot({path:'test-results/device-console-results.png',fullPage:true});

  // A write is reviewed first; nothing is sent until it is confirmed.
  const change=advanced.getByRole('form',{name:'Change a setting'});
  await change.getByLabel('Setting',{exact:true}).selectOption('occupied_heating_setpoint');
  await change.getByLabel('New value',{exact:true}).fill('2150');
  await change.getByRole('button',{name:'Review change',exact:true}).click();
  const review=advanced.getByRole('region',{name:'Review before sending'});
  await expect(review).toContainText('Send this change to Emulated switch?');
  await expect(review).toContainText('occupied heating setpoint');
  await expect(review).toContainText('2150');
  expect(posted.some(body=>body.action==='zcl.write')).toBe(false);
  await page.screenshot({path:'test-results/device-console-write-confirmation.png',fullPage:true});
  await review.getByRole('button',{name:'Send to device',exact:true}).click();
  const answer=advanced.getByRole('status',{name:'Device answer'});
  await expect(answer).toContainText('The device accepted the new value.');
  expect(posted.filter(body=>body.action==='zcl.write').at(-1).arguments).toEqual({attribute:'occupied_heating_setpoint',value:2150});
  await answer.getByRole('button',{name:'Read it back',exact:true}).click();
  await expect(row('occupied heating setpoint').locator('td').last()).toHaveText('2150');

  // The device refuses a setting it lacks; its status is shown in plain words.
  await change.getByLabel('Setting',{exact:true}).selectOption('local_temperature_calibration');
  await change.getByLabel('New value',{exact:true}).fill('5');
  await change.getByRole('button',{name:'Review change',exact:true}).click();
  await review.getByRole('button',{name:'Send to device',exact:true}).click();
  await expect(answer).toContainText('Failed');
  await expect(answer).toContainText('The device does not have this setting.');
  await expect(answer).toContainText('Device status 0x86');
  await page.screenshot({path:'test-results/device-console-refused.png',fullPage:true});

  // A command with a typed argument, reviewed and sent.
  await part.selectOption({label:'gen identify (endpoint 1)'});
  const send=advanced.getByRole('form',{name:'Send a command'});
  await send.getByLabel('Command',{exact:true}).selectOption('identify');
  await expect(send).toContainText('Whole number from 0 to 65,535');
  await send.getByLabel('identifytime',{exact:true}).fill('5');
  await send.getByRole('button',{name:'Review command',exact:true}).click();
  await expect(review).toContainText('Send this command to Emulated switch?');
  await review.getByRole('button',{name:'Send to device',exact:true}).click();
  await expect(answer).toContainText('The device accepted the command.');
  expect(posted.filter(body=>body.action==='zcl.command').at(-1).arguments).toEqual({command:'identify',arguments:{identifytime:5}});
  await page.screenshot({path:'test-results/device-console-command.png',fullPage:true});

  await page.setViewportSize({width:390,height:844});
  await expect(answer).toBeVisible();
  expect(await page.evaluate(()=>document.documentElement.scrollWidth<=window.innerWidth)).toBe(true);
  await page.screenshot({path:'test-results/device-console-mobile.png',fullPage:true});
  expect(errors).toEqual([]);
});

test('read-only access reads settings but offers no changes, and profiled devices say what is available',async({page})=>{
  test.setTimeout(45000);
  const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));
  await page.setViewportSize({width:1440,height:1050});
  await signIn(page,viewer);
  await openAdvanced(page,'Emulated switch');
  const advanced=page.getByRole('region',{name:'Advanced: device settings console'});
  await advanced.getByRole('button',{name:'Open console',exact:true}).click();
  await advanced.getByLabel('Part of the device',{exact:true}).selectOption({label:'thermostat (endpoint 1)'});
  await expect(advanced.getByRole('button',{name:'Read all settings',exact:true})).toBeEnabled();
  await expect(advanced.getByRole('note')).toHaveText('Changing settings and sending commands needs control permission. You can still read values.');
  await expect(advanced.getByRole('form',{name:'Change a setting'})).toHaveCount(0);
  await expect(advanced.getByRole('form',{name:'Send a command'})).toHaveCount(0);
  await advanced.getByRole('button',{name:'Read all settings',exact:true}).click();
  await expect(advanced.getByRole('status',{name:'Read outcome'})).toContainText('1 setting is not supported by the device.');
  await page.screenshot({path:'test-results/device-console-read-only.png',fullPage:true});

  await page.getByRole('button',{name:'← All devices',exact:true}).click();
  await openAdvanced(page,'Emulated temperature');
  const other=page.getByRole('region',{name:'Advanced: device settings console'});
  await other.getByRole('button',{name:'Open console',exact:true}).click();
  await expect(other).toContainText('This device has no extra standard settings to offer here. Its features use the controls on Overview.');
  await expect(other).toContainText('Handled by their own controls on Overview, not in this console: temperature (endpoint 1).');
  await expect(other.getByLabel('Part of the device',{exact:true})).toHaveCount(0);
  await page.screenshot({path:'test-results/device-console-profiled.png',fullPage:true});
  expect(errors).toEqual([]);
});
