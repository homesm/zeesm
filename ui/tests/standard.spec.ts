import { test,expect } from '@playwright/test';
import { spawn,ChildProcess } from 'node:child_process';
import { mkdtemp,writeFile,rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join,resolve } from 'node:path';
import { randomBytes } from 'node:crypto';
import {stopChildren} from './processes';
let children:ChildProcess[]=[];let dir='';const token=randomBytes(32).toString('hex');const url='http://127.0.0.1:18797';
test.beforeAll(async()=>{
  dir=await mkdtemp(join(tmpdir(),'zeesm-ui-'));await writeFile(join(dir,'token'),token,{mode:0o600});
  await writeFile(join(dir,'config.toml'),`schema_version=1\ndata_dir=${JSON.stringify(join(dir,'data'))}\n[api]\nunix_socket=""\nlisten="127.0.0.1:18797"\ntoken_file=${JSON.stringify(join(dir,'token'))}\n[ui]\nenabled=true\nassets_dir=${JSON.stringify(resolve('dist'))}\n[[networks]]\nid="fdc49662-98a4-47ed-a3ed-8dbd045c3e2d"\nname="Living room network"\nbackend="emulator"\ntransport="tcp:127.0.0.1:19098"\nmode="attach"\n`);
  children.push(spawn('../target/debug/zeesm-emulator',['--listen','127.0.0.1:19098','--standard-capabilities','--color-capabilities','25'],{stdio:'inherit'}));
  children.push(spawn('../target/debug/zeesm',['serve','--config',join(dir,'config.toml')],{stdio:'inherit'}));
  for(let i=0;i<100;i++){try{const response=await fetch(`${url}/api/v1/resources`,{headers:{Authorization:`Bearer ${token}`}});const body=await response.json();if(body.items?.length===2)return;}catch{}await new Promise(r=>setTimeout(r,100));}throw Error('daemon startup timed out');
});
test.afterAll(async()=>{await stopChildren(children);if(dir)await rm(dir,{recursive:true,force:true})});

test('failed level and color admission preserves drafts through fresh reports and retry',async({page,request})=>{
  const errors:string[]=[];page.on('pageerror',error=>errors.push(error.message));
  await page.goto(url);await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential').fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
  const sent:any[]=[];const attempts=new Map<string,number>();
  await page.route('**/api/v1/operations',async route=>{
    if(route.request().method()!=='POST')return route.continue();
    const body=route.request().postDataJSON();sent.push(body);const count=(attempts.get(body.action)||0)+1;attempts.set(body.action,count);
    if(count===1&&['level.set','color.temperature.set'].includes(body.action))return route.fulfill({status:body.action==='level.set'?503:422,contentType:'application/json',body:JSON.stringify({code:'fixture_rejection',message:'The command was rejected.'})});
    await route.continue();
  });
  const resources=await(await request.get(`${url}/api/v1/resources`,{headers:{Authorization:`Bearer ${token}`}})).json();const resource=resources.items.find((r:any)=>r.name==='Emulated switch');
  async function report(key:string,action:string,args:any){
    const target=resource.components.find((c:any)=>c.key===key).id;
    const response=await request.post(`${url}/api/v1/operations`,{headers:{Authorization:`Bearer ${token}`},data:{request_id:crypto.randomUUID(),admit_before:new Date(Date.now()+30000).toISOString(),target:{kind:'component',id:target},action,arguments:args,timeout_ms:3000}});expect(response.status()).toBe(202);
  }
  // Level and color controls live on the device page; the list card keeps on/off and the main reading.
  await page.getByRole('button',{name:'Emulated switch',exact:true}).click();
  const level=page.getByLabel('Level for Emulated switch',{exact:true});await level.fill('213');await page.getByRole('button',{name:'Set level for Emulated switch',exact:true}).click();await expect(page.getByRole('alert')).toContainText('did not confirm receipt');await expect(level).toHaveValue('213');
  await report('level','level.set',{level:101});await expect(page.getByLabel('level reading for Emulated switch',{exact:true})).toContainText('101');await expect(level).toHaveValue('213');
  await page.getByRole('button',{name:'Set level for Emulated switch',exact:true}).click();await expect(page.getByLabel('level reading for Emulated switch',{exact:true})).toContainText('213');expect(sent.filter(r=>r.action==='level.set')[1]).toEqual(sent.filter(r=>r.action==='level.set')[0]);
  // The exact mired form sits under the picker's Advanced section.
  await page.getByRole('region',{name:'Light color for Emulated switch',exact:true}).getByText('Advanced: exact values',{exact:true}).click();
  const temperature=page.getByLabel('Color temperature (mired) for Emulated switch',{exact:true});await temperature.fill('300');await page.getByRole('button',{name:'Set color temperature for Emulated switch',exact:true}).click();await expect(page.getByRole('alert')).toContainText('command was rejected');await expect(temperature).toHaveValue('300');
  await report('color_temperature','color.temperature.set',{mired:350});await expect(page.getByLabel('color_temperature_mired reading for Emulated switch',{exact:true})).toContainText('350');await expect(temperature).toHaveValue('300');
  await page.getByRole('button',{name:'Set color temperature for Emulated switch',exact:true}).click();await expect(page.getByLabel('color_temperature_mired reading for Emulated switch',{exact:true})).toContainText('300');expect(sent.filter(r=>r.action==='color.temperature.set')[1].request_id).not.toBe(sent.filter(r=>r.action==='color.temperature.set')[0].request_id);expect(errors).toEqual([]);
});

