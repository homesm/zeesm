import { test,expect } from '@playwright/test';
import { spawn,spawnSync,ChildProcess } from 'node:child_process';
import { mkdtemp,writeFile,readFile,rm } from 'node:fs/promises';
import { createServer,Server } from 'node:http';
import { tmpdir } from 'node:os';
import { join,resolve } from 'node:path';
import { randomBytes } from 'node:crypto';
import {stopChildren} from './processes';

// Packs are generated from ui/i18n/packs and offered by a local source, like a release host.
let children:ChildProcess[]=[];let dir='';let source:Server;const token=randomBytes(32).toString('hex');const url='http://127.0.0.1:18791';
test.beforeAll(async()=>{
  const generated=spawnSync(process.execPath,['scripts/i18n.mjs','index'],{encoding:'utf8'});expect(generated.status,generated.stderr).toBe(0);
  source=createServer(async(request,response)=>{const name=(request.url||'').replace(/^\/packs\//,'');if(!/^[A-Za-z-]+\.json$/.test(name)){response.writeHead(404).end();return;}try{response.writeHead(200,{'content-type':'application/json'}).end(await readFile(join('dist-languages',name)));}catch{response.writeHead(404).end();}});
  await new Promise<void>(done=>source.listen(19181,'127.0.0.1',done));
  dir=await mkdtemp(join(tmpdir(),'zeesm-languages-'));await writeFile(join(dir,'token'),token,{mode:0o600});
  await writeFile(join(dir,'config.toml'),`schema_version=1\ndata_dir=${JSON.stringify(join(dir,'data'))}\n[api]\nunix_socket=""\nlisten="127.0.0.1:18791"\ntoken_file=${JSON.stringify(join(dir,'token'))}\n[ui]\nenabled=true\nassets_dir=${JSON.stringify(resolve('dist'))}\nlanguage_packs_url="http://127.0.0.1:19181/packs/"\n[[networks]]\nid="fdc49662-98a4-47ed-a3ed-8dbd045c3e2d"\nname="Living room network"\nbackend="emulator"\ntransport="tcp:127.0.0.1:19182"\nmode="attach"\n`);
  children.push(spawn('../target/debug/zeesm-emulator',['--listen','127.0.0.1:19182'],{stdio:'inherit'}));
  children.push(spawn('../target/debug/zeesm',['serve','--config',join(dir,'config.toml')],{stdio:'inherit'}));
  for(let i=0;i<100;i++){try{const response=await fetch(`${url}/api/v1/resources`,{headers:{Authorization:`Bearer ${token}`}});const body=await response.json();if(body.items?.length===2)return;}catch{}await new Promise(r=>setTimeout(r,100));}throw Error('daemon startup timed out');
});
test.afterAll(async()=>{await stopChildren(children);source?.close();if(dir)await rm(dir,{recursive:true,force:true})});

test('installing a language pack translates the UI, its formats and sign-in, and removal returns to English',async({page})=>{
  test.setTimeout(90000);
  const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));
  await page.goto(url);await expect(page.getByLabel('Language',{exact:true})).toHaveCount(0);
  await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential').fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
  await page.getByRole('button',{name:'Configuration',exact:true}).click();
  const languages=page.getByRole('region',{name:'Interface languages'});
  for(const name of ['Deutsch','Français','Nederlands','Italiano','Español','Português','简体中文'])await expect(languages.getByRole('button',{name:`Install ${name}`,exact:true})).toBeVisible();
  await expect(languages.getByText('Reviewed translation').first()).toBeVisible();
  await page.screenshot({path:'test-results/languages-available.png',fullPage:true});
  await languages.getByRole('button',{name:'Install Deutsch',exact:true}).click();await expect(languages.getByRole('status')).toContainText('Deutsch installed.');
  await languages.getByRole('button',{name:'Install 简体中文',exact:true}).click();await expect(languages.getByRole('status')).toContainText('简体中文 installed.');
  await expect(languages.getByRole('button',{name:'Remove Deutsch',exact:true})).toBeVisible();

  // Switching applies the pack everywhere, including locale number and date formats.
  await page.getByLabel('Language',{exact:true}).selectOption('de');
  await expect(page.locator('html')).toHaveAttribute('lang','de');
  await page.getByRole('button',{name:'Geräte',exact:true}).click();
  await expect(page.getByRole('heading',{name:'Geräte',exact:true})).toBeVisible();
  await expect(page.getByPlaceholder('Geräte, Modelle oder Hersteller suchen')).toBeVisible();
  await expect(page.getByText('21,5',{exact:false}).first()).toBeVisible();
  await page.screenshot({path:'test-results/languages-german.png',fullPage:true});
  await page.getByRole('button',{name:'Netzwerke',exact:true}).click();await expect(page.getByRole('heading',{name:'Netzwerke',exact:true})).toBeVisible();
  await page.screenshot({path:'test-results/languages-german-networks.png',fullPage:true});

  // The choice persists in this browser and also translates sign-in.
  await page.reload();await expect(page.getByRole('heading',{name:'Netzwerke',exact:true})).toBeVisible();
  await page.getByRole('button',{name:'Abmelden',exact:true}).click();
  await expect(page.getByRole('heading',{name:'Gateway einrichten',exact:true})).toBeVisible();
  await page.screenshot({path:'test-results/languages-german-sign-in.png',fullPage:true});
  await page.getByLabel('Sprache',{exact:true}).selectOption('zh-Hans');await expect(page.locator('html')).toHaveAttribute('lang','zh-Hans-CN');
  await page.screenshot({path:'test-results/languages-chinese-sign-in.png',fullPage:true});
  await page.getByRole('button',{name:'使用 API 凭据登录'}).click();await page.getByLabel('API 凭据').fill(token);await page.getByRole('button',{name:'连接',exact:true}).click();
  // Sign-in reopens the addressed view (Networks); the device list is one click away.
  await page.getByRole('button',{name:'设备',exact:true}).click();
  await expect(page.getByRole('heading',{name:'设备',exact:true})).toBeVisible();await expect(page.getByRole('button',{name:'Emulated switch',exact:true})).toBeVisible();
  await page.screenshot({path:'test-results/languages-chinese.png',fullPage:true});

  // Removing the selected pack falls back to English after reload.
  const removed=await page.evaluate(async()=>{const session=await(await fetch('/api/v1/session')).json();return (await fetch('/api/v1/ui/languages/zh-Hans',{method:'DELETE',headers:{'X-CSRF-Token':session.csrf_token}})).status;});
  expect(removed).toBe(200);
  await page.reload();await expect(page.getByRole('heading',{name:'Devices',exact:true})).toBeVisible();await expect(page.locator('html')).toHaveAttribute('lang','en');
  expect(errors).toEqual([]);
});
