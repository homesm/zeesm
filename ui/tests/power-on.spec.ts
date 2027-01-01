import {test,expect} from '@playwright/test';
import {spawn,type ChildProcess} from 'node:child_process';
import {mkdtemp,writeFile,rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {randomBytes} from 'node:crypto';
import {stopChildren} from './processes';
const children:ChildProcess[]=[],token=randomBytes(32).toString('hex'),url='http://127.0.0.1:18969';
let directory='';
test.beforeAll(async()=>{
  directory=await mkdtemp(join(tmpdir(),'zeesm-power-on-ui-'));
  await writeFile(join(directory,'token'),token,{mode:0o600});
  await writeFile(join(directory,'config.toml'),[
    'schema_version=1','data_dir='+JSON.stringify(join(directory,'data')),
    '[api]','unix_socket=""','listen="127.0.0.1:18969"','token_file='+JSON.stringify(join(directory,'token')),
    '[ui]','enabled=true','assets_dir='+JSON.stringify(resolve('dist')),
    '[[networks]]','id="fdc49662-98a4-47ed-a3ed-8dbd045c3e2d"','name="Bedroom network"','backend="emulator"','transport="tcp:127.0.0.1:19269"','mode="attach"'
  ].join('\n'));
  // A light that answered StartUpOnOff with "on" (1) at its interview.
  children.push(spawn('../target/debug/zeesm-emulator',['--listen','127.0.0.1:19269','--devices','1','--start-up-on-off','1'],{stdio:'inherit'}));
  children.push(spawn('../target/debug/zeesm',['serve','--config',join(directory,'config.toml')],{stdio:'inherit'}));
  await expect.poll(async()=>{try{return (await(await fetch(url+'/api/v1/resources',{headers:{Authorization:'Bearer '+token}})).json()).items?.length}catch{return 0}},{timeout:20000}).toBe(1);
});
test.afterAll(async()=>{await stopChildren(children);if(directory)await rm(directory,{recursive:true,force:true})});

test('a light offers its power-on behavior and keeps the chosen one',async({page})=>{
  test.setTimeout(60000);
  const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));
  await page.setViewportSize({width:1440,height:1050});
  await page.goto(url);await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
  const name=(await(await fetch(url+'/api/v1/resources',{headers:{Authorization:'Bearer '+token}})).json()).items[0].name;
  await page.getByRole('button',{name,exact:true}).first().click();
  const choice=page.getByLabel(`Power-on behavior for ${name}`,{exact:true});
  await expect(choice).toBeVisible();
  await expect(choice.locator('option')).toHaveText(['off','on','toggle','previous']);
  await choice.selectOption('off');
  await page.getByRole('button',{name:`Set power-on behavior for ${name}`,exact:true}).click();
  await expect(page.getByLabel(`power_on_behavior reading for ${name}`,{exact:true})).toContainText('off');
  // The switch still switches beside its setting.
  await expect(page.getByRole('button',{name:`Turn ${name}`}).first()).toBeVisible();
  await page.screenshot({path:'test-results/power-on-ready.png',fullPage:true});
  await page.setViewportSize({width:390,height:844});
  expect(await page.evaluate(()=>document.documentElement.scrollWidth<=window.innerWidth)).toBe(true);
  expect(errors).toEqual([]);
});
