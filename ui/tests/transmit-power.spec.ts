import {test,expect} from '@playwright/test';
import {spawn,type ChildProcess} from 'node:child_process';
import {mkdtemp,writeFile,rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {randomBytes} from 'node:crypto';
import {stopChildren} from './processes';
const children:ChildProcess[]=[],token=randomBytes(32).toString('hex'),url='http://127.0.0.1:18842';
const first='fdc49662-98a4-47ed-a3ed-8dbd045c3e2d',second='238c6b73-b77d-4a51-bd71-4f8812954fbf';
let directory='';
test.beforeAll(async()=>{
  directory=await mkdtemp(join(tmpdir(),'zeesm-networks-ui-'));
  await writeFile(join(directory,'token'),token,{mode:0o600});
  const config=[
    'schema_version=1', 'data_dir='+JSON.stringify(join(directory,'data')),
    '[api]','unix_socket=""','listen="127.0.0.1:18842"','token_file='+JSON.stringify(join(directory,'token')),
    '[ui]','enabled=true','assets_dir='+JSON.stringify(resolve('dist')),
    '[[coordinators]]','id="e7f9ae88-7916-448a-924e-3dde8b291dcf"','name="Unpaired Ember radio"','backend="ember"','transport="tcp:127.0.0.1:19144"',
    '[[coordinators]]','id="9b7a93de-96d6-4c54-a91b-0926b524d201"','name="Unpaired TI radio"','backend="znp"','transport="tcp:127.0.0.1:19145"',
    '[[networks]]','id="'+first+'"','name="Living room network"','backend="emulator"','transport="tcp:127.0.0.1:19142"','mode="attach"',
    '[[networks]]','id="'+second+'"','name="Workshop network"','backend="ember"','transport="tcp:127.0.0.1:19143"','mode="attach"','autostart=true'
  ].join('\n');
  await writeFile(join(directory,'config.toml'),config);
  children.push(spawn('../target/debug/zeesm-emulator',['--listen','127.0.0.1:19142','--network-id',first,'--devices','16'],{stdio:'inherit'}));
  children.push(spawn('../target/debug/zeesm-ezsp-emulator',['--listen','127.0.0.1:19143','--power-mode','reject'],{stdio:'inherit'}));
  children.push(spawn('../target/debug/zeesm',['serve','--config',join(directory,'config.toml')],{stdio:'inherit'}));
  await expect.poll(async()=>{try{return (await(await fetch(url+'/api/v1/resources',{headers:{Authorization:'Bearer '+token}})).json()).items?.length}catch{return 0}}).toBe(17);
  const names=['Desk lamp','Office temperature','Ceiling light','Hall temperature','Floor lamp','Kitchen temperature','Porch light','Porch temperature','Shelf lamp','Bedroom temperature','Dining light','Workshop temperature','Entry light','Pantry temperature','Reading lamp','Lounge temperature'];
  const devices=(await(await fetch(url+'/api/v1/resources',{headers:{Authorization:'Bearer '+token}})).json()).items;
  for(let i=0;i<devices.length;i++){const d=devices[i];const response=await fetch(url+'/api/v1/operations',{method:'POST',headers:{Authorization:'Bearer '+token,'Content-Type':'application/json'},body:JSON.stringify({request_id:crypto.randomUUID(),admit_before:new Date(Date.now()+30000).toISOString(),target:{kind:'resource',id:d.id},action:'device.rename',arguments:{name:names[i]||`Test device ${i+1}`},expected_revision:d.revision})});if(!response.ok)throw Error('Cannot name map fixture');}
});
test.afterAll(async()=>{await stopChildren(children);if(directory)await rm(directory,{recursive:true,force:true})});

test('transmit power keeps desired and observed values distinct and preserves neighboring networks',async({page})=>{
  test.setTimeout(60000);
  const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));
  await page.setViewportSize({width:1440,height:1050});
  await page.goto(url);await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
  await page.getByRole('button',{name:'Networks',exact:true}).click();
  const living=page.getByRole('article',{name:'Living room network'}),workshop=page.getByRole('article',{name:'Workshop network'});
  await expect(living.locator('.badge')).toHaveText('Running');await expect(workshop.locator('.badge')).toHaveText('Running');
  await living.getByRole('button',{name:'Edit network',exact:true}).click();
  await expect(page.getByLabel('Requested transmit power (dBm)',{exact:true})).toBeDisabled();
  await page.getByRole('button',{name:'Close editor'}).click();
  await living.getByRole('button',{name:'Stop network',exact:true}).click();await expect(living.locator('.badge')).toHaveText('Stopped');
  await living.getByRole('button',{name:'Edit network',exact:true}).click();
  const input=page.getByLabel('Requested transmit power (dBm)',{exact:true});
  await expect(input).toBeEnabled();await input.fill('30');
  await page.getByRole('button',{name:'Validate settings'}).click();await expect(page.getByRole('heading',{name:'Settings ready to save'})).toBeVisible();
  await page.screenshot({path:'test-results/transmit-power-editor.png',fullPage:true});
  await page.getByRole('button',{name:'Save network',exact:true}).click();await expect(page.getByText('Network settings succeeded.',{exact:true})).toBeVisible();
  await page.getByRole('button',{name:'Close editor'}).click();
  await expect(living.getByText('30 dBm',{exact:true})).toBeVisible();await expect(living.getByText('Unavailable',{exact:true})).toBeVisible();
  await living.getByRole('button',{name:'Start network',exact:true}).click();await expect(living.locator('.badge')).toHaveText('Running');
  await expect(living.getByText('20 dBm',{exact:true})).toBeVisible();await expect(workshop.locator('.badge')).toHaveText('Running');
  await page.screenshot({path:'test-results/transmit-power-observed.png',fullPage:true});
  await page.setViewportSize({width:390,height:844});
  expect(await page.evaluate(()=>document.documentElement.scrollWidth<=window.innerWidth)).toBe(true);
  await page.screenshot({path:'test-results/transmit-power-mobile.png',fullPage:true});expect(errors).toEqual([]);
});


