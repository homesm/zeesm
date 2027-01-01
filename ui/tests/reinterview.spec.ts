import {test,expect} from '@playwright/test';
import {spawn,ChildProcess} from 'node:child_process';
import {mkdtemp,writeFile,rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {randomBytes} from 'node:crypto';

test('failed device interview preserves metadata, reports the failure and allows retry',async({page})=>{
  const dir=await mkdtemp(join(tmpdir(),'zeesm-interview-ui-')),children:ChildProcess[]=[];
  const token=randomBytes(32).toString('hex'),url='http://127.0.0.1:18793';
  try{
    await writeFile(join(dir,'token'),token,{mode:0o600});
    await writeFile(join(dir,'config.toml'),`schema_version=1\ndata_dir=${JSON.stringify(join(dir,'data'))}\n[api]\nunix_socket=""\nlisten="127.0.0.1:18793"\ntoken_file=${JSON.stringify(join(dir,'token'))}\n[ui]\nenabled=true\nassets_dir=${JSON.stringify(resolve('dist'))}\n[[networks]]\nid="fdc49662-98a4-47ed-a3ed-8dbd045c3e2d"\nname="Interview fixture"\nbackend="emulator"\ntransport="tcp:127.0.0.1:19093"\nmode="attach"\n`);
    children.push(spawn('../target/debug/zeesm-emulator',['--listen','127.0.0.1:19093','--interview-result-mode','wrong-device','--delay-ms','250'],{stdio:'inherit'}));
    children.push(spawn('../target/debug/zeesm',['serve','--config',join(dir,'config.toml')],{stdio:'inherit'}));
    for(let i=0;i<100;i++){try{const r=await fetch(`${url}/api/v1/resources`,{headers:{Authorization:`Bearer ${token}`}});if((await r.json()).items?.length===2)break;}catch{}await new Promise(r=>setTimeout(r,100));}
    const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));
    await page.goto(url);await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential').fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
    // The interview is in the device page's Maintenance view.
    await page.getByRole('button',{name:'Emulated switch',exact:true}).click();await page.getByRole('group',{name:'Views of Emulated switch'}).getByRole('button',{name:'Maintenance',exact:true}).click();
    const interview=page.getByRole('region',{name:'Device interview'});
    for(let i=0;i<2;i++){
      await interview.getByRole('button',{name:'Re-interview',exact:true}).click();await interview.getByRole('button',{name:'Keep name, groups and settings',exact:true}).click();
      await expect(interview.getByRole('alert')).toHaveText('interview descriptor does not match the requested device');
      await expect(interview.getByText('1.2.3',{exact:true})).toBeVisible();
      await expect(interview.getByRole('button',{name:'Re-interview',exact:true})).toBeEnabled();
    }
    await page.setViewportSize({width:390,height:844});expect(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth)).toBe(true);
    await page.screenshot({path:'test-results/interview-failure-mobile.png',fullPage:true});expect(errors).toEqual([]);
  }finally{
    for(const child of children.reverse())await new Promise<void>(done=>{if(child.exitCode!==null){done();return}child.once('exit',()=>done());child.kill('SIGTERM')});
    await rm(dir,{recursive:true,force:true});
  }
});
