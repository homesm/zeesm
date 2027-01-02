import {test,expect,type Page} from '@playwright/test';
import {spawn,ChildProcess} from 'node:child_process';
import {mkdtemp,writeFile,rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {randomBytes} from 'node:crypto';

async function start(fault:string[],port:number){
  const dir=await mkdtemp(join(tmpdir(),'zeesm-interview-status-')),children:ChildProcess[]=[];
  const token=randomBytes(32).toString('hex'),url=`http://127.0.0.1:${port}`;
  await writeFile(join(dir,'token'),token,{mode:0o600});
  await writeFile(join(dir,'config.toml'),`schema_version=1\ndata_dir=${JSON.stringify(join(dir,'data'))}\n[device_setup]\nenabled=false\n[api]\nunix_socket=""\nlisten="127.0.0.1:${port}"\ntoken_file=${JSON.stringify(join(dir,'token'))}\n[ui]\nenabled=true\nassets_dir=${JSON.stringify(resolve('dist'))}\n[[networks]]\nid="ed977a34-3374-4351-a328-53d363f0a376"\nname="Garden"\nbackend="znp"\ntransport="tcp:127.0.0.1:${port+1000}"\nmode="attach"\n`);
  children.push(spawn('../target/debug/zeesm-znp-emulator',['--listen',`127.0.0.1:${port+1000}`,'--response-delay-ms','150',...fault],{stdio:'inherit'}));
  const end=(child:ChildProcess)=>new Promise<void>(done=>{if(child.exitCode!==null){done();return}child.once('exit',()=>done());child.kill('SIGTERM')});
  const daemon=()=>spawn('../target/debug/zeesm',['serve','--config',join(dir,'config.toml')],{stdio:'inherit'});
  children.push(daemon());
  const stop=async()=>{for(const child of [...children].reverse())await end(child);await rm(dir,{recursive:true,force:true})};
  // A new coordinator connection makes the emulated device announce itself again.
  const restart=async()=>{await end(children.pop()!);children.push(daemon())};
  for(let i=0;i<100;i++){try{if((await fetch(`${url}/api/v1/resources`,{headers:{Authorization:`Bearer ${token}`}})).ok)break;}catch{}await new Promise(r=>setTimeout(r,100));}
  return {token,url,stop,restart};
}
async function signIn(page:Page,url:string,token:string){
  await page.goto(url);await page.getByRole('button',{name:'Sign in with an API credential'}).click();await page.getByLabel('API credential').fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
}
// The device interview is in the device page's Maintenance view.
async function maintenance(page:Page){await page.getByRole('group',{name:/^Views of /}).getByRole('button',{name:'Maintenance',exact:true}).click()}

test('a device whose join interview failed gets a card with a working re-interview',async({page})=>{
  test.setTimeout(120000);
  const fixture=await start(['--drop-endpoint-requests','2'],18761);
  try{
    const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));
    await signIn(page,fixture.url,fixture.token);
    // A device whose interview failed waits in its own view; All devices points to it.
    await expect(page.getByText('1 device could not be identified and waits in Interview failed.',{exact:false})).toBeVisible({timeout:30000});
    await expect(page.locator('article.device').filter({hasText:'Unidentified Zigbee device'})).toHaveCount(0);
    await page.getByRole('button',{name:'Show them',exact:true}).click();
    await expect(page.locator('header .eyebrow')).toHaveText('Gateway / Devices / Interview failed');
    await expect(page.getByRole('group',{name:'Views in Devices'}).getByRole('button',{name:/^Interview failed/})).toContainText('1');
    const card=page.locator('article.device').filter({hasText:'Unidentified Zigbee device'});
    await expect(card.getByText('Interview failed',{exact:true})).toBeVisible({timeout:30000});
    await expect(card.getByRole('note')).toContainText('its interview did not finish, so it cannot be controlled yet');
    await card.screenshot({path:'test-results/interview-card-failed.png'});
    await card.getByRole('button',{name:'Re-interview',exact:true}).click();await card.getByRole('button',{name:'Keep name, groups and settings',exact:true}).click();
    await expect(card.getByText('If it runs on batteries, press its button now and every few seconds.')).toBeVisible();
    await expect(card.getByRole('status')).toBeVisible();
    await card.screenshot({path:'test-results/interview-card-progress.png'});
    await expect(card.getByRole('alert')).toContainText('The device did not answer the interview. If it runs on batteries, press its button and try again.',{timeout:30000});
    await card.screenshot({path:'test-results/interview-card-unanswered.png'});
    await card.getByRole('button',{name:'Re-interview',exact:true}).click();await card.getByRole('button',{name:'Keep name, groups and settings',exact:true}).click();
    const identified=page.locator('article.device').filter({hasText:'ZNP two-channel relay'});
    await expect(identified.getByText('Interview finished. Identified as zeesm protocol fixture ZNP two-channel relay.',{exact:true})).toBeVisible({timeout:30000});
    await expect(identified.getByRole('note')).toHaveCount(0);
    await expect(identified.getByRole('button',{name:'ZNP two-channel relay',exact:true})).toBeVisible();
    await identified.screenshot({path:'test-results/interview-card-identified.png'});
    // Identified while the view was open, it stays there until the view is left; then it is a normal device.
    await expect(page.locator('header .eyebrow')).toHaveText('Gateway / Devices / Interview failed');
    await page.getByRole('group',{name:'Views in Devices'}).getByRole('button',{name:'All devices',exact:true}).click();
    await expect(identified.getByRole('button',{name:'ZNP two-channel relay',exact:true})).toBeVisible();
    await expect(page.getByText(/could not be identified and wait/)).toHaveCount(0);
    await page.getByRole('group',{name:'Views in Devices'}).getByRole('button',{name:/^Interview failed/}).click();
    await expect(page.getByText('No device is waiting for a re-interview.',{exact:true})).toBeVisible();
    await page.setViewportSize({width:390,height:844});expect(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth)).toBe(true);
    await page.screenshot({path:'test-results/interview-list-mobile.png',fullPage:true});
    expect(errors).toEqual([]);
  }finally{await fixture.stop()}
});

