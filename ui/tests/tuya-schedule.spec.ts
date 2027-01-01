import {test,expect} from '@playwright/test';
import {spawn,type ChildProcess} from 'node:child_process';
import {mkdtemp,writeFile,rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {randomBytes} from 'node:crypto';
import {stopChildren} from './processes';
const children:ChildProcess[]=[],token=randomBytes(32).toString('hex'),url='http://127.0.0.1:18853';
let directory='',attributes='';
test.beforeAll(async()=>{
  directory=await mkdtemp(join(tmpdir(),'zeesm-tuya-schedule-ui-'));attributes=join(directory,'attributes.json');
  await writeFile(join(directory,'token'),token,{mode:0o600});await writeFile(attributes,'[]');
  await writeFile(join(directory,'config.toml'),[
    'schema_version=1','data_dir='+JSON.stringify(join(directory,'data')),
    '[api]','unix_socket=""','listen="127.0.0.1:18853"','token_file='+JSON.stringify(join(directory,'token')),
    '[ui]','enabled=true','assets_dir='+JSON.stringify(resolve('dist')),
    '[[networks]]','id="fdc49662-98a4-47ed-a3ed-8dbd045c3e2d"','name="Living room network"','backend="emulator"','transport="tcp:127.0.0.1:19153"','mode="attach"'
  ].join('\n'));
  // An imported Tuya thermostat with per-day schedules (AVATTO ME168).
  children.push(spawn('../target/debug/zeesm-emulator',['--listen','127.0.0.1:19153','--devices','1','--tuya','_TZE200_ybsqljjg','--attribute-file',attributes],{stdio:'inherit'}));
  children.push(spawn('../target/debug/zeesm',['serve','--config',join(directory,'config.toml')],{stdio:'inherit'}));
  await expect.poll(async()=>{try{return (await(await fetch(url+'/api/v1/resources',{headers:{Authorization:'Bearer '+token}})).json()).items?.length}catch{return 0}},{timeout:20000}).toBe(1);
});
test.afterAll(async()=>{await stopChildren(children);if(directory)await rm(directory,{recursive:true,force:true})});

test('a Tuya thermostat schedule day is written as text and read back',async({page})=>{
  test.setTimeout(60000);
  const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));
  await page.setViewportSize({width:1440,height:1050});
  await page.goto(url);await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
  const resource=(await(await fetch(url+'/api/v1/resources',{headers:{Authorization:'Bearer '+token}})).json()).items[0];
  expect(resource.profile_id).toBe('tuya.avatto_me168_avatto');
  const name=resource.name;
  await page.getByRole('button',{name,exact:true}).first().click();
  const controls=page.getByRole('group',{name:`AVATTO ME168_AVATTO controls for ${name}`});
  const schedule='06:00/21.5 08:00/17.0 12:00/21.0 14:00/17.0 18:00/21.0 22:00/16.5';
  await controls.getByLabel(`schedule monday for ${name}`,{exact:true}).fill(schedule);
  await controls.getByRole('button',{name:`Set schedule monday for ${name}`,exact:true}).click();
  await expect(page.getByLabel(`schedule_monday reading for ${name}`,{exact:true})).toContainText(schedule);
  // Out-of-range temperatures are refused before any radio work.
  await controls.getByLabel(`schedule monday for ${name}`,{exact:true}).fill('06:00/99 08:00/17 12:00/21 14:00/17 18:00/21 22:00/16.5');
  await controls.getByRole('button',{name:`Set schedule monday for ${name}`,exact:true}).click();
  await expect(page.getByRole('alert')).toContainText('invalid');
  await page.getByLabel(`schedule_monday reading for ${name}`,{exact:true}).scrollIntoViewIfNeeded();
  await page.screenshot({path:'test-results/tuya-schedule.png',fullPage:true});
  expect(errors).toEqual([]);
});
