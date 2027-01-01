import {test,expect} from '@playwright/test';
import {spawn,type ChildProcess} from 'node:child_process';
import {mkdtemp,writeFile,rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {randomBytes} from 'node:crypto';
import {stopChildren} from './processes';
const children:ChildProcess[]=[],token=randomBytes(32).toString('hex'),url='http://127.0.0.1:18852';
const bin=process.env.ZEESM_BIN||'../target/debug';
let directory='';
test.beforeAll(async()=>{
  directory=await mkdtemp(join(tmpdir(),'zeesm-firmware-ui-'));
  await writeFile(join(directory,'token'),token,{mode:0o600});
  const config=[
    'schema_version=1','data_dir='+JSON.stringify(join(directory,'data')),
    '[api]','unix_socket=""','listen="127.0.0.1:18852"','token_file='+JSON.stringify(join(directory,'token')),
    '[ui]','enabled=true','assets_dir='+JSON.stringify(resolve('dist')),
    '[[networks]]','id="5b0f7f0e-55d4-4b8a-9c55-3a8e3c1d0a01"','name="TI network"','backend="znp"','transport="tcp:127.0.0.1:19152"','mode="attach"',
    '[[networks]]','id="5b0f7f0e-55d4-4b8a-9c55-3a8e3c1d0a02"','name="Silicon Labs network"','backend="ember"','transport="tcp:127.0.0.1:19153"','mode="attach"'
  ].join('\n');
  await writeFile(join(directory,'config.toml'),config);
  children.push(spawn(bin+'/zeesm-znp-emulator',['--listen','127.0.0.1:19152'],{stdio:'inherit'}));
  children.push(spawn(bin+'/zeesm-ezsp-emulator',['--listen','127.0.0.1:19153'],{stdio:'inherit'}));
  children.push(spawn(bin+'/zeesm',['serve','--config',join(directory,'config.toml')],{stdio:'inherit'}));
  await expect.poll(async()=>{try{return (await(await fetch(url+'/api/v1/networks',{headers:{Authorization:'Bearer '+token}})).json()).items?.filter((n:{state:string})=>n.state==='ready').length}catch{return 0}},{timeout:20000}).toBe(2);
});
test.afterAll(async()=>{await stopChildren(children);if(directory)await rm(directory,{recursive:true,force:true})});

test('network cards show the readable firmware name and keep the raw identity as a tooltip',async({page})=>{
  const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));
  await page.setViewportSize({width:1440,height:900});
  await page.goto(url);await page.getByRole('button',{name:'Sign in with an API credential'}).click();await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
  await page.getByRole('button',{name:'Networks',exact:true}).click();
  const ti=page.getByRole('article',{name:'TI network'}),ember=page.getByRole('article',{name:'Silicon Labs network'});
  const znp=ti.getByText('Z-Stack 3.x.0 build 1 (3.0.0)',{exact:true});
  await expect(znp).toBeVisible();await expect(znp).toHaveAttribute('title','ZNP/2.1/3.0.0/1');
  const ezsp=ember.getByText(/^EmberZNet \d+\.\d+\.\d+\.\d+ \(EZSP \d+\)$/);
  await expect(ezsp).toBeVisible();await expect(ezsp).toHaveAttribute('title',/^EZSP\/\d+\/[0-9a-f]{4}$/);
  await page.screenshot({path:'test-results/firmware-label-networks.png',fullPage:true});
  expect(errors).toEqual([]);
});
