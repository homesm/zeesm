import {test,expect} from '@playwright/test';
import {spawn,type ChildProcess} from 'node:child_process';
import {mkdtemp,writeFile,rm} from 'node:fs/promises';
import {join,resolve} from 'node:path';
import {tmpdir} from 'node:os';
import {randomBytes} from 'node:crypto';
import {stopChildren} from './processes';
// A new network takes the radio of a running network: it is asked, stopped with a backup, unassigned,
// and the radio's old network is erased only after the creation confirmation.
const garden='4c1d8e2a-7b3f-4a95-9e61-0d2f8c7b5a13',url='http://127.0.0.1:18893';
const radio='3f0b7c0e-2a51-4f0c-9d8e-6b1c2a7e5a01',spare='3f0b7c0e-2a51-4f0c-9d8e-6b1c2a7e5a02';
const token=randomBytes(32).toString('hex');let dir='';const children:ChildProcess[]=[];
const headers={Authorization:'Bearer '+token};
test.beforeAll(async()=>{
  test.setTimeout(60000);
  dir=await mkdtemp(join(tmpdir(),'zeesm-radio-takeover-ui-'));await writeFile(join(dir,'token'),token,{mode:0o600});
  children.push(spawn('../target/debug/zeesm-ezsp-emulator',['--listen','127.0.0.1:19193','--no-network','--restore-mode','occupied'],{stdio:'inherit'}));
  await writeFile(join(dir,'config.toml'),[`data_dir=${JSON.stringify(join(dir,'data'))}`,'[device_setup]','enabled=false','[backup]','automatic_refresh=false',
    '[api]','unix_socket=""','listen="127.0.0.1:18893"',`token_file=${JSON.stringify(join(dir,'token'))}`,'[ui]','enabled=true',`assets_dir=${JSON.stringify(resolve('dist'))}`,
    '[[coordinators]]','id="9d3c5e70-1f2a-4b8c-8d6e-5a4b3c2d1e0f"','name="SLZB-Ultima3"',
    '[[coordinators.radios]]',`id="${radio}"`,'name="Silicon Labs Ember"','backend="ember"','transport="tcp:127.0.0.1:19193"',
    '[[coordinators.radios]]',`id="${spare}"`,'name="TI ZNP"','backend="znp"','transport="tcp:127.0.0.1:19194"',
    '[[networks]]',`id="${garden}"`,'name="Garden"',`coordinator_id="${radio}"`,'mode="attach"','autostart=true'].join('\n')+'\n');
  children.push(spawn('../target/debug/zeesm',['serve','--config',join(dir,'config.toml')],{stdio:'inherit'}));
  await expect.poll(async()=>{try{return(await(await fetch(`${url}/api/v1/networks/${garden}`,{headers})).json()).state}catch{return ''}},{timeout:30000}).toBe('ready');
});
test.afterAll(async()=>{await stopChildren(children);if(dir)await rm(dir,{recursive:true,force:true})});
test('take the radio of a running network for a new network after confirmation',async({page})=>{
  test.setTimeout(120000);
  const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));await page.setViewportSize({width:1440,height:1300});
  await page.goto(url);await page.getByRole('button',{name:'Sign in with an API credential'}).click();await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
  await page.getByRole('button',{name:'Networks',exact:true}).click();await page.getByRole('button',{name:'Add network',exact:true}).click();
  const editor=page.getByRole('region',{name:'Network settings',exact:true});
  await editor.getByLabel('Network name',{exact:true}).fill('Kitchen');
  const picker=editor.getByRole('combobox',{name:'Assigned coordinator',exact:true});
  // Every radio is offered and says which network uses it.
  await expect(picker.locator('option')).toHaveText(['No coordinator — keep stopped','SLZB-Ultima3 · Silicon Labs Ember · used by Garden (running)','SLZB-Ultima3 · TI ZNP · not in use']);
  await expect(picker.locator(`option[value="${radio}"]`)).toBeEnabled();
  await picker.selectOption(radio);
  const dialog=editor.getByRole('alertdialog',{name:'Use a radio from another network?',exact:true});
  await expect(dialog.getByRole('heading')).toHaveText('This radio is used by Garden');
  await expect(dialog).toContainText('SLZB-Ultima3 · Silicon Labs Ember is used by Garden, which is running. If you use it for Kitchen:');
  await expect(dialog).toContainText('Garden is stopped first. Its backup is saved as it stops.');
  await expect(dialog).toContainText('Garden gives up this radio. It keeps its devices and settings, but it cannot start until it has a radio again.');
  await expect(dialog).toContainText('When you create Kitchen on this radio, the network stored on the radio is erased.');
  await expect(picker).toHaveValue('');
  await page.screenshot({path:'test-results/radio-takeover-ask.png',fullPage:true});
  // Keeping the radio with Garden changes nothing.
  await dialog.getByRole('button',{name:'Keep it with Garden',exact:true}).click();await expect(dialog).toHaveCount(0);
  await expect(picker).toHaveValue('');await expect(page.getByRole('article',{name:'Garden',exact:true}).locator('.badge')).toHaveText('Running');
  await picker.selectOption(radio);await dialog.getByRole('button',{name:'Use this radio for Kitchen',exact:true}).click();
  await expect(dialog).toHaveCount(0,{timeout:60000});await expect(picker).toHaveValue(radio);
  await expect(editor.getByRole('note')).toHaveText('When you save, Garden gives up this radio and stays stopped until it has a radio again.');
  await expect(picker.locator(`option[value="${radio}"]`)).toHaveText('SLZB-Ultima3 · Silicon Labs Ember · used by Garden (stopped)');
  const operations=(await(await fetch(url+'/api/v1/operations',{headers})).json()).items;
  expect(operations.find((o:any)=>o.action==='network.stop'&&o.target.id===garden)?.result?.checkpoint_refresh).toBe('saved');
  await page.screenshot({path:'test-results/radio-takeover-accepted.png',fullPage:true});
  await editor.getByRole('button',{name:'Validate settings',exact:true}).click();await editor.getByRole('button',{name:'Save network',exact:true}).click();
  await expect(editor.getByRole('status')).toContainText('succeeded');await editor.getByRole('button',{name:'Close editor',exact:true}).click();
  const gardenCard=page.getByRole('article',{name:'Garden',exact:true}),kitchen=page.getByRole('article',{name:'Kitchen',exact:true});
  await expect(gardenCard).toContainText('CoordinatorUnassigned');await expect(gardenCard.getByRole('button',{name:'Start network',exact:true})).toBeDisabled();
  await expect(kitchen).toContainText('SLZB-Ultima3 · Silicon Labs Ember');
  await page.screenshot({path:'test-results/radio-takeover-saved.png',fullPage:true});
  // Creating Kitchen asks before erasing Garden's network from the radio.
  await kitchen.getByRole('button',{name:'Create network',exact:true}).click();
  const screen=page.getByRole('region',{name:'Network creation',exact:true});
  await screen.getByRole('button',{name:'Review creation',exact:true}).click();await page.getByRole('alertdialog',{name:'Create Kitchen?',exact:true}).getByRole('button',{name:'Create on blank coordinator',exact:true}).click();
  await screen.getByRole('group',{name:'This coordinator holds another Zigbee network',exact:true}).getByRole('button',{name:'Erase the coordinator and create the network',exact:true}).click();
  const erase=page.getByRole('alertdialog',{name:'Erase the coordinator?',exact:true});
  await erase.getByRole('button',{name:'Erase the coordinator and create the network',exact:true}).click();
  await expect(screen.getByRole('heading',{name:'Network created',exact:true})).toBeVisible({timeout:60000});
  await screen.getByRole('button',{name:'Back to networks',exact:true}).click();
  await kitchen.getByRole('button',{name:'Start network',exact:true}).click();await expect(kitchen.locator('.badge')).toHaveText('Running');
  await expect(gardenCard.locator('.badge')).toHaveText('Stopped');
  await page.screenshot({path:'test-results/radio-takeover-created.png',fullPage:true});
  expect(errors).toEqual([]);
});
