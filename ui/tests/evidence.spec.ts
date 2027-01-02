import {test,expect} from '@playwright/test';
import {spawn,ChildProcess} from 'node:child_process';
import {mkdtemp,writeFile,rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {randomBytes} from 'node:crypto';
import {stopChildren} from './processes';

for(const mode of ['normal','mismatch','unrelated'])test(`operation evidence distinguishes ${mode} observations`,async({page})=>{
 const dir=await mkdtemp(join(tmpdir(),'zeesm-evidence-ui-'));const token=randomBytes(32).toString('hex');const children:ChildProcess[]=[];const url='http://127.0.0.1:18796';
 try{
  await writeFile(join(dir,'token'),token,{mode:0o600});
  await writeFile(join(dir,'config.toml'),`schema_version=1\ndata_dir=${JSON.stringify(join(dir,'data'))}\n[api]\nunix_socket=""\nlisten="127.0.0.1:18796"\ntoken_file=${JSON.stringify(join(dir,'token'))}\n[ui]\nenabled=true\nassets_dir=${JSON.stringify(resolve('dist'))}\n[[networks]]\nid="fdc49662-98a4-47ed-a3ed-8dbd045c3e2d"\nname="Test network"\nbackend="emulator"\ntransport="tcp:127.0.0.1:19097"\nmode="attach"\n`);
  children.push(spawn('../target/debug/zeesm-emulator',['--listen','127.0.0.1:19097','--completion-report-mode',mode],{stdio:'inherit'}));
  children.push(spawn('../target/debug/zeesm',['serve','--config',join(dir,'config.toml')],{stdio:'inherit'}));
  await expect.poll(async()=>{try{return(await(await fetch(`${url}/api/v1/resources`,{headers:{Authorization:`Bearer ${token}`}})).json()).items?.length}catch{return 0}}).toBe(2);
  await page.goto(url);await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential').fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();await page.getByRole('button',{name:'Turn Emulated switch on',exact:true}).click();
  // The page's own message follows the same confirmation once the command finishes.
  await expect(page.locator('main .feedback')).toHaveText(mode==='normal'?'Done. The device reports the new state.':mode==='mismatch'?'The device answered, but it reports a different state than requested.':'Done. The device confirmed the command.');
  await page.getByRole('button',{name:'Diagnostics',exact:true}).click();await page.getByRole('button',{name:'Operations',exact:true}).click();const row=page.getByRole('row').filter({has:page.getByRole('cell',{name:'switch.set',exact:true})});await expect(row.getByText('succeeded',{exact:true})).toBeVisible();await expect(row.getByText('Device response',{exact:true})).toBeVisible();
  if(mode==='normal')await expect(row.getByText('State matches request',{exact:true})).toBeVisible();
  else if(mode==='mismatch'){await expect(row.getByText('State differs from request',{exact:true})).toBeVisible();await row.getByText('Observed values',{exact:true}).click();await expect(row.getByText('on: false (differs from request)',{exact:true})).toBeVisible();}
  else{await expect(row.getByText('State matches request',{exact:true})).toHaveCount(0);await expect(row.getByText('Observed values',{exact:true})).toHaveCount(0);}
  await page.setViewportSize({width:390,height:844});expect(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth)).toBeTruthy();await page.screenshot({path:`test-results/evidence-${mode}.png`,fullPage:true});
 }finally{await stopChildren(children);await rm(dir,{recursive:true,force:true});}
});
