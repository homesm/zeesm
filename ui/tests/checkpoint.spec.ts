import {test,expect} from '@playwright/test';
import {spawn,type ChildProcess} from 'node:child_process';
import {mkdtemp,writeFile,rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {randomBytes} from 'node:crypto';
import {stopChildren} from './processes';
const children:ChildProcess[]=[],token=randomBytes(32).toString('hex'),url='http://127.0.0.1:18839';
const ids=['fdc49662-98a4-47ed-a3ed-8dbd045c3e2d','238c6b73-b77d-4a51-bd71-4f8812954fbf','5b0e7a2c-3d41-4f6e-9a8b-2c1d0e9f7a63'];let directory='';
test.beforeAll(async()=>{
 directory=await mkdtemp(join(tmpdir(),'zeesm-checkpoint-ui-'));await writeFile(join(directory,'token'),token,{mode:0o600});
 const config=['schema_version=1','data_dir='+JSON.stringify(join(directory,'data')),'[api]','unix_socket=""','listen="127.0.0.1:18839"','token_file='+JSON.stringify(join(directory,'token')),'[ui]','enabled=true','assets_dir='+JSON.stringify(resolve('dist'))];
 // The garage's captures take longer than the Stop below allows, so Stop hands them on.
 const networks=[['Living room network','8','1500','normal'],['Workshop network','8','0','invalid-page'],['Garage network','2','3000','normal']];
 for(let i=0;i<networks.length;i++){
  const address='127.0.0.1:'+(19139+i),[name,devices,delay,mode]=networks[i];
  config.push('[[networks]]','id='+JSON.stringify(ids[i]),'name='+JSON.stringify(name),'backend="emulator"','transport='+JSON.stringify('tcp:'+address),'mode="attach"');
  children.push(spawn('../target/debug/zeesm-emulator',['--listen',address,'--network-id',ids[i],'--devices',devices,'--backup-delay-ms',delay,'--backup-mode',mode],{stdio:'inherit'}));
 }
 await writeFile(join(directory,'config.toml'),config.join('\n'));
 children.push(spawn('../target/debug/zeesm',['serve','--config',join(directory,'config.toml')],{stdio:'inherit'}));
 await expect.poll(async()=>{try{return (await(await fetch(url+'/api/v1/resources',{headers:{Authorization:'Bearer '+token}})).json()).items?.length}catch{return 0}}).toBe(18);
});
test.afterAll(async()=>{await stopChildren(children);if(directory)await rm(directory,{recursive:true,force:true})});
test('checkpoint capture shows progress, saved evidence and actionable failure while the neighbor stays ready',async({page})=>{
 const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));await page.setViewportSize({width:1440,height:1050});
 await page.goto(url);await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();await page.getByRole('button',{name:'Networks',exact:true}).click();
 const living=page.getByRole('article',{name:'Living room network'}),workshop=page.getByRole('article',{name:'Workshop network'});
 await living.getByRole('button',{name:'Stop network',exact:true}).click();await expect(living.getByRole('status')).toContainText('Capturing the recovery checkpoint');await expect(living.getByRole('button',{name:'Start network',exact:true})).toBeDisabled();
 await expect(workshop.locator('.badge')).toHaveText('Running');await page.screenshot({path:'test-results/checkpoint-progress.png',fullPage:true});
 await expect(living.getByLabel('Recovery checkpoint')).toContainText('Coordinator snapshot saved');await expect(page.getByText('Network stopped. Coordinator snapshot saved.',{exact:true})).toBeVisible();await page.screenshot({path:'test-results/checkpoint-saved.png',fullPage:true});
 await workshop.getByRole('button',{name:'Stop network',exact:true}).click();await expect(workshop.getByRole('alert')).toContainText('checkpoint could not be captured');await expect(workshop.getByLabel('Recovery checkpoint')).toContainText('was not saved');
 await expect(workshop.getByRole('button',{name:'Start network',exact:true})).toBeEnabled();await page.screenshot({path:'test-results/checkpoint-failure.png',fullPage:true});
 // A Stop whose capture misses its window: the network is down at once and its capture
 // continues, shown on the card until the snapshot is saved.
 const garage=page.getByRole('article',{name:'Garage network'}),headers={Authorization:'Bearer '+token,'content-type':'application/json'};
 const revision=(await(await fetch(url+'/api/v1/networks/'+ids[2],{headers})).json()).revision;
 const stop=await fetch(url+'/api/v1/operations',{method:'POST',headers,body:JSON.stringify({request_id:crypto.randomUUID(),admit_before:new Date(Date.now()+30000).toISOString(),target:{kind:'network',id:ids[2]},action:'network.stop',arguments:{},timeout_ms:1500,expected_revision:revision})});
 expect(stop.status).toBe(202);
 await expect(garage.getByRole('status')).toContainText('Saving the recovery checkpoint',{timeout:10000});await expect(garage.locator('.badge')).toHaveText('Stopped');
 await expect(garage.getByRole('button',{name:'Start network',exact:true})).toBeEnabled();await page.screenshot({path:'test-results/checkpoint-follow-up.png',fullPage:true});
 await expect(garage.getByLabel('Recovery checkpoint')).toContainText('Coordinator snapshot saved',{timeout:15000});await expect(garage.getByText('Saving the recovery checkpoint')).toHaveCount(0);await expect(garage.getByRole('alert')).toHaveCount(0);
 await page.setViewportSize({width:390,height:844});expect(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth)).toBe(true);await page.screenshot({path:'test-results/checkpoint-mobile.png',fullPage:true});expect(errors).toEqual([]);
});