test('an incomplete interview is explained on the card and device page and fixed by re-interview',async({page})=>{
  test.setTimeout(120000);
  const fixture=await start(['--drop-join-identity'],18763);
  try{
    const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));
    await signIn(page,fixture.url,fixture.token);
    const card=page.locator('article.device').filter({hasText:'Unidentified Zigbee device'});
    await expect(card.getByText('Interview incomplete',{exact:true})).toBeVisible({timeout:30000});
    await card.screenshot({path:'test-results/interview-card-incomplete.png'});
    await card.getByRole('button',{name:'Unidentified Zigbee device',exact:true}).click();
    // Overview says what is missing and leads to Maintenance, where the interview is.
    const notice=page.getByRole('note').filter({hasText:'did not read the manufacturer and model'});
    await expect(notice).toContainText('Interview incomplete');
    await notice.getByRole('button',{name:'Open Maintenance',exact:true}).click();
    await expect(page).toHaveURL(/#\/devices\/[0-9a-f-]{36}\/maintenance$/);
    const interview=page.getByRole('region',{name:'Device interview'});
    await expect(interview.getByRole('note')).toContainText('did not read the manufacturer and model');
    await expect(interview.getByText('Battery devices sleep: press the device button just before starting',{exact:false})).toBeVisible();
    await page.screenshot({path:'test-results/interview-page-incomplete.png',fullPage:true});
    await interview.getByRole('button',{name:'Re-interview',exact:true}).click();await interview.getByRole('button',{name:'Keep name, groups and settings',exact:true}).click();
    await expect(interview.getByText('Interview finished. Identified as zeesm protocol fixture ZNP two-channel relay.',{exact:true})).toBeVisible({timeout:30000});
    await expect(interview.getByRole('note')).toHaveCount(0);
    await expect(interview.getByText('1.2.3',{exact:true})).toBeVisible();
    await page.screenshot({path:'test-results/interview-page-identified.png',fullPage:true});
    expect(errors).toEqual([]);
  }finally{await fixture.stop()}
});

