import {test,expect,type Locator,type Page} from '@playwright/test';
import {spawn,type ChildProcess} from 'node:child_process';
import {mkdtemp,writeFile,rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {randomBytes} from 'node:crypto';
import {stopChildren} from './processes';
const children:ChildProcess[]=[],token=randomBytes(32).toString('hex'),headers={Authorization:'Bearer '+token};
const url='http://127.0.0.1:18899',network='fdc49662-98a4-47ed-a3ed-8dbd045c3e2d';
let directory='';
// Two emulated devices reporting twice a second each: chatty by the gateway's rules.
test.beforeAll(async()=>{
  directory=await mkdtemp(join(tmpdir(),'zeesm-traffic-ui-'));
  await writeFile(join(directory,'token'),token,{mode:0o600});
  await writeFile(join(directory,'config.toml'),[
    'schema_version=1','data_dir='+JSON.stringify(join(directory,'data')),
    '[device_setup]','enabled=false',
    '[api]','unix_socket=""','listen="127.0.0.1:18899"','token_file='+JSON.stringify(join(directory,'token')),
    '[ui]','enabled=true','assets_dir='+JSON.stringify(resolve('dist')),
    '[[networks]]',`id="${network}"`,'name="Living room network"','backend="emulator"','transport="tcp:127.0.0.1:19209"','mode="attach"'
  ].join('\n'));
  children.push(spawn('../target/debug/zeesm-emulator',['--listen','127.0.0.1:19209','--devices','2','--reports-per-second','4'],{stdio:'inherit'}));
  children.push(spawn('../target/debug/zeesm',['serve','--config',join(directory,'config.toml')],{stdio:'inherit'}));
  await expect.poll(async()=>{try{return (await(await fetch(url+'/api/v1/resources',{headers})).json()).items?.length}catch{return 0}},{timeout:20000}).toBe(2);
});
test.afterAll(async()=>{await stopChildren(children);await rm(directory,{recursive:true,force:true})});

async function openTraffic(page:Page){
  await page.goto(url);await page.getByRole('button',{name:'Sign in with an API credential'}).click();await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
  await page.getByRole('button',{name:'Diagnostics',exact:true}).click();
  await page.getByRole('button',{name:'Traffic',exact:true}).click();
  return page.getByRole('region',{name:'Traffic'});
}
async function capture(page:Page,view:Locator,name:string){
  await page.setViewportSize({width:1440,height:1050});await view.scrollIntoViewIfNeeded();
  await page.screenshot({path:`test-results/${name}.png`,fullPage:true});
  await page.setViewportSize({width:390,height:844});await view.scrollIntoViewIfNeeded();
  expect(await page.evaluate(()=>document.documentElement.scrollWidth<=window.innerWidth)).toBe(true);
  await page.screenshot({path:`test-results/${name}-mobile.png`,fullPage:true});
  await page.setViewportSize({width:1440,height:1050});
}

test('traffic statistics start from the view, name chatty devices and free their memory when stopped',async({page})=>{
  test.setTimeout(150000);
  const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));
  let reads=0;page.on('request',r=>{if(r.url().endsWith(`/networks/${network}/traffic`))reads++});
  await page.setViewportSize({width:1440,height:1050});
  const view=await openTraffic(page);
  // Off: the view states what counting does and costs, and holds nothing in the gateway.
  await expect(view).toContainText('Traffic statistics are off for Living room network.');
  await expect(view).toContainText('Memory: about 112 bytes per device while on, about 0.2 KiB for the 2 devices of this network. Switching it off frees that memory.');
  await capture(page,view,'traffic-off');
  expect(reads).toBe(1);
  await view.getByRole('button',{name:'Start counting',exact:true}).click();
  await expect(view.locator('.traffic-window')).toContainText('Counting since');
  await expect(view).toContainText('Counting started');
  const settings=await(await fetch(`${url}/api/v1/networks/${network}/settings`,{headers})).json();
  expect(settings.options.traffic_statistics.value).toBe(true);
  // The hour chart starts empty: this page has collected nothing yet.
  const hour=view.getByRole('region',{name:'Last hour'});
  await expect(hour).toContainText('This page reads the counters every 30 seconds while it is open and shows the last hour here.');
  await expect(hour.locator('path.bar')).toHaveCount(0);
  // Refresh reads the counters again, and the difference becomes this minute's column. The
  // repeated-reports tip needs 20 repeats, about ten seconds of the switch's unchanged state.
  await expect.poll(async()=>Math.max(0,...(await(await fetch(`${url}/api/v1/networks/${network}/traffic`,{headers})).json()).devices.map((d:any)=>d.repeats)),{timeout:30000}).toBeGreaterThanOrEqual(20);
  const before=reads;
  await view.getByRole('button',{name:'Refresh',exact:true}).click();
  await expect.poll(()=>reads).toBe(before+1);
  await expect(hour.locator('figure.messages path.bar').first()).toBeVisible();
  await expect(hour.getByRole('img',{name:/^Messages per minute: \d+ in the minutes collected, up to \d+ a minute\.$/})).toBeVisible();
  await expect(hour).toContainText(/This page collected [12] minutes? while it was open/);
  // No failed commands, so no failures chart.
  await expect(hour.locator('figure.failures')).toHaveCount(0);
  await hour.getByText('Show the last hour as a table',{exact:true}).click();
  await expect(hour.locator('details table tbody tr').first()).toBeVisible();
  await expect(view.locator('table.traffic-devices thead th').last()).toHaveText('Last hour');
  // Each device's minutes so far, as a line or, for one minute, a dot.
  await expect(view.locator('table.traffic-devices svg.traffic-sparkline')).toHaveCount(2);
  await expect(view.locator('table.traffic-devices svg.traffic-sparkline').first()).toHaveAttribute('aria-label',/^Up to \d+ a minute in the last hour$/);
  const chatty=view.locator('li.checkup-finding',{hasText:'report far more often'});
  await expect(chatty).toContainText('2 devices report far more often than they need to, filling the radio channel.');
  await expect(chatty.getByText('Needs attention',{exact:true})).toBeVisible();
  // Both report twice a second, so either may be ahead by a message.
  for(const name of ['Emulated switch','Emulated temperature'])await expect(chatty.getByRole('button',{name,exact:true})).toBeVisible();
  // The switch repeats its unchanged on/off state; the temperature changes every time.
  const repeated=view.locator('li.checkup-finding',{hasText:'keeps reporting values that did not change'});
  await expect(repeated).toContainText('1 device keeps reporting values that did not change.');
  await expect(repeated.getByRole('button')).toHaveText(['Emulated switch']);
  await expect(chatty).toContainText('a minute, up to');
  await expect(chatty).toContainText('Temperature measured value: every 10 to 300 seconds, on a change of 20 (raw units)');
  const rows=view.locator('table.traffic-devices tbody tr');
  await expect(rows).toHaveCount(2);
  await expect(view.locator('table.traffic-devices caption')).toHaveText('Busiest devices: 2 of 2 counted');
  await expect(view.locator('.traffic-totals')).toContainText('Memory used');
  await expect(view.locator('.traffic-totals')).toContainText('0.2 KiB');
  await capture(page,view,'traffic-chatty');
  // While counting, the page samples the counters by itself every 30 seconds.
  const sampled=reads;
  await expect.poll(()=>reads,{timeout:40000}).toBeGreaterThan(sampled);
  // Stopping frees the table: the gateway reports no memory held.
  await view.getByRole('button',{name:'Stop counting and free the memory',exact:true}).click();
  await expect(view).toContainText('Traffic statistics are off for Living room network.');
  const record=await(await fetch(`${url}/api/v1/networks/${network}/traffic`,{headers})).json();
  expect([record.enabled,record.memory_bytes]).toEqual([false,0]);
  // A device name opens its page.
  await view.getByRole('button',{name:'Start counting',exact:true}).click();
  await expect(view.locator('.traffic-window')).toContainText('Counting since');
  await page.waitForTimeout(1500);
  await view.getByRole('button',{name:'Refresh',exact:true}).click();
  await view.locator('table.traffic-devices').getByRole('button',{name:'Emulated switch',exact:true}).click();
  await expect(page.getByRole('heading',{level:1})).toHaveText('Emulated switch');
  expect(errors).toEqual([]);
});
