import {test,expect} from '@playwright/test';
import {spawn,type ChildProcess} from 'node:child_process';
import {mkdtemp,writeFile,rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {randomBytes} from 'node:crypto';
import {stopChildren} from './processes';
const children:ChildProcess[]=[],token=randomBytes(32).toString('hex'),url='http://127.0.0.1:18843';
const first='fdc49662-98a4-47ed-a3ed-8dbd045c3e2d',second='238c6b73-b77d-4a51-bd71-4f8812954fbf',third='5b2d7e10-6c41-4f0a-9d3e-2a8c1f7b9e64';
let directory='';
test.beforeAll(async()=>{
  directory=await mkdtemp(join(tmpdir(),'zeesm-channel-ui-'));
  await writeFile(join(directory,'token'),token,{mode:0o600});
  const config=[
    'schema_version=1','data_dir='+JSON.stringify(join(directory,'data')),
    '[device_setup]','enabled=false',
    '[api]','unix_socket=""','listen="127.0.0.1:18843"','token_file='+JSON.stringify(join(directory,'token')),
    '[ui]','enabled=true','assets_dir='+JSON.stringify(resolve('dist')),
    '[[networks]]','id="'+first+'"','name="Living room network"','backend="emulator"','transport="tcp:127.0.0.1:19146"','mode="attach"',
    '[[networks]]','id="'+second+'"','name="Workshop network"','backend="ember"','transport="tcp:127.0.0.1:19147"','mode="attach"','autostart=true',
    '[[networks]]','id="'+third+'"','name="Garage network"','backend="znp"','transport="tcp:127.0.0.1:19148"','mode="attach"','autostart=false'
  ].join('\n');
  await writeFile(join(directory,'config.toml'),config);
  children.push(spawn('../target/debug/zeesm-emulator',['--listen','127.0.0.1:19146','--network-id',first,'--devices','4'],{stdio:'inherit'}));
  children.push(spawn('../target/debug/zeesm-ezsp-emulator',['--listen','127.0.0.1:19147','--channel-mode','ignore'],{stdio:'inherit'}));
  children.push(spawn('../target/debug/zeesm-znp-emulator',['--listen','127.0.0.1:19148','--formation','blank'],{stdio:'inherit'}));
  children.push(spawn('../target/debug/zeesm',['serve','--config',join(directory,'config.toml')],{stdio:'inherit'}));
  await expect.poll(async()=>{try{return (await(await fetch(url+'/api/v1/networks',{headers:{Authorization:'Bearer '+token}})).json()).items?.filter((n:any)=>n.state==='ready').length}catch{return 0}},{timeout:20000}).toBe(2);
});
test.afterAll(async()=>{await stopChildren(children);if(directory)await rm(directory,{recursive:true,force:true})});

test('channel change is reviewed, confirmed and reports the coordinator readback',async({page})=>{
  test.setTimeout(60000);
  const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));
  await page.setViewportSize({width:1440,height:1050});
  await page.goto(url);await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
  await page.getByRole('button',{name:'Networks',exact:true}).click();
  const living=page.getByRole('article',{name:'Living room network'});
  await expect(living.locator('.badge')).toHaveText('Running');
  await expect(living.locator('dd').filter({hasText:/^15$/})).toBeVisible();
  await living.getByRole('button',{name:'Change channel',exact:true}).click();
  const section=living.locator('section[aria-label="Radio channel"]');
  await section.getByLabel('New channel').selectOption('20');
  await page.screenshot({path:'test-results/channel-ready.png',fullPage:true});
  await section.getByRole('button',{name:'Move to channel 20',exact:true}).click();
  const question=page.getByRole('alertdialog',{name:'Move Living room network to channel 20?',exact:true});
  await expect(question).toContainText('Move this network from channel 15 to channel 20.');
  await page.screenshot({path:'test-results/channel-review.png',fullPage:true});
  await question.getByRole('button',{name:'Move to channel 20',exact:true}).click();
  await expect(section.getByRole('status')).toContainText('Coordinator now reports channel 20',{timeout:20000});
  await expect(living.locator('dd').filter({hasText:/^20$/})).toBeVisible();
  await page.screenshot({path:'test-results/channel-complete.png',fullPage:true});
  // A new network starts on the channel farthest from those in use (20 here, 15 on the Workshop
  // network) that lies between the Wi-Fi channels: 25.
  await page.getByRole('article',{name:'Garage network'}).getByRole('button',{name:'Create network',exact:true}).click();
  await expect(page.getByRole('region',{name:'Network creation',exact:true}).getByRole('combobox',{name:'Zigbee channel',exact:true})).toHaveValue('25');
  await page.setViewportSize({width:390,height:844});
  expect(await page.evaluate(()=>document.documentElement.scrollWidth<=window.innerWidth)).toBe(true);
  await page.screenshot({path:'test-results/channel-mobile.png',fullPage:true});
  expect(errors).toEqual([]);
});

