import {test,expect} from '@playwright/test';
import {spawn,type ChildProcess} from 'node:child_process';
import {mkdtemp,writeFile,readFile,rm} from 'node:fs/promises';
import {join,resolve} from 'node:path';
import {tmpdir} from 'node:os';
import {randomBytes} from 'node:crypto';
import {stopChildren} from './processes';
// A running network must be stopped first; a stopped, unassigned one is removed after one plain confirmation.
const kitchen='3f0c6b2e-8d41-4c7a-9e55-1b2a3c4d5e6f',old='7a1d9c3e-5b2f-4e60-8c71-0d2e4f6a8b9c',url='http://127.0.0.1:18876';
const token=randomBytes(32).toString('hex');let dir='';const children:ChildProcess[]=[];
const headers={Authorization:'Bearer '+token};
test.beforeAll(async()=>{
  test.setTimeout(60000);
  dir=await mkdtemp(join(tmpdir(),'zeesm-network-remove-ui-'));await writeFile(join(dir,'token'),token,{mode:0o600});
  children.push(spawn('../target/debug/zeesm-emulator',['--listen','127.0.0.1:19176','--network-id',kitchen],{stdio:'inherit'}));
  await writeFile(join(dir,'config.toml'),`schema_version=1\ndata_dir=${JSON.stringify(join(dir,'data'))}\n[backup]\nautomatic_refresh=false\n[device_setup]\nenabled=false\n[api]\nunix_socket=""\nlisten="127.0.0.1:18876"\ntoken_file=${JSON.stringify(join(dir,'token'))}\n[ui]\nenabled=true\nassets_dir=${JSON.stringify(resolve('dist'))}\n[[networks]]\nid="${kitchen}"\nname="Kitchen network"\nbackend="emulator"\ntransport="tcp:127.0.0.1:19176"\nmode="attach"\n[[networks]]\nid="${old}"\nname="Ultima3 ZNP network"\nmode="attach"\nautostart=false\n`);
  children.push(spawn('../target/debug/zeesm',['serve','--config',join(dir,'config.toml')],{stdio:'inherit'}));
  await expect.poll(async()=>{try{return(await(await fetch(`${url}/api/v1/networks/${kitchen}`,{headers})).json()).state}catch{return ''}},{timeout:30000}).toBe('ready');
});
test.afterAll(async()=>{await stopChildren(children);if(dir)await rm(dir,{recursive:true,force:true})});
test('remove a stopped network after one confirmation; a running one asks to stop first',async({page})=>{
  test.setTimeout(60000);
  const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));await page.setViewportSize({width:1440,height:1100});
  await page.goto(url);await page.getByRole('button',{name:'Sign in with an API credential'}).click();await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
  await page.getByRole('button',{name:'Networks',exact:true}).click();
  const running=page.getByRole('article',{name:'Kitchen network',exact:true});await expect(running.locator('.badge')).toHaveText('Running');
  await running.getByRole('button',{name:'Remove network',exact:true}).click();
  const busy=running.getByRole('group',{name:'Remove Kitchen network',exact:true});
  await expect(busy).toContainText('Stop Kitchen network before removing it.');
  await expect(busy.getByRole('button',{name:'Remove network',exact:true})).toHaveCount(0);
  await busy.screenshot({path:'test-results/network-remove-running.png'});
  await busy.getByRole('button',{name:'Keep network',exact:true}).click();await expect(busy).toHaveCount(0);

  const card=page.getByRole('article',{name:'Ultima3 ZNP network',exact:true});await expect(card.locator('.badge')).toHaveText('Stopped');
  await card.getByRole('button',{name:'Remove network',exact:true}).click();
  const removal=card.getByRole('group',{name:'Remove Ultima3 ZNP network',exact:true});
  await expect(removal).toContainText('No coordinator radio is changed.');
  await expect(removal.getByRole('checkbox',{name:'Keep encrypted backup downloads until they expire'})).toBeChecked();
  await card.screenshot({path:'test-results/network-remove-choices.png'});
  // Keeping the network changes nothing.
  await removal.getByRole('button',{name:'Keep network',exact:true}).click();await expect(removal).toHaveCount(0);
  expect((await(await fetch(`${url}/api/v1/networks/${old}`,{headers})).json()).name).toBe('Ultima3 ZNP network');
  // Remove network asks in the standard dialog; Cancel there changes nothing either.
  await card.getByRole('button',{name:'Remove network',exact:true}).click();
  await removal.getByRole('button',{name:'Remove network',exact:true}).click();
  const dialog=page.getByRole('alertdialog',{name:'Remove Ultima3 ZNP network?',exact:true});
  await expect(dialog).toContainText('This deletes Ultima3 ZNP network from zeesm: its devices, groups, bindings, scenes, settings, history and saved coordinator snapshots. This cannot be undone.');
  await page.screenshot({path:'test-results/network-remove-confirm.png',fullPage:true});
  await dialog.getByRole('button',{name:'Cancel',exact:true}).click();await expect(dialog).toHaveCount(0);
  expect((await(await fetch(`${url}/api/v1/networks/${old}`,{headers})).json()).name).toBe('Ultima3 ZNP network');
  await removal.getByRole('button',{name:'Remove network',exact:true}).click();
  await dialog.getByRole('button',{name:'Remove network',exact:true}).click();
  await expect(card).toHaveCount(0,{timeout:15000});
  await expect(running).toBeVisible();
  await page.screenshot({path:'test-results/network-remove-done.png',fullPage:true});
  expect((await fetch(`${url}/api/v1/networks/${old}`,{headers})).status).toBe(404);
  const ops=(await(await fetch(`${url}/api/v1/operations`,{headers})).json()).items.filter((o:any)=>o.action==='network.remove');
  expect(ops.map((o:any)=>[o.status,o.result?.encrypted_exports_kept])).toEqual([['succeeded',true]]);
  expect(await readFile(join(dir,'config.toml'),'utf8')).not.toContain(old);
  expect(errors).toEqual([]);
});
