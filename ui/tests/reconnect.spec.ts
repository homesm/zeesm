import {test,expect,type Page} from '@playwright/test';
import {spawn,type ChildProcess} from 'node:child_process';
import {mkdtemp,writeFile,rm} from 'node:fs/promises';
import {createServer,connect,type Server,type Socket} from 'node:net';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {randomBytes} from 'node:crypto';
import {stopChildren} from './processes';
const children:ChildProcess[]=[],token=randomBytes(32).toString('hex'),url='http://127.0.0.1:18861';
const network='0b6f0c52-5d0f-4c1e-9b7a-3f2d8e6a91c4';
let directory='',relay:Server,cut=false;
const open=new Set<Socket>();
// The coordinator's network link: while cut, the relay closes the open connection and
// every new one, as a coordinator that dropped off the network would.
function cutLink(){cut=true;for(const s of open)s.destroy();open.clear()}
function restoreLink(){cut=false}
const auth={headers:{Authorization:'Bearer '+token}};
async function current(){return (await(await fetch(url+'/api/v1/networks/'+network,auth)).json())}
test.beforeAll(async()=>{
  directory=await mkdtemp(join(tmpdir(),'zeesm-reconnect-ui-'));
  await writeFile(join(directory,'token'),token,{mode:0o600});
  await writeFile(join(directory,'config.toml'),[
    'schema_version=1','data_dir='+JSON.stringify(join(directory,'data')),
    '[api]','unix_socket=""','listen="127.0.0.1:18861"','token_file='+JSON.stringify(join(directory,'token')),
    '[ui]','enabled=true','assets_dir='+JSON.stringify(resolve('dist')),
    '[[networks]]','id="'+network+'"','name="Garden network"','backend="emulator"','transport="tcp:127.0.0.1:19162"','mode="attach"','reconnect_limit_seconds=20'
  ].join('\n'));
  relay=createServer(client=>{
    if(cut){client.destroy();return}
    const upstream=connect(19161,'127.0.0.1');
    const close=()=>{client.destroy();upstream.destroy();open.delete(client);open.delete(upstream)};
    for(const s of [client,upstream]){open.add(s);s.on('error',close);s.on('close',close)}
    client.pipe(upstream).pipe(client);
  });
  await new Promise<void>(done=>relay.listen(19162,'127.0.0.1',done));
  children.push(spawn('../target/debug/zeesm-emulator',['--listen','127.0.0.1:19161','--network-id',network,'--devices','3'],{stdio:'inherit'}));
  // Slow attempts every 8 seconds instead of 5 minutes (debug builds only).
  children.push(spawn('../target/debug/zeesm',['serve','--config',join(directory,'config.toml')],{stdio:'inherit',env:{...process.env,ZEESM_TEST_SLOW_RECONNECT_SECONDS:'8'}}));
  await expect.poll(async()=>{try{return (await current()).state}catch{return ''}},{timeout:20000}).toBe('ready');
});
test.afterAll(async()=>{cutLink();relay?.close();await stopChildren(children);if(directory)await rm(directory,{recursive:true,force:true})});
async function signIn(page:Page){
  await page.goto(url);await page.getByRole('button',{name:'Sign in with an API credential'}).click();
  await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
  await page.getByRole('button',{name:'Networks',exact:true}).click();
}
test('a dropped coordinator link reconnects by itself, slows down after its limit and the switch saves live',async({page})=>{
  test.setTimeout(120000);
  const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));
  await page.setViewportSize({width:1440,height:1000});
  await signIn(page);
  const card=page.getByRole('article',{name:'Garden network'});
  const toggle=card.getByRole('switch',{name:'Reconnect to the coordinator if the connection drops'});
  await expect(card.locator('.badge')).toHaveText('Running');
  await expect(card.getByText('On, slows down after 20 seconds',{exact:true})).toBeVisible();
  await expect(toggle).toBeChecked();
  await page.screenshot({path:'test-results/reconnect-ready.png',fullPage:true});

  // Lose the link: the card counts attempts and shows when the next one happens.
  cutLink();
  await expect(card.locator('.badge')).toHaveText(/^Reconnecting \(attempt [2-9]\)$/,{timeout:15000});
  await expect(card.getByLabel('Reconnection')).toContainText('Next attempt at');
  await expect(card.getByLabel('Reconnection')).toContainText('it tries every 5 minutes');
  await expect(card.getByRole('button',{name:'Stop network',exact:true})).toBeEnabled();
  await page.screenshot({path:'test-results/reconnect-progress.png',fullPage:true});
  restoreLink();
  await expect(card.locator('.badge')).toHaveText('Running',{timeout:20000});
  await expect(card.getByLabel('Reconnection')).toHaveCount(0);

  // Keep it down past the limit: attempts slow down and resume the network by themselves.
  cutLink();
  await expect(card.locator('.badge')).toHaveText(/^Retrying every 5 minutes \(attempt \d+\)$/,{timeout:40000});
  await expect(card.getByLabel('Reconnection')).toContainText('attempts continue every 5 minutes');
  await expect(card.getByRole('button',{name:'Stop network',exact:true})).toBeEnabled();
  await page.screenshot({path:'test-results/reconnect-slow.png',fullPage:true});
  restoreLink();
  await expect(card.locator('.badge')).toHaveText('Running',{timeout:30000});

  // The switch beside the actions saves only this setting, without restarting the network.
  await toggle.click();
  await expect(card.getByText('Off',{exact:true})).toBeVisible();
  await expect(toggle).not.toBeChecked();
  await expect.poll(async()=>(await current()).reconnect).toBe(false);
  await expect(card.locator('.badge')).toHaveText('Running');
  await page.screenshot({path:'test-results/reconnect-switch-off.png',fullPage:true});
  await toggle.click();
  await expect(card.getByText('On, slows down after 20 seconds',{exact:true})).toBeVisible();
  expect((await current()).reconnect).toBe(true);

  // The editor groups the switch and the limit; a custom saved limit stays selectable.
  await card.getByRole('button',{name:'Edit network',exact:true}).click();
  const editor=page.getByRole('region',{name:'Network settings'});
  const policy=editor.getByRole('group',{name:'When the coordinator stops responding'});
  await expect(policy.getByRole('checkbox',{name:'Reconnect automatically'})).toBeChecked();
  const limit=policy.getByRole('combobox',{name:'Keep trying for'});
  await expect(limit).toHaveValue('20');
  await limit.selectOption({label:'Keep trying'});
  await policy.screenshot({path:'test-results/reconnect-editor.png'});
  await editor.getByRole('button',{name:'Validate settings'}).click();await expect(editor.getByText('Settings ready to save')).toBeVisible();
  await editor.getByRole('button',{name:'Save network'}).click();await expect(editor.getByRole('status')).toContainText('succeeded');
  await editor.getByRole('button',{name:'Close editor'}).click();
  await expect(card.getByText('On, keeps trying',{exact:true})).toBeVisible();
  expect((await current()).reconnect_limit_seconds).toBe(0);
  await page.setViewportSize({width:390,height:844});
  expect(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth)).toBe(true);
  await page.screenshot({path:'test-results/reconnect-mobile.png',fullPage:true});
  expect(errors).toEqual([]);
});
