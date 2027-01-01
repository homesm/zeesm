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
  directory=await mkdtemp(join(tmpdir(),'zeesm-composite-ui-'));attributes=join(directory,'attributes.json');
  await writeFile(join(directory,'token'),token,{mode:0o600});await writeFile(attributes,'[]');
  await writeFile(join(directory,'config.toml'),[
    'schema_version=1','data_dir='+JSON.stringify(join(directory,'data')),
    '[api]','unix_socket=""','listen="127.0.0.1:18853"','token_file='+JSON.stringify(join(directory,'token')),
    '[ui]','enabled=true','assets_dir='+JSON.stringify(resolve('dist')),
    '[[networks]]','id="fdc49662-98a4-47ed-a3ed-8dbd045c3e2d"','name="Living room network"','backend="emulator"','transport="tcp:127.0.0.1:19153"','mode="attach"'
  ].join('\n'));
  children.push(spawn('../target/debug/zeesm-emulator',['--listen','127.0.0.1:19153','--devices','1','--extra-clusters','0502,0101','--attribute-file',attributes],{stdio:'inherit'}));
  children.push(spawn('../target/debug/zeesm',['serve','--config',join(directory,'config.toml')],{stdio:'inherit'}));
  await expect.poll(async()=>{try{return (await(await fetch(url+'/api/v1/resources',{headers:{Authorization:'Bearer '+token}})).json()).items?.length}catch{return 0}},{timeout:20000}).toBe(1);
});
test.afterAll(async()=>{await stopChildren(children);if(directory)await rm(directory,{recursive:true,force:true})});

test('a siren starts a warning from one form with all its fields',async({page})=>{
  test.setTimeout(60000);
  const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));
  const sent:Record<string,any>[]=[];page.on('request',r=>{if(r.method()==='POST'&&r.url().endsWith('/api/v1/operations'))sent.push(r.postDataJSON());});
  await page.setViewportSize({width:1440,height:1050});
  await page.goto(url);await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
  const name=(await(await fetch(url+'/api/v1/resources',{headers:{Authorization:'Bearer '+token}})).json()).items[0].name;
  await page.getByRole('button',{name,exact:true}).first().click();
  const form=page.getByRole('form',{name:`Sound the siren and flash the strobe for ${name}`,exact:true});
  await expect(form).toBeVisible();
  // Defaults are prefilled; one submit sends every field together.
  await expect(form.getByLabel(`mode for ${name}`,{exact:true})).toHaveValue('emergency');
  await expect(form.getByLabel(`duration for ${name}`,{exact:true})).toHaveValue('10');
  await form.getByLabel(`mode for ${name}`,{exact:true}).selectOption('fire');
  await form.getByLabel(`level for ${name}`,{exact:true}).selectOption('high');
  await form.getByLabel(`duration for ${name}`,{exact:true}).fill('5');
  await form.getByRole('button',{name:'Sound the siren and flash the strobe',exact:true}).click();
  await expect.poll(()=>sent.find(b=>b.action==='warning.start')?.arguments).toEqual({mode:'fire',strobe:true,level:'high',duration:5,strobe_duty_cycle:50,strobe_level:'low'});
  await expect.poll(async()=>{const ops=(await(await fetch(url+'/api/v1/operations?limit=50',{headers:{Authorization:'Bearer '+token}})).json()).items;return ops.find((o:any)=>o.action==='warning.start')?.status}).toBe('succeeded');
  // Stop and squawk stay single buttons and separate forms.
  await page.getByRole('button',{name:`Stop the warning for ${name}`,exact:true}).click();
  await expect(page.getByRole('form',{name:`Confirm arming or disarming with a short sound for ${name}`,exact:true})).toBeVisible();
  await form.scrollIntoViewIfNeeded();
  await page.screenshot({path:'test-results/siren-desktop.png'});
  await page.setViewportSize({width:390,height:844});await form.scrollIntoViewIfNeeded();
  await page.screenshot({path:'test-results/siren-mobile.png'});
  expect(errors).toEqual([]);
});

test('a lock PIN is typed hidden, sent once and cleared from the form',async({page})=>{
  test.setTimeout(60000);
  const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));
  const sent:Record<string,any>[]=[];page.on('request',r=>{if(r.method()==='POST'&&r.url().endsWith('/api/v1/operations'))sent.push(r.postDataJSON());});
  await page.setViewportSize({width:1440,height:1050});
  await page.goto(url);await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
  const name=(await(await fetch(url+'/api/v1/resources',{headers:{Authorization:'Bearer '+token}})).json()).items[0].name;
  await page.getByRole('button',{name,exact:true}).first().click();
  const form=page.getByRole('form',{name:`Set a user's PIN code for ${name}`,exact:true});
  const pin=form.getByLabel(`pin code for ${name}`,{exact:true});
  await expect(pin).toHaveAttribute('type','password');
  await expect(pin).toHaveValue('');
  await form.getByLabel(`user for ${name}`,{exact:true}).fill('3');
  await pin.fill('12a');
  await form.getByRole('button',{name:"Set a user's PIN code",exact:true}).click();
  // The browser refuses a non-numeric PIN before anything is sent.
  expect(sent.filter(b=>b.action==='lock.pin_code.set')).toEqual([]);
  await pin.fill('57183946');
  await form.getByRole('button',{name:"Set a user's PIN code",exact:true}).click();
  await expect.poll(()=>sent.find(b=>b.action==='lock.pin_code.set')?.arguments).toEqual({user:3,user_enabled:true,user_type:'unrestricted',pin_code:'57183946'});
  await expect(pin).toHaveValue('');
  await expect(form.getByLabel(`user for ${name}`,{exact:true})).toHaveValue('3');
  // Clearing a PIN is a named command, not an unlabeled setting.
  await expect(page.getByRole('button',{name:`Remove a user's PIN code for ${name}`,exact:true})).toHaveText("Remove a user's PIN code");
  await form.scrollIntoViewIfNeeded();
  await page.screenshot({path:'test-results/lock-pin-desktop.png'});
  await page.setViewportSize({width:390,height:844});await form.scrollIntoViewIfNeeded();
  await page.screenshot({path:'test-results/lock-pin-mobile.png'});
  expect(errors).toEqual([]);
});
