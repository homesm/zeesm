import {test,expect,type Locator,type Page} from '@playwright/test';
import {spawn,type ChildProcess} from 'node:child_process';
import {mkdtemp,writeFile,rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {randomBytes} from 'node:crypto';
import {stopChildren} from './processes';
const children:ChildProcess[]=[],token=randomBytes(32).toString('hex'),headers={Authorization:'Bearer '+token};
// A small healthy network, and a twelve-device network whose silent mains devices time out
// after a minute and whose last device the emulated map leaves out.
const healthy={url:'http://127.0.0.1:18883',api:18883,radio:19193,devices:2,extra:[] as string[],availability:[] as string[]};
const troubled={url:'http://127.0.0.1:18885',api:18885,radio:19195,devices:12,extra:['--topology-mode','missing-last'],availability:['[availability]','active_timeout_seconds=60','ping=false']};
const directories:string[]=[];
test.beforeAll(async()=>{
  for(const daemon of [healthy,troubled]){
    const directory=await mkdtemp(join(tmpdir(),'zeesm-checkup-ui-'));directories.push(directory);
    await writeFile(join(directory,'token'),token,{mode:0o600});
    await writeFile(join(directory,'config.toml'),[
      'schema_version=1','data_dir='+JSON.stringify(join(directory,'data')),
      '[device_setup]','enabled=false',...daemon.availability,
      '[api]','unix_socket=""',`listen="127.0.0.1:${daemon.api}"`,'token_file='+JSON.stringify(join(directory,'token')),
      '[ui]','enabled=true','assets_dir='+JSON.stringify(resolve('dist')),
      '[[networks]]','id="fdc49662-98a4-47ed-a3ed-8dbd045c3e2d"','name="Living room network"','backend="emulator"',`transport="tcp:127.0.0.1:${daemon.radio}"`,'mode="attach"'
    ].join('\n'));
    children.push(spawn('../target/debug/zeesm-emulator',['--listen','127.0.0.1:'+daemon.radio,'--devices',String(daemon.devices),...daemon.extra],{stdio:'inherit'}));
    children.push(spawn('../target/debug/zeesm',['serve','--config',join(directory,'config.toml')],{stdio:'inherit'}));
  }
  for(const daemon of [healthy,troubled])await expect.poll(async()=>{try{return (await(await fetch(daemon.url+'/api/v1/resources',{headers})).json()).items?.length}catch{return 0}},{timeout:20000}).toBe(daemon.devices);
});
test.afterAll(async()=>{await stopChildren(children);for(const directory of directories)await rm(directory,{recursive:true,force:true})});

async function openCheckup(page:Page,url:string){
  await page.goto(url);await page.getByRole('button',{name:'Sign in with an API credential'}).click();await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
  await page.getByRole('button',{name:'Networks',exact:true}).click();
  const network=page.getByRole('article',{name:'Living room network'});
  await expect(network.locator('.badge').first()).toHaveText('Running');
  const button=network.getByRole('button',{name:'Check network health',exact:true});
  await button.click();await expect(button).toHaveAttribute('aria-expanded','true');
  return network.getByRole('region',{name:'Network health'});
}
async function capture(page:Page,panel:Locator,name:string){
  await page.setViewportSize({width:1440,height:1050});await panel.scrollIntoViewIfNeeded();
  await page.screenshot({path:`test-results/${name}.png`,fullPage:true});
  await page.setViewportSize({width:390,height:844});await panel.scrollIntoViewIfNeeded();
  expect(await page.evaluate(()=>document.documentElement.scrollWidth<=window.innerWidth)).toBe(true);
  await page.screenshot({path:`test-results/${name}-mobile.png`,fullPage:true});
  await page.setViewportSize({width:1440,height:1050});
}

test('a healthy network without a map offers a scan, then is all good',async({page})=>{
  test.setTimeout(60000);
  const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));
  let checks=0;page.on('request',r=>{if(r.url().endsWith('/checkup'))checks++});
  await page.setViewportSize({width:1440,height:1050});
  const panel=await openCheckup(page,healthy.url);
  // Missing map: nothing needs attention, and the map scan is offered rather than run.
  await expect(panel.locator('.checkup-summary strong')).toHaveText('Nothing needs attention, 1 tip');
  await expect(panel).toContainText('Nothing needs attention. 2 devices checked.');
  await expect(panel).toContainText('No network map has been scanned yet.');
  await expect(panel).toContainText('Scan the network map first for fuller advice.');
  await expect(panel.getByText('Fine',{exact:true})).toBeVisible();
  await expect(panel.getByText('Tip',{exact:true})).toBeVisible();
  const operations=await(await fetch(healthy.url+'/api/v1/operations?limit=250',{headers})).json();
  expect(operations.items.some((o:any)=>o.action==='network.map.scan')).toBe(false);
  await capture(page,panel,'network-checkup-missing-map');
  // The person scans the map from the panel; the advice is checked again once it finishes.
  await panel.getByRole('button',{name:'Scan network map',exact:true}).click();
  await expect(panel.locator('.checkup-summary strong')).toHaveText('Nothing needs attention',{timeout:30000});
  await expect(panel).not.toContainText('No network map has been scanned yet.');
  await expect(panel.locator('li.checkup-finding')).toHaveCount(1);
  await expect(panel).toContainText('Nothing needs attention. 2 devices checked.');
  expect(checks).toBe(2);
  // No timer refreshes the panel; only a press does.
  await page.waitForTimeout(1500);expect(checks).toBe(2);
  await panel.getByRole('button',{name:'Check again',exact:true}).click();
  await expect.poll(()=>checks).toBe(3);
  await expect(panel.locator('.checkup-summary strong')).toHaveText('Nothing needs attention');
  await capture(page,panel,'network-checkup-all-good');
  expect(errors).toEqual([]);
});