// A dangerous action needs only its scope over the API; the web UI asks first, a client may not.
async function leave(fixture:{url:string;token:string},resource:any){
  const headers={Authorization:`Bearer ${fixture.token}`,'content-type':'application/json'};
  const body={request_id:crypto.randomUUID(),admit_before:new Date(Date.now()+30000).toISOString(),target:{kind:'resource',id:resource.id},action:'device.leave',arguments:{},expected_revision:resource.revision,timeout_ms:5000};
  expect((await fetch(`${fixture.url}/api/v1/operations`,{method:'POST',headers,body:JSON.stringify(body)})).status).toBe(202);
}

test('re-interview asks to keep or start over, and a device that left comes back without asking',async({page})=>{
  test.setTimeout(150000);
  const fixture=await start(['--leave-indication'],18765);
  try{
    const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));
    await signIn(page,fixture.url,fixture.token);
    const card=page.locator('article.device').filter({hasText:'ZNP two-channel relay'});
    // A device with a finished interview offers re-interview on its page, not on its card.
    await expect(card.getByRole('button',{name:'ZNP two-channel relay',exact:true})).toBeVisible({timeout:30000});
    await expect(card.getByRole('button',{name:'Re-interview',exact:true})).toHaveCount(0);
    await card.getByRole('button',{name:'ZNP two-channel relay',exact:true}).click();await maintenance(page);
    const interview=page.getByRole('region',{name:'Device interview'});
    await interview.getByRole('button',{name:'Re-interview',exact:true}).click();
    await expect(interview.getByRole('group',{name:'Re-interview choice'})).toBeVisible();
    await interview.screenshot({path:'test-results/interview-page-choice.png'});
    await interview.getByRole('button',{name:'Cancel',exact:true}).click();
    await page.getByRole('button',{name:'← All devices',exact:true}).click();
    const resource=(await (await fetch(`${fixture.url}/api/v1/resources`,{headers:{Authorization:`Bearer ${fixture.token}`}})).json()).items[0];
    await leave(fixture,resource);
    // A device that left is listed apart from the network's current devices.
    await page.getByRole('group',{name:'Views in Devices'}).getByRole('button',{name:/^Left the network/}).click({timeout:30000});
    await expect(card.getByText('Left network',{exact:true})).toBeVisible({timeout:30000});
    await expect(card.getByRole('note')).toContainText('keeps its name, groups and settings in case it joins again');
    await expect(card.getByRole('button',{name:'Re-interview',exact:true})).toHaveCount(0);
    await card.screenshot({path:'test-results/device-left-card.png'});
    await fixture.restart();
    for(let i=0;i<100;i++){try{if((await fetch(`${fixture.url}/api/v1/resources`,{headers:{Authorization:`Bearer ${fixture.token}`}})).ok)break;}catch{}await new Promise(r=>setTimeout(r,100));}
    // Sessions do not survive a daemon restart.
    await signIn(page,fixture.url,fixture.token);
    // The device that joined again is simply back and online, with no notice or choice.
    await expect(card.locator('.device-heading .badge')).toHaveText('online',{timeout:60000});
    await expect(card.getByRole('note')).toHaveCount(0);
    await expect(card.getByText('Left network',{exact:true})).toHaveCount(0);
    await expect(card.getByRole('button',{name:'Start from scratch',exact:true})).toHaveCount(0);
    await card.screenshot({path:'test-results/device-back-card.png'});
    // Starting over stays on its page.
    await card.getByRole('button',{name:'ZNP two-channel relay',exact:true}).click();await maintenance(page);
    await interview.getByRole('button',{name:'Re-interview',exact:true}).click();
    await expect(interview.getByRole('group',{name:'Re-interview choice'}).getByRole('button',{name:'Start from scratch',exact:true})).toBeVisible();
    expect(errors).toEqual([]);
  }finally{await fixture.stop()}
});
