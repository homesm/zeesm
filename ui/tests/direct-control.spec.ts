import {test,expect,type Page} from '@playwright/test';
import {spawn,type ChildProcess} from 'node:child_process';
import {mkdtemp,writeFile,rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {randomBytes} from 'node:crypto';
import {stopChildren} from './processes';
// A battery dimmer remote and two lights (one dims). The remote sleeps through its first
// binding request, so setup fails once and the retry completes.
const children:ChildProcess[]=[],token=randomBytes(32).toString('hex'),url='http://127.0.0.1:18917';
let directory='';
test.beforeAll(async()=>{
  directory=await mkdtemp(join(tmpdir(),'zeesm-direct-ui-'));
  await writeFile(join(directory,'token'),token,{mode:0o600});
  await writeFile(join(directory,'config.toml'),`schema_version=1\ndata_dir=${JSON.stringify(join(directory,'data'))}\n[device_setup]\nenabled=false\n[api]\nunix_socket=""\nlisten="127.0.0.1:18917"\ntoken_file=${JSON.stringify(join(directory,'token'))}\n[ui]\nenabled=true\nassets_dir=${JSON.stringify(resolve('dist'))}\n[[networks]]\nid="fdc49662-98a4-47ed-a3ed-8dbd045c3e2d"\nname="Living room network"\nbackend="emulator"\ntransport="tcp:127.0.0.1:19217"\nmode="attach"\n`);
  children.push(spawn('../target/debug/zeesm-emulator',['--listen','127.0.0.1:19217','--devices','5','--remote','--asleep-binding-requests','1','--delay-ms','700'],{stdio:'inherit'}));
  children.push(spawn('../target/debug/zeesm',['serve','--config',join(directory,'config.toml')],{stdio:'inherit'}));
  await expect.poll(async()=>{try{return (await(await fetch(`${url}/api/v1/resources`,{headers:{Authorization:`Bearer ${token}`}})).json()).items?.length}catch{return 0}},{timeout:20000}).toBe(5);
});
test.afterAll(async()=>{await stopChildren(children);if(directory)await rm(directory,{recursive:true,force:true})});

// Direct control is in the device page's Settings view.
async function device(page:Page,name:string){
  await page.getByRole('button',{name:'Devices',exact:true}).click();
  await page.getByRole('button',{name,exact:true}).click();
  await expect(page.getByRole('heading',{name,exact:true,level:1})).toBeVisible();
  await page.getByRole('group',{name:`Views of ${name}`}).getByRole('button',{name:'Settings',exact:true}).click();
  await expect(page.getByRole('region',{name:'Device settings',exact:true})).toBeVisible();
}
async function noHorizontalScroll(page:Page){expect(await page.evaluate(()=>document.documentElement.scrollWidth<=window.innerWidth)).toBe(true)}

test('a remote is set up to control two lights directly, survives a sleeping first attempt and is stopped again',async({page})=>{
  test.setTimeout(90000);
  const errors:string[]=[];page.on('pageerror',error=>errors.push(error.message));
  await page.setViewportSize({width:1440,height:1050});
  await page.goto(url);await page.getByRole('button',{name:'Sign in with an API credential'}).click();await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();

  // Entry point on the remote's device page; lights without output clusters show nothing.
  await device(page,'Emulated switch 5');
  await expect(page.getByRole('region',{name:'Direct control',exact:true})).toHaveCount(0);
  await page.getByRole('button',{name:'← All devices'}).click();
  await device(page,'Emulated dimmer remote');
  const section=page.getByRole('region',{name:'Direct control',exact:true});
  await expect(section).toContainText('keep working even if zeesm or Wi-Fi is down');
  await page.screenshot({path:'test-results/direct-control-entry.png',fullPage:true});

  // Step 1: only the two lights are offered, each with what it accepts.
  await section.getByRole('button',{name:'Control lights directly',exact:true}).click();
  const wizard=section.getByRole('region',{name:'Direct control setup'});
  await expect(wizard.getByRole('checkbox')).toHaveCount(2);
  await expect(wizard.getByText('Emulated temperature')).toHaveCount(0);
  await expect(wizard.getByLabel('Emulated switch 3')).toBeEnabled();
  await expect(wizard.getByText('Responds to: on and off and dimming')).toBeVisible();
  await expect(wizard.getByText('Responds to: on and off',{exact:true})).toBeVisible();
  await expect(wizard.getByRole('button',{name:'Next',exact:true})).toBeDisabled();
  await wizard.getByLabel('Emulated switch 3').check();await wizard.getByLabel('Emulated switch 5').check();
  await page.screenshot({path:'test-results/direct-control-pick.png',fullPage:true});

  // Step 2: review in plain words, with the battery hint.
  await wizard.getByRole('button',{name:'Next',exact:true}).click();
  await expect(wizard).toContainText('Emulated dimmer remote will control Emulated switch 3 and Emulated switch 5 directly.');
  await expect(wizard).toContainText('Works even if zeesm or Wi-Fi is down.');
  await expect(wizard).toContainText('a new group, Remote: Emulated dimmer remote');
  await expect(wizard).toContainText('Lights that cannot dim only switch on and off.');
  await expect(wizard).toContainText('Press any button on it just before you select Start');
  await page.screenshot({path:'test-results/direct-control-review.png',fullPage:true});

  // Step 3: progress, then the sleeping remote's plain failure.
  await wizard.getByRole('button',{name:'Start',exact:true}).click();
  const steps=wizard.getByRole('list',{name:'Setup progress'});
  await expect(wizard.getByRole('status')).toContainText('Setting up direct control');
  await page.screenshot({path:'test-results/direct-control-progress.png',fullPage:true});
  await expect(wizard.getByRole('alert')).toContainText('It is probably asleep: press any button on it, then select Retry.',{timeout:20000});
  await expect(steps.getByRole('listitem').filter({hasText:'Add Emulated switch 3 and Emulated switch 5 to a new group'})).toContainText('Done');
  await expect(steps.getByText('Emulated switch 3: confirmed')).toBeVisible();
  await expect(steps).toContainText('Did not finish');
  await page.screenshot({path:'test-results/direct-control-failure.png',fullPage:true});

  // Retry repeats only what is not confirmed: the group is reused, both clusters are bound.
  await wizard.getByRole('button',{name:'Retry',exact:true}).click();
  await expect(wizard.getByRole('status')).toContainText('Done. Emulated dimmer remote now controls Emulated switch 3 and Emulated switch 5 directly, even when zeesm or Wi-Fi is off.',{timeout:20000});
  await expect(steps.getByRole('listitem').filter({hasText:'for on and off'})).toContainText('Done');
  await expect(steps.getByRole('listitem').filter({hasText:'for dimming'})).toContainText('Done');
  await expect(steps.getByText('Did not finish')).toHaveCount(0);
  await page.screenshot({path:'test-results/direct-control-done.png',fullPage:true});

  // The controller page says what works without zeesm and what each binding reports.
  await wizard.getByRole('button',{name:'Close',exact:true}).click();
  await expect(section).toContainText('Works without zeesm: controls Emulated switch 3 and Emulated switch 5 directly');
  await expect(section).toContainText('Confirmed by the device');
  await expect(section).toContainText('on and off: confirmed · dimming: confirmed · through the group Remote: Emulated dimmer remote');
  await page.screenshot({path:'test-results/direct-control-controller.png',fullPage:true});

  // Each light says it can be controlled directly.
  await page.getByRole('button',{name:'← All devices'}).click();
  await device(page,'Emulated switch 5');
  const light=page.getByRole('region',{name:'Direct control',exact:true});
  await expect(light).toContainText('Can be controlled directly by Emulated dimmer remote, even when zeesm is off');
  await expect(light).toContainText('Confirmed by the device');
  await expect(light.getByRole('button',{name:'Control lights directly',exact:true})).toHaveCount(0);
  await page.screenshot({path:'test-results/direct-control-target.png',fullPage:true});
  await page.setViewportSize({width:390,height:844});
  await noHorizontalScroll(page);
  await page.screenshot({path:'test-results/direct-control-target-mobile.png',fullPage:true});
  await page.getByRole('button',{name:'← All devices'}).click();
  await device(page,'Emulated dimmer remote');
  await expect(section).toContainText('Works without zeesm');
  await noHorizontalScroll(page);
  await page.screenshot({path:'test-results/direct-control-controller-mobile.png',fullPage:true});

  // The Bindings screen offers the same setup for each remote or switch.
  await page.getByRole('button',{name:'Groups & scenes',exact:true}).click();await page.getByRole('button',{name:'Direct control',exact:true}).click();
  const entry=page.getByRole('region',{name:'Control lights directly',exact:true});
  const remote=entry.getByRole('listitem').filter({hasText:'Emulated dimmer remote'}).first();
  await expect(entry.getByRole('listitem')).toHaveCount(1);
  await remote.getByRole('button',{name:'Control lights directly',exact:true}).click();
  await expect(remote.getByRole('region',{name:'Direct control setup'}).getByRole('checkbox')).toHaveCount(2);
  await noHorizontalScroll(page);
  await page.screenshot({path:'test-results/direct-control-bindings-mobile.png',fullPage:true});
  await page.setViewportSize({width:1440,height:1050});
  await page.screenshot({path:'test-results/direct-control-bindings.png',fullPage:true});
  await remote.getByRole('button',{name:'Cancel',exact:true}).click();

  // Stop controlling directly: confirmation, then the bindings and the group made for it go.
  await device(page,'Emulated dimmer remote');
  await section.getByRole('button',{name:'Stop controlling directly',exact:true}).click();
  const stop=section.getByRole('region',{name:'Stop direct control'});
  await expect(stop).toContainText('Stop Emulated dimmer remote from controlling Emulated switch 3 and Emulated switch 5 directly?');
  await expect(stop).toContainText('The group Remote: Emulated dimmer remote, made for this, is removed too.');
  await page.screenshot({path:'test-results/direct-control-stop-review.png',fullPage:true});
  await stop.getByRole('button',{name:'Yes, stop controlling directly',exact:true}).click();
  await expect(stop.getByRole('status')).toContainText('Direct control stopped.',{timeout:20000});
  await expect(stop.getByRole('list',{name:'Removal progress'}).getByRole('listitem').filter({hasText:'Remove the group'})).toContainText('Done');
  await page.screenshot({path:'test-results/direct-control-stopped.png',fullPage:true});
  await stop.getByRole('button',{name:'Close',exact:true}).click();
  await expect(section).not.toContainText('Works without zeesm');
  await expect(section.getByRole('button',{name:'Control lights directly',exact:true})).toBeVisible();
  const groups=await(await fetch(`${url}/api/v1/groups`,{headers:{Authorization:`Bearer ${token}`}})).json();
  expect(groups.items).toEqual([]);
  expect(errors).toEqual([]);
});
