import {test,expect} from '@playwright/test';
import {spawn,type ChildProcess} from 'node:child_process';
import {mkdtemp,writeFile,rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {randomBytes} from 'node:crypto';
import {stopChildren} from './processes';
const children:ChildProcess[]=[],token=randomBytes(32).toString('hex'),url='http://127.0.0.1:18963';
let directory='',attributes='';
test.beforeAll(async()=>{
  directory=await mkdtemp(join(tmpdir(),'zeesm-purifier-ui-'));attributes=join(directory,'attributes.json');
  await writeFile(join(directory,'token'),token,{mode:0o600});await writeFile(attributes,'[]');
  await writeFile(join(directory,'config.toml'),[
    'schema_version=1','data_dir='+JSON.stringify(join(directory,'data')),
    '[api]','unix_socket=""','listen="127.0.0.1:18963"','token_file='+JSON.stringify(join(directory,'token')),
    '[ui]','enabled=true','assets_dir='+JSON.stringify(resolve('dist')),
    '[[networks]]','id="fdc49662-98a4-47ed-a3ed-8dbd045c3e2d"','name="Living room network"','backend="emulator"','transport="tcp:127.0.0.1:19263"','mode="attach"'
  ].join('\n'));
  // An IKEA STARKVIND air purifier: its settings and readings on cluster 0xFC7D.
  children.push(spawn('../target/debug/zeesm-emulator',['--listen','127.0.0.1:19263','--devices','1','--identity','IKEA of Sweden:STARKVIND Air purifier','--extra-clusters','fc7d','--attribute-file',attributes],{stdio:'inherit'}));
  children.push(spawn('../target/debug/zeesm',['serve','--config',join(directory,'config.toml')],{stdio:'inherit'}));
  await expect.poll(async()=>{try{return (await(await fetch(url+'/api/v1/resources',{headers:{Authorization:'Bearer '+token}})).json()).items?.length}catch{return 0}},{timeout:20000}).toBe(1);
});
test.afterAll(async()=>{await stopChildren(children);if(directory)await rm(directory,{recursive:true,force:true})});

test('the STARKVIND air purifier shows its readings and takes its fan settings',async({page})=>{
  test.setTimeout(60000);
  const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));
  await page.setViewportSize({width:1440,height:1050});
  await page.goto(url);await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
  const resource=(await(await fetch(url+'/api/v1/resources',{headers:{Authorization:'Bearer '+token}})).json()).items[0];
  expect(resource.profile_id).toBe('vendor.ikea_e2007');
  const name=resource.name;
  await page.getByRole('button',{name,exact:true}).first().click();
  const controls=page.getByRole('group',{name:`IKEA E2007 controls for ${name}`});
  await expect(controls).toBeVisible();
  await expect(page.getByLabel(`air_quality reading for ${name}`,{exact:true})).toContainText('Waiting for a report');
  // Fan mode 20 is speed 3; 30 µg/m³ of PM2.5 is poor air; a filter run six months is due.
  await writeFile(attributes,JSON.stringify([
    {endpoint:1,cluster:0xfc7d,attribute:6,value:20},{endpoint:1,cluster:0xfc7d,attribute:7,value:20},
    {endpoint:1,cluster:0xfc7d,attribute:4,value:30},{endpoint:1,cluster:0xfc7d,attribute:0,value:259200}
  ]));
  await expect(page.getByLabel(`fan_mode reading for ${name}`,{exact:true})).toContainText('3');
  await expect(page.getByLabel(`fan_state reading for ${name}`,{exact:true})).toContainText('ON');
  await expect(page.getByLabel(`air_quality reading for ${name}`,{exact:true})).toContainText('poor');
  await expect(page.getByLabel(`pm25 reading for ${name}`,{exact:true})).toContainText('30 µg/m³');
  await expect(page.getByLabel(`replace_filter reading for ${name}`,{exact:true})).toContainText('Yes');
  // Readings are not offered as settings.
  await expect(controls.getByLabel(`air quality for ${name}`,{exact:true})).toHaveCount(0);
  await controls.getByLabel(`fan mode for ${name}`,{exact:true}).selectOption('auto');
  await controls.getByRole('button',{name:`Set fan mode for ${name}`,exact:true}).click();
  await expect(page.getByLabel(`fan_mode reading for ${name}`,{exact:true})).toContainText('auto');
  const fanState=controls.getByRole('switch',{name:`fan state for ${name}`,exact:true});
  await expect(fanState).toBeChecked();
  await fanState.uncheck();
  await expect(page.getByLabel(`fan_state reading for ${name}`,{exact:true})).toContainText('OFF');
  await expect(fanState).not.toBeChecked();
  await expect(page.getByLabel(`fan_mode reading for ${name}`,{exact:true})).toContainText('off');
  await page.screenshot({path:'test-results/purifier-ready.png',fullPage:true});
  await page.setViewportSize({width:390,height:844});
  expect(await page.evaluate(()=>document.documentElement.scrollWidth<=window.innerWidth)).toBe(true);
  await page.screenshot({path:'test-results/purifier-mobile.png',fullPage:true});
  expect(errors).toEqual([]);
});
