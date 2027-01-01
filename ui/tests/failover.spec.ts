import {test,expect,type Page,type Request} from '@playwright/test';
import {spawn,type ChildProcess} from 'node:child_process';
import {mkdtemp,writeFile,rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {randomBytes} from 'node:crypto';
import {stopChildren} from './processes';
const children:ChildProcess[]=[],token=randomBytes(32).toString('hex'),url='http://127.0.0.1:18871';
const network='6a2d4f8e-1b3c-4e5d-8f7a-9b0c1d2e3f4a',main='7b3e5a9f-2c4d-4f6e-9a8b-0c1d2e3f4a5b',backup='8c4f6b0a-3d5e-4a7f-8b9c-1d2e3f4a5b6c';
let directory='',mainRadio:ChildProcess|null=null;
const auth={headers:{Authorization:'Bearer '+token,'Content-Type':'application/json'}};
async function current(){return (await(await fetch(url+'/api/v1/networks/'+network,auth)).json())}
function startMain(){mainRadio=spawn('../target/debug/zeesm-ezsp-emulator',['--listen','127.0.0.1:19171','--fragment'],{stdio:'inherit'});children.push(mainRadio)}
async function stopMain(){const radio=mainRadio;mainRadio=null;if(radio){children.splice(children.indexOf(radio),1);await stopChildren([radio])}}
/** The live snapshot automatic refresh would save; the switch restores it. */
async function snapshot(){
  const n=await current();
  const r=await fetch(url+'/api/v1/operations',{...auth,method:'POST',body:JSON.stringify({request_id:crypto.randomUUID(),admit_before:new Date(Date.now()+30000).toISOString(),target:{kind:'network',id:network},action:'network.backup',arguments:{},timeout_ms:30000,expected_revision:n.revision})});
  const id=(await r.json()).operation_id;
  await expect.poll(async()=>(await(await fetch(url+'/api/v1/operations/'+id,auth)).json()).status,{timeout:30000}).toBe('succeeded');
}
test.beforeAll(async()=>{
  directory=await mkdtemp(join(tmpdir(),'zeesm-failover-ui-'));
  await writeFile(join(directory,'token'),token,{mode:0o600});
  await writeFile(join(directory,'config.toml'),[
    'schema_version=1','data_dir='+JSON.stringify(join(directory,'data')),
    '[backup]','automatic_refresh=false',
    '[api]','unix_socket=""','listen="127.0.0.1:18871"','token_file='+JSON.stringify(join(directory,'token')),
    '[ui]','enabled=true','assets_dir='+JSON.stringify(resolve('dist')),
    '[[coordinators]]','id="'+main+'"','name="Hallway SLZB"','backend="ember"','transport="tcp:127.0.0.1:19171"',
    '[[coordinators]]','id="'+backup+'"','name="Attic stick"','backend="ember"','transport="tcp:127.0.0.1:19172"',
    '[[networks]]','id="'+network+'"','name="Home network"','coordinator_id="'+main+'"','mode="attach"','reconnect_limit_seconds=10','backup_coordinator_id="'+backup+'"'
  ].join('\n'));
  startMain();
  children.push(spawn('../target/debug/zeesm-ezsp-emulator',['--listen','127.0.0.1:19172','--fragment','--no-network','--ieee','00124b00ffeeddcc'],{stdio:'inherit'}));
  await new Promise(done=>setTimeout(done,500));
  children.push(spawn('../target/debug/zeesm',['serve','--config',join(directory,'config.toml')],{stdio:'inherit'}));
  await expect.poll(async()=>{try{return (await current()).state}catch{return ''}},{timeout:30000}).toBe('ready');
});
test.afterAll(async()=>{await stopChildren(children);if(directory)await rm(directory,{recursive:true,force:true})});
async function signIn(page:Page){
  await page.goto(url);await page.getByRole('button',{name:'Sign in with an API credential'}).click();
  await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
  await page.getByRole('button',{name:'Networks',exact:true}).click();
}
test('the network switches to its backup radio, releases the main radio and moves back',async({page})=>{
  test.setTimeout(300000);
  const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));
  await page.setViewportSize({width:1440,height:1000});
  await signIn(page);
  const card=page.getByRole('article',{name:'Home network'});
  await expect(card.locator('.badge')).toHaveText('Running');

  // The editor's reconnection section offers the backup radio and says what to expect.
  await card.getByRole('button',{name:'Edit network',exact:true}).click();
  const editor=page.getByRole('region',{name:'Network settings'});
  const policy=editor.getByRole('group',{name:'When the coordinator stops responding'});
  await expect(policy.getByRole('combobox',{name:'Then'})).toHaveValue('backup');
  await expect(policy.getByRole('combobox',{name:'Backup radio'})).toHaveValue(backup);
  await expect(policy).toContainText('may need pairing again');
  // An incomplete Zigbee 4.0 snapshot never switches by itself.
  await expect(policy).toContainText('If the latest snapshot cannot fully restore some Zigbee 4.0 devices, zeesm does not switch by itself.');
  await expect(editor.getByRole('combobox',{name:'Assigned coordinator'}).locator('option',{hasText:'Attic stick · backup for Home network'})).toHaveJSProperty('disabled',true);
  await policy.screenshot({path:'test-results/failover-editor.png'});
  await policy.getByRole('checkbox',{name:'Give the backup radio this network\'s address'}).check();
  await expect(policy).toContainText('devices reconnect by themselves');
  await expect(policy).toContainText('Saving asks for confirmation');
  await policy.screenshot({path:'test-results/failover-editor-takeover.png'});
  // Saving it is asked first in the standard dialog; Cancel sends nothing.
  const posts:string[]=[];const record=(r:Request)=>{if(r.method()==='POST'&&new URL(r.url()).pathname==='/api/v1/operations')posts.push(r.postData()??'')};
  page.on('request',record);
  await editor.getByRole('button',{name:'Validate settings',exact:true}).click();await editor.getByRole('button',{name:'Save network',exact:true}).click();
  const takeover=page.getByRole('alertdialog',{name:'Give the backup radio this network\'s address?',exact:true});
  await expect(takeover).toContainText('the address can be written only once');
  await page.screenshot({path:'test-results/failover-editor-takeover-confirm.png',fullPage:true});
  await takeover.getByRole('button',{name:'Cancel',exact:true}).click();await expect(takeover).toHaveCount(0);
  page.off('request',record);expect(posts).toEqual([]);
  await policy.getByRole('checkbox',{name:'Give the backup radio this network\'s address'}).uncheck();
  // Keeping on trying forever leaves no point to switch at.
  await policy.getByRole('combobox',{name:'Keep trying for'}).selectOption({label:'Keep trying'});
  await expect(policy.getByRole('combobox',{name:'Then'})).toHaveValue('stop');
  await expect(policy.getByRole('combobox',{name:'Then'})).toBeDisabled();
  await expect(policy).toContainText('Choose how long to keep trying to use a backup radio.');
  await policy.screenshot({path:'test-results/failover-editor-keep-trying.png'});
  await editor.getByRole('button',{name:'Close editor'}).click();

  // Without a snapshot the switch is refused and nothing is written to the backup radio.
  await stopMain();
  const failure=card.getByRole('alert').filter({hasText:'Could not switch to the backup radio'});
  await expect(failure).toBeVisible({timeout:60000});
  await expect(failure).toContainText('No snapshot');
  await page.screenshot({path:'test-results/failover-failed.png',fullPage:true});
  startMain();
  await new Promise(done=>setTimeout(done,500));
  await card.getByRole('button',{name:'Start network',exact:true}).click();
  await expect(card.locator('.badge')).toHaveText('Running',{timeout:30000});
  await snapshot();

  // The main radio stops answering: after the wait the network runs on the backup radio.
  await stopMain();
  const notice=card.getByRole('status',{name:'Backup radio'});
  await expect(notice).toContainText('Running on its backup radio Attic stick',{timeout:90000});
  await expect(card.locator('.badge')).toHaveText('Running',{timeout:30000});
  await expect(notice).toContainText('The main radio has not answered since.');
  await expect(notice).toContainText('If some devices stop reporting, pair them again.');
  await expect(notice.getByRole('button',{name:'Move back to the main radio'})).toBeDisabled();
  await expect(card).toContainText('Attic stick · backup radio');
  await page.screenshot({path:'test-results/failover-running.png',fullPage:true});

  // The main radio answers again: its older copy is stopped, not erased, and moving back is offered.
  startMain();
  await expect(notice).toContainText('The main radio answers again. zeesm stopped its older copy of the network',{timeout:90000});
  const moveBack=notice.getByRole('button',{name:'Move back to the main radio'});
  await expect(moveBack).toBeEnabled();
  await page.screenshot({path:'test-results/failover-main-back.png',fullPage:true});

  // Moving back replaces that copy and erases the backup radio, so it is asked first.
  await moveBack.click();
  const question=page.getByRole('alertdialog',{name:'Move Home network back to the main radio?'});
  await expect(question).toContainText('This cannot be undone.');
  await expect(question).toContainText('some may need pairing again');
  await page.screenshot({path:'test-results/failover-move-back-question.png',fullPage:true});
  await question.getByRole('button',{name:'Move back',exact:true}).click();
  await expect(card.getByRole('status',{name:'Backup radio'})).toHaveCount(0,{timeout:60000});
  await expect(card.locator('.badge')).toHaveText('Running',{timeout:30000});
  await expect(card).toContainText('Hallway SLZB');
  expect((await current()).on_backup).toBeNull();
  await page.screenshot({path:'test-results/failover-moved-back.png',fullPage:true});
  await page.setViewportSize({width:390,height:844});
  expect(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth)).toBe(true);
  expect(errors).toEqual([]);
});
