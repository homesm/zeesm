import {test,expect} from '@playwright/test';
import {spawn,type ChildProcess} from 'node:child_process';
import {mkdtemp,writeFile,rm} from 'node:fs/promises';
import {join,resolve} from 'node:path';
import {tmpdir} from 'node:os';
import {randomBytes} from 'node:crypto';
import {stopChildren} from './processes';
// Creation on an Ember emulator that already holds another network: nothing is erased until confirmed.
const network='9e2c4a71-3b5d-4f60-8a1e-2c7d9b0f4e81',url='http://127.0.0.1:18874';
const token=randomBytes(32).toString('hex');let dir='';const children:ChildProcess[]=[];
test.beforeAll(async()=>{
  test.setTimeout(60000);
  dir=await mkdtemp(join(tmpdir(),'zeesm-erase-create-ui-'));await writeFile(join(dir,'token'),token,{mode:0o600});
  children.push(spawn('../target/debug/zeesm-ezsp-emulator',['--listen','127.0.0.1:19174','--no-network','--restore-mode','occupied'],{stdio:'inherit'}));
  await writeFile(join(dir,'config.toml'),`data_dir=${JSON.stringify(join(dir,'data'))}\n[device_setup]\nenabled=false\n[api]\nunix_socket=""\nlisten="127.0.0.1:18874"\ntoken_file=${JSON.stringify(join(dir,'token'))}\n[ui]\nenabled=true\nassets_dir=${JSON.stringify(resolve('dist'))}\n[[networks]]\nid="${network}"\nname="Kitchen network"\nbackend="ember"\ntransport="tcp:127.0.0.1:19174"\nmode="attach"\nautostart=false\n`);
  children.push(spawn('../target/debug/zeesm',['serve','--config',join(dir,'config.toml')],{stdio:'inherit'}));
  await expect.poll(async()=>{try{return(await(await fetch(`${url}/api/v1/networks/${network}`,{headers:{Authorization:'Bearer '+token}})).json()).state}catch{return ''}},{timeout:30000}).toBe('stopped');
});
test.afterAll(async()=>{await stopChildren(children);if(dir)await rm(dir,{recursive:true,force:true})});
test('ask before erasing another network from the coordinator, then erase and create',async({page})=>{
  test.setTimeout(90000);
  const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));await page.setViewportSize({width:1440,height:1100});
  await page.goto(url);await page.getByRole('button',{name:'Sign in with an API credential'}).click();await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
  await page.getByRole('button',{name:'Networks',exact:true}).click();await page.getByRole('button',{name:'Create network',exact:true}).click();
  const screen=page.getByRole('region',{name:'Network creation',exact:true});await screen.getByRole('combobox',{name:'Zigbee channel',exact:true}).selectOption('20');
  await screen.getByRole('button',{name:'Review creation',exact:true}).click();
  await page.getByRole('alertdialog',{name:'Create Kitchen network?',exact:true}).getByRole('button',{name:'Create on blank coordinator',exact:true}).click();
  const question=screen.getByRole('group',{name:'This coordinator holds another Zigbee network',exact:true});
  await expect(question).toContainText('was used for another Zigbee network. To use it for Kitchen network, the settings of that other network will be erased from the coordinator.');
  await expect(question.getByRole('button',{name:'Erase the coordinator and create the network',exact:true})).toBeEnabled();
  // Keeping the other network leaves the coordinator untouched and closes the question.
  await question.getByRole('button',{name:'Keep the other network',exact:true}).click();await expect(question).toHaveCount(0);
  await expect(screen.getByRole('heading',{name:'Network created',exact:true})).toHaveCount(0);
  await page.screenshot({path:'test-results/erase-create-kept.png',fullPage:true});
  await screen.getByRole('button',{name:'Review creation',exact:true}).click();await page.getByRole('alertdialog',{name:'Create Kitchen network?',exact:true}).getByRole('button',{name:'Create on blank coordinator',exact:true}).click();
  // Erasing is asked once more in the standard dialog before anything is written.
  await question.getByRole('button',{name:'Erase the coordinator and create the network',exact:true}).click();
  const dialog=page.getByRole('alertdialog',{name:'Erase the coordinator?',exact:true});
  await expect(dialog).toContainText('The other Zigbee network is erased from');
  await expect(dialog).toContainText('This cannot be undone.');
  await page.screenshot({path:'test-results/erase-create-confirm.png',fullPage:true});
  await dialog.getByRole('button',{name:'Erase the coordinator and create the network',exact:true}).click();
  await expect(screen.getByRole('heading',{name:'Network created',exact:true})).toBeVisible({timeout:60000});
  await expect(screen.getByRole('definition').filter({hasText:/^20$/})).toBeVisible();
  await page.screenshot({path:'test-results/erase-create-ready.png',fullPage:true});
  await screen.getByRole('button',{name:'Back to networks',exact:true}).click();
  const card=page.getByRole('article',{name:'Kitchen network',exact:true});await card.getByRole('button',{name:'Start network',exact:true}).click();await expect(card.locator('.badge')).toHaveText('Running');
  expect(errors).toEqual([]);
});