test('an unconfirmed coordinator channel is reported without changing the stored channel',async({page})=>{
  test.setTimeout(60000);await page.setViewportSize({width:1440,height:1050});
  await page.goto(url);await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
  await page.getByRole('button',{name:'Networks',exact:true}).click();
  const workshop=page.getByRole('article',{name:'Workshop network'});
  await expect(workshop.locator('.badge')).toHaveText('Running');
  await workshop.getByRole('button',{name:'Change channel',exact:true}).click();
  const section=workshop.locator('section[aria-label="Radio channel"]');
  await section.getByLabel('New channel').selectOption('25');
  await section.getByRole('button',{name:'Move to channel 25',exact:true}).click();
  await page.getByRole('alertdialog',{name:'Move Workshop network to channel 25?',exact:true}).getByRole('button',{name:'Move to channel 25',exact:true}).click();
  await expect(section.getByRole('status').filter({hasText:'Waiting for the outcome'})).toBeVisible();
  await page.screenshot({path:'test-results/channel-progress.png',fullPage:true});
  await expect(section.getByRole('alert')).toContainText('unknown',{timeout:45000});
  await expect(section.getByRole('status').filter({hasText:'not confirmed'})).toBeVisible();
  await expect(workshop.locator('dd').filter({hasText:/^15$/})).toBeVisible();
  await page.screenshot({path:'test-results/channel-failure.png',fullPage:true});
});

test('network log level is edited live with a required expiry for verbose levels',async({page})=>{
  test.setTimeout(45000);await page.setViewportSize({width:1440,height:1050});
  await page.goto(url);await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
  await page.getByRole('button',{name:'Networks',exact:true}).click();
  const living=page.getByRole('article',{name:'Living room network'});
  await living.getByRole('button',{name:'Edit network',exact:true}).click();
  const level=page.getByLabel('Network log level');
  await expect(level).toHaveValue('');
  await level.selectOption('debug');
  const expiry=page.getByLabel('Verbose logging until',{exact:true});
  await expect(expiry).toBeVisible();await expect(expiry).not.toHaveValue('');
  await page.getByRole('button',{name:'Validate settings'}).click();await expect(page.getByRole('heading',{name:'Settings ready to save'})).toBeVisible();
  await page.screenshot({path:'test-results/network-logging-review.png',fullPage:true});
  await page.getByRole('button',{name:'Save network',exact:true}).click();await expect(page.getByText('Network settings succeeded.',{exact:true})).toBeVisible();
  await page.getByRole('button',{name:'Close editor'}).click();
  await expect(living.locator('.badge')).toHaveText('Running');
  await living.getByRole('button',{name:'Edit network',exact:true}).click();
  await expect(page.getByLabel('Network log level')).toHaveValue('debug');
  await page.screenshot({path:'test-results/network-logging-saved.png',fullPage:true});
});
