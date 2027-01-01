import {test,expect} from '@playwright/test';
import {spawn,type ChildProcess} from 'node:child_process';
import {mkdtemp,writeFile,rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {randomBytes} from 'node:crypto';
import {stopChildren} from './processes';
const children:ChildProcess[]=[],token=randomBytes(32).toString('hex'),url='http://127.0.0.1:18867';
let directory='',attributes='';
const headers={Authorization:'Bearer '+token};
test.beforeAll(async()=>{
  directory=await mkdtemp(join(tmpdir(),'zeesm-signal-ui-'));attributes=join(directory,'attributes.json');
  await writeFile(join(directory,'token'),token,{mode:0o600});await writeFile(attributes,'[]');
  // Automatic setup stays off so nothing is heard from the devices before the test reports.
  await writeFile(join(directory,'config.toml'),[
    'schema_version=1','data_dir='+JSON.stringify(join(directory,'data')),
    '[device_setup]','enabled=false',
    '[api]','unix_socket=""','listen="127.0.0.1:18867"','token_file='+JSON.stringify(join(directory,'token')),
    '[ui]','enabled=true','assets_dir='+JSON.stringify(resolve('dist')),
    '[[networks]]','id="fdc49662-98a4-47ed-a3ed-8dbd045c3e2d"','name="Living room network"','backend="emulator"','transport="tcp:127.0.0.1:19167"','mode="attach"'
  ].join('\n'));
  // The first emulated device has an Identify cluster; the second has none.
  children.push(spawn('../target/debug/zeesm-emulator',['--listen','127.0.0.1:19167','--devices','2','--extra-clusters','0003','--attribute-file',attributes],{stdio:'inherit'}));
  children.push(spawn('../target/debug/zeesm',['serve','--config',join(directory,'config.toml')],{stdio:'inherit'}));
  await expect.poll(async()=>{try{return (await(await fetch(url+'/api/v1/resources',{headers})).json()).items?.length}catch{return 0}},{timeout:20000}).toBe(2);
});
test.afterAll(async()=>{await stopChildren(children);if(directory)await rm(directory,{recursive:true,force:true})});

test('device page shows last heard, signal and Identify, and the unknown state',async({page})=>{
  test.setTimeout(60000);
  const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));
  const sent:any[]=[];page.on('request',r=>{if(r.method()==='POST'&&r.url().endsWith('/api/v1/operations'))sent.push(r.postDataJSON())});
  await page.setViewportSize({width:1440,height:1050});
  await page.goto(url);await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
  await page.getByRole('button',{name:'Emulated switch',exact:true}).click();
  const section=page.getByRole('region',{name:'Signal and last contact'});
  // Values the coordinator held at attach are not frames heard from the device.
  await expect(section).toContainText('Not heard since the gateway started');
  await expect(section).toContainText('Unknown');
  await expect(section.getByRole('button',{name:'Identify',exact:true})).toBeVisible();
  await expect(section).toContainText('Makes the device blink or beep for 10 seconds so you can find it.');
  await section.scrollIntoViewIfNeeded();
  await page.screenshot({path:'test-results/device-signal-unknown.png',fullPage:true});
  // One report from the device; the page reads the signal again only when asked.
  await writeFile(attributes,JSON.stringify([{endpoint:1,cluster:6,attribute:0,value:true}]));
  const refresh=section.getByRole('button',{name:'Refresh signal',exact:true});
  await expect(async()=>{await refresh.click();await expect(section).toContainText('Exceptional',{timeout:1000})}).toPass({timeout:15000});
  await expect(section).toContainText('LQI 200 of 255');
  await expect(section).toContainText('RSSI -51 dBm');
  await expect(section).not.toContainText('Not heard since the gateway started');
  await expect(section.locator('time')).toContainText(/now|second/);
  await section.getByRole('button',{name:'Identify',exact:true}).click();
  await expect.poll(()=>sent.filter(body=>body.action==='device.identify').length).toBe(1);
  expect(sent.find(body=>body.action==='device.identify')).toMatchObject({target:{kind:'resource'},arguments:{identify_time:10}});
  // The emulated device answered the Identify command with the requested 10 seconds.
  await expect.poll(async()=>{const operations=await(await fetch(url+'/api/v1/operations?limit=250',{headers})).json();const op=operations.items.find((o:any)=>o.action==='device.identify');return op?.status==='succeeded'?op.result.payload_hex:op?.status},{timeout:10000}).toBe('0a00');
  await page.screenshot({path:'test-results/device-signal-ready.png',fullPage:true});
  // Refresh values reads every endpoint of the device once; a second read within 10 s is refused.
  await page.getByRole('button',{name:'Refresh values',exact:true}).click();
  await expect.poll(async()=>{const operations=await(await fetch(url+'/api/v1/operations?limit=250',{headers})).json();return operations.items.find((o:any)=>o.action==='device.refresh')?.status},{timeout:10000}).toBe('succeeded');
  expect(sent.find(body=>body.action==='device.refresh')).toMatchObject({target:{kind:'resource'},arguments:{}});
  await page.getByRole('button',{name:'Refresh values',exact:true}).click();
  await expect(page.locator('.feedback [role="alert"]')).toContainText('read them again in');
  await page.getByRole('button',{name:'Refresh values',exact:true}).scrollIntoViewIfNeeded();
  await page.screenshot({path:'test-results/device-refresh.png',fullPage:false});
  await page.setViewportSize({width:390,height:844});
  await section.scrollIntoViewIfNeeded();
  expect(await page.evaluate(()=>document.documentElement.scrollWidth<=window.innerWidth)).toBe(true);
  await page.screenshot({path:'test-results/device-signal-mobile.png',fullPage:true});
  // A device without an Identify cluster gets no Identify button.
  await page.setViewportSize({width:1440,height:1050});
  await page.getByRole('button',{name:'← All devices',exact:true}).click();
  await page.getByRole('button',{name:'Emulated temperature',exact:true}).click();
  await expect(section).toContainText('Not heard since the gateway started');
  await expect(section.getByRole('button',{name:'Refresh signal',exact:true})).toBeVisible();
  await expect(section.getByRole('button',{name:'Identify',exact:true})).toHaveCount(0);
  await section.scrollIntoViewIfNeeded();
  await page.screenshot({path:'test-results/device-signal-no-identify.png',fullPage:true});
  expect(errors).toEqual([]);
});