test('failed firmware power setting leaves the network stopped with a visible recovery action',async({page})=>{
  test.setTimeout(45000);await page.setViewportSize({width:1440,height:1050});
  await page.goto(url);await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
  await page.getByRole('button',{name:'Networks',exact:true}).click();
  const workshop=page.getByRole('article',{name:'Workshop network'});
  await workshop.getByRole('button',{name:'Stop network',exact:true}).click();await expect(workshop.locator('.badge')).toHaveText('Stopped');
  await workshop.getByRole('button',{name:'Edit network',exact:true}).click();await page.getByLabel('Requested transmit power (dBm)',{exact:true}).fill('-7');
  await page.getByRole('button',{name:'Validate settings'}).click();await page.getByRole('button',{name:'Save network',exact:true}).click();
  await expect(page.getByText('Network settings succeeded.',{exact:true})).toBeVisible();await page.getByRole('button',{name:'Close editor'}).click();
  await workshop.getByRole('button',{name:'Start network',exact:true}).click();
  await expect(workshop.getByRole('alert')).toContainText('transmit-power setting or readback failed');
  await expect(workshop.locator('.badge')).toHaveText('Stopped');await expect(workshop.getByText('Unavailable',{exact:true})).toBeVisible();
  await expect(workshop.getByRole('button',{name:'Start network',exact:true})).toBeEnabled();
  await page.screenshot({path:'test-results/transmit-power-failure.png',fullPage:true});
});


test('an unsupported spare driver permits clearing a draft power request without starting a radio',async({page})=>{
  await page.setViewportSize({width:1440,height:1050});await page.goto(url);
  await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
  await page.getByRole('button',{name:'Networks',exact:true}).click();await page.getByRole('button',{name:'Add network',exact:true}).click();
  const editor=page.getByRole('region',{name:'Network settings'});
  await editor.getByLabel('Network name',{exact:true}).fill('Spare network');
  await editor.getByRole('combobox',{name:'Assigned coordinator',exact:true}).selectOption({label:'Unpaired Ember radio · not in use'});
  await editor.getByLabel('Requested transmit power (dBm)',{exact:true}).fill('10');
  await editor.getByRole('combobox',{name:'Assigned coordinator',exact:true}).selectOption({label:'Unpaired TI radio · not in use'});
  await expect(editor.getByLabel('Requested transmit power (dBm)',{exact:true})).toBeDisabled();
  await page.screenshot({path:'test-results/transmit-power-clear.png',fullPage:true});
  await editor.getByRole('button',{name:'Clear requested power',exact:true}).click();
  await expect(editor.getByLabel('Requested transmit power (dBm)',{exact:true})).toHaveValue('');
  await editor.getByRole('button',{name:'Validate settings',exact:true}).click();await expect(editor.getByRole('heading',{name:'Settings ready to save'})).toBeVisible();
  await page.screenshot({path:'test-results/transmit-power-unsupported.png',fullPage:true});
  await editor.getByRole('button',{name:'Save network',exact:true}).click();await expect(editor.getByText('Network settings succeeded.',{exact:true})).toBeVisible();
  await editor.getByRole('button',{name:'Close editor',exact:true}).click();await expect(page.getByRole('article',{name:'Spare network'}).locator('.badge')).toHaveText('Stopped');
});