test('standard sensors and level controls update through the coordinator and fit mobile',async({page})=>{
 await page.setViewportSize({width:390,height:844});await page.goto(url);await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential').fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
 const listCard=page.locator('article.device').filter({has:page.getByRole('button',{name:'Emulated switch',exact:true})});
 await expect(listCard.getByLabel('temperature reading for Emulated switch',{exact:true})).toContainText('°C');await expect(listCard.getByRole('button',{name:/^Turn Emulated switch o(n|ff)$/}).first()).toBeVisible();await expect(listCard.getByLabel('Level for Emulated switch',{exact:true})).toHaveCount(0);await expect(listCard.getByLabel('battery reading for Emulated switch',{exact:true})).toContainText('55 %');
 await listCard.getByRole('button',{name:'Emulated switch',exact:true}).click();const card=page.locator('main');
 await expect(card.getByLabel('humidity reading for Emulated switch',{exact:true})).toContainText('45.5 %');await expect(card.getByLabel('battery reading for Emulated switch',{exact:true})).toContainText('55 %');await expect(card.getByLabel('illuminance reading for Emulated switch',{exact:true})).toContainText('100 lx');await expect(card.getByLabel('occupancy reading for Emulated switch',{exact:true})).toContainText('Occupied');
 await card.getByLabel('Level for Emulated switch',{exact:true}).fill('200');await card.getByRole('button',{name:'Set level for Emulated switch',exact:true}).click();await expect(card.getByLabel('level reading for Emulated switch',{exact:true})).toContainText('200');await expect(card.getByRole('button',{name:'Turn Emulated switch off'})).toBeVisible();
 await page.reload();await expect(page.getByLabel('Level for Emulated switch',{exact:true})).toHaveValue('200');expect(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth)).toBeTruthy();await page.screenshot({path:'test-results/standard-capabilities-mobile.png',fullPage:true});
});

test('reporting settings are verified and defaults recover on mobile',async({page})=>{
  await page.goto(url);await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential').fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();await page.getByRole('button',{name:'Emulated switch',exact:true}).click();
  // Reporting is in the device page's Settings view.
  await page.getByRole('group',{name:'Views of Emulated switch'}).getByRole('button',{name:'Settings',exact:true}).click();
  const reporting=page.getByRole('region',{name:'Reporting configuration'});await reporting.getByLabel('Reported property',{exact:true}).selectOption({label:'temperature · temperature'});
  await reporting.getByLabel('Change threshold (raw units)',{exact:true}).fill('25');await reporting.getByRole('button',{name:'Apply reporting',exact:true}).click();await expect(reporting.getByText('Device configuration confirmed.',{exact:true})).toBeVisible();await expect(reporting.getByText('25 raw units',{exact:true})).toBeVisible();
  await reporting.getByLabel('Reporting mode',{exact:true}).selectOption('disabled');await reporting.getByRole('button',{name:'Apply reporting',exact:true}).click();await expect(reporting.getByRole('status')).toContainText('Disabled');
  await reporting.getByLabel('Reporting mode',{exact:true}).selectOption('defaults');await reporting.getByRole('button',{name:'Apply reporting',exact:true}).click();await expect(reporting.getByText('600 seconds',{exact:true})).toBeVisible();
  await page.setViewportSize({width:390,height:844});expect(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth)).toBe(true);await page.screenshot({path:'test-results/reporting-mobile.png',fullPage:true});
});

test('device name and exclusive HA exposure survive refresh without replacing components',async({page})=>{
  await page.goto(url);await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential').fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();await page.getByRole('button',{name:'Emulated switch',exact:true}).click();
  // Name and exposure are in the device page's Settings view, which the address keeps across a reload.
  await page.getByRole('group',{name:'Views of Emulated switch'}).getByRole('button',{name:'Settings',exact:true}).click();await expect(page).toHaveURL(/#\/devices\/[0-9a-f-]{36}\/settings$/);
  await page.getByLabel('Device name',{exact:true}).fill('Kitchen sensor');await page.getByLabel('Home Assistant exposure',{exact:true}).selectOption('zha');await page.getByRole('button',{name:'Save device settings',exact:true}).click();await expect(page.getByRole('heading',{name:'Kitchen sensor',exact:true})).toBeVisible();
  await page.reload();await expect(page.getByLabel('Home Assistant exposure',{exact:true})).toHaveValue('zha');await expect(page.getByLabel('Device name',{exact:true})).toHaveValue('Kitchen sensor');await expect(page.getByRole('button',{name:'Save device settings',exact:true})).toBeDisabled();
  await page.getByLabel('Device name',{exact:true}).fill('Emulated switch');await page.getByLabel('Home Assistant exposure',{exact:true}).selectOption('mqtt');await page.getByRole('button',{name:'Save device settings',exact:true}).click();await expect(page.getByRole('heading',{name:'Emulated switch',exact:true})).toBeVisible();
});