test('offline devices and map advice are listed in plain words with device links',async({page})=>{
  test.setTimeout(300000);
  const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));
  // Every silent mains device times out about a minute after the network attached.
  await expect.poll(async()=>(await(await fetch(troubled.url+'/api/v1/resources',{headers})).json()).items.filter((r:any)=>r.availability==='offline').length,{timeout:180000,intervals:[2000]}).toBe(12);
  await page.setViewportSize({width:1440,height:1050});
  const panel=await openCheckup(page,troubled.url);
  await expect(panel.locator('.checkup-summary strong')).toHaveText('1 thing needs attention, 1 tip');
  const offline=panel.locator('li.checkup-finding',{hasText:'plugged-in devices are offline'});
  await expect(offline).toContainText('12 plugged-in devices are offline. Check that they have power and are within range.');
  await expect(offline.getByText('Needs attention',{exact:true})).toBeVisible();
  await expect(offline.getByRole('listitem')).toHaveCount(11);
  await expect(offline).toContainText('and 2 more');
  await panel.getByRole('button',{name:'Scan network map',exact:true}).click();
  await expect(panel.locator('.checkup-summary strong')).toHaveText('1 thing needs attention, 3 tips',{timeout:30000});
  const parent=panel.locator('li.checkup-finding',{hasText:'connect through Emulated switch.'});
  await expect(parent).toContainText('4 devices connect through Emulated switch. Keep it plugged in.');
  await expect(parent.getByRole('listitem')).toHaveText(['Emulated switch 3','Emulated switch 5','Emulated temperature','Emulated temperature 4']);
  await expect(panel.locator('li.checkup-finding',{hasText:'connect through Emulated temperature 6.'})).toContainText('4 devices connect through Emulated temperature 6. Keep it plugged in.');
  const missing=panel.locator('li.checkup-finding',{hasText:'did not see'});
  await expect(missing).toContainText('The last network map did not see 1 device. It may have joined after the scan or have an unreliable connection.');
  await expect(missing.getByRole('button',{name:'Emulated temperature 12',exact:true})).toBeVisible();
  await expect(panel).not.toContainText('Scan the network map first for fuller advice.');
  await capture(page,panel,'network-checkup-findings');
  // A device name opens that device's page.
  await parent.getByRole('button',{name:'Emulated switch',exact:true}).click();
  await expect(page.getByRole('heading',{level:1})).toHaveText('Emulated switch');
  expect(errors).toEqual([]);
});
