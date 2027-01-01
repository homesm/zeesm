import {test,expect} from '@playwright/test';
import {spawn,type ChildProcess} from 'node:child_process';
import {mkdtemp,writeFile,rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {randomBytes} from 'node:crypto';
import {stopChildren} from './processes';
const children:ChildProcess[]=[],token=randomBytes(32).toString('hex'),url='http://127.0.0.1:18936';
const bin=process.env.ZEESM_BIN||'../target/debug';
let directory='';
test.beforeAll(async()=>{
  directory=await mkdtemp(join(tmpdir(),'zeesm-serial-link-ui-'));
  await writeFile(join(directory,'token'),token,{mode:0o600});
  const config=[
    'schema_version=1','data_dir='+JSON.stringify(join(directory,'data')),
    '[api]','unix_socket=""','listen="127.0.0.1:18936"','token_file='+JSON.stringify(join(directory,'token')),
    '[ui]','enabled=true','assets_dir='+JSON.stringify(resolve('dist')),
    '[[networks]]','id="7c2d61a4-0f53-4c1e-9b7a-5d2f8e1c3b01"','name="Silicon Labs network"','backend="ember"','transport="tcp:127.0.0.1:19236"','mode="attach"'
  ].join('\n');
  await writeFile(join(directory,'config.toml'),config);
  // An NCP whose ACKs all carry nRdy and that once sends an ACK with the reserved bit set.
  children.push(spawn(bin+'/zeesm-ezsp-emulator',['--listen','127.0.0.1:19236','--not-ready-acks','--reserved-control-once'],{stdio:'inherit'}));
  children.push(spawn(bin+'/zeesm',['serve','--config',join(directory,'config.toml')],{stdio:'inherit'}));
  await expect.poll(async()=>{try{return (await(await fetch(url+'/api/v1/networks',{headers:{Authorization:'Bearer '+token}})).json()).items?.[0]?.state}catch{return ''}},{timeout:20000}).toBe('ready');
});
test.afterAll(async()=>{await stopChildren(children);if(directory)await rm(directory,{recursive:true,force:true})});

test('diagnostics shows what the radio did on its serial link next to the network',async({page})=>{
  const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));
  await page.setViewportSize({width:1280,height:900});
  await page.goto(url);await page.getByRole('button',{name:'Sign in with an API credential'}).click();await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
  await page.getByRole('button',{name:'Diagnostics',exact:true}).click();
  const network=page.getByRole('article',{name:'Network Silicon Labs network'});
  const busy=network.locator('dt',{hasText:'Radio busy signals'}).locator('xpath=following-sibling::dd[1]');
  await expect(busy).toContainText('Times the radio reported full receive buffers since the network started.');
  const count=Number(((await busy.textContent())??'').match(/^[\d,]+/)?.[0].replace(/,/g,''));
  expect(count).toBeGreaterThan(9);
  const invalid=network.locator('dt',{hasText:'Invalid frames from the radio'}).locator('xpath=following-sibling::dd[1]');
  await expect(invalid).toHaveText(/^1Acknowledgements with a reserved bit set, discarded\./);
  // The reserved bit did not end the link: the network is still running.
  await expect(network.locator('header .badge')).toHaveText('Running');
  await page.setViewportSize({width:390,height:844});
  await expect(busy).toBeVisible();
  expect(await page.evaluate(()=>document.documentElement.scrollWidth<=window.innerWidth)).toBe(true);
  expect(errors).toEqual([]);
});
