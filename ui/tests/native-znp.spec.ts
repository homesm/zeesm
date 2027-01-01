import { test, expect } from '@playwright/test';
import { spawn, ChildProcess } from 'node:child_process';
import { mkdtemp, writeFile, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { randomBytes } from 'node:crypto';
import { removed, verified } from './gateways';
for(const backend of ['znp','xbee','deconz','ezsp']){test.describe(backend,()=>{
const radioBinary='../target/debug/zeesm-'+backend+'-emulator';
let dir='';let daemon:ChildProcess;let radio:ChildProcess;
const token=randomBytes(32).toString('hex');const url='http://127.0.0.1:18789';
async function stop(child:ChildProcess){if(child.exitCode!==null)return;await new Promise<void>(done=>{child.once('exit',()=>done());child.kill('SIGTERM')})}
test.beforeAll(async()=>{
  dir=await mkdtemp(join(tmpdir(),'zeesm-native-ui-'));await writeFile(join(dir,'token'),token,{mode:0o600});
  await writeFile(join(dir,'config.toml'),`schema_version=1\ndata_dir=${JSON.stringify(join(dir,'data'))}\n[api]\nunix_socket=""\nlisten="127.0.0.1:18789"\ntoken_file=${JSON.stringify(join(dir,'token'))}\n[ui]\nenabled=true\nassets_dir=${JSON.stringify(resolve('dist'))}\n[[networks]]\nid="ed977a34-3374-4351-a328-53d363f0a376"\nname="Native ${backend} network"\nbackend="${backend}"\ntransport="tcp:127.0.0.1:19090"\nmode="attach"\n${backend==='xbee'?'xbee={api_mode=2}\n':''}`);
  radio=spawn(radioBinary,['--listen','127.0.0.1:19090','--fragment','--reject-first-group-removal','--color-capabilities','25','--standard-capabilities'],{stdio:'inherit'});
  daemon=spawn('../target/debug/zeesm',['serve','--config',join(dir,'config.toml')],{stdio:'inherit'});
  for(let i=0;i<100;i++){try{const response=await fetch(`${url}/api/v1/resources`,{headers:{Authorization:`Bearer ${token}`}});const body=await response.json();if(body.items?.[0]?.components?.some((c:any)=>c.key==='color_xy')&&body.items?.[0]?.components?.some((c:any)=>c.key==='level'))return;}catch{}await new Promise(r=>setTimeout(r,100))}throw Error('native coordinator discovery timed out');
});
test.afterAll(async()=>{if(daemon)await stop(daemon);if(radio)await stop(radio);if(dir)await rm(dir,{recursive:true,force:true})});
test('native endpoint control, failed group cleanup recovery and network identity protection',async({page})=>{
  // Automatic setup bindings, reporting and the automatic coordinator snapshot share the radio queue with these steps.
  test.setTimeout(180000);const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));
  await page.goto(url);await page.getByRole('button', {name: 'Sign in with an API credential'}).click(); await page.getByLabel('API credential').fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
  await expect(page.getByRole('heading',{name:'Devices',exact:true})).toBeVisible();await expect(page.getByText('21.5 °C')).toBeVisible();
  const name=backend==='znp'?'ZNP two-channel relay':backend==='xbee'?'XBee two-channel relay':backend==='ezsp'?'EZSP two-channel relay':'deCONZ two-channel relay';
  await page.getByRole('button',{name:`Turn ${name} · ep2.output on`,exact:true}).click();
  await expect(page.getByRole('button',{name:`Turn ${name} · ep2.output off`,exact:true})).toBeVisible();
  await expect(page.getByRole('button',{name:`Turn ${name} · output on`,exact:true})).toBeVisible();
  await page.getByRole('button',{name:'Groups & scenes',exact:true}).click();await page.getByLabel('Group name',{exact:true}).fill('Native lights');
  await page.getByLabel(`${name} · output`,{exact:true}).check();await page.getByLabel(`${name} · ep2.output`,{exact:true}).check();await page.getByRole('button',{name:'Create group',exact:true}).click();
  const group=page.getByRole('article',{name:'Group Native lights'});await expect(group.getByText('2/2 members confirmed',{exact:false})).toBeVisible();
  await group.getByRole('button',{name:'Edit members'}).click();await page.getByLabel(`${name} · ep2.output`,{exact:true}).uncheck();await page.getByRole('button',{name:'Save members',exact:true}).click();
  await expect(group.getByRole('alert')).toContainText('1 member removal needs confirmation');await expect(group.getByRole('button',{name:'Turn group on'})).toBeDisabled();
  await page.getByRole('button',{name:'Save members',exact:true}).click();await expect(group.getByRole('alert')).toHaveCount(0);await expect(group.getByText('1/1 members confirmed',{exact:false})).toBeVisible();
  await page.getByRole('button',{name:'Groups & scenes',exact:true}).click();await page.getByRole('button',{name:'Direct control',exact:true}).click();await page.getByLabel('Binding source').selectOption({label:`${name} · output`});await page.getByLabel('Binding destination').selectOption({label:`${name} · ep2.output`});await page.getByLabel('Cluster ID').fill('6');await page.getByRole('button',{name:'Create binding',exact:true}).click();
  const binding=page.getByRole('article',{name:`Binding ${name} · output to ${name} · ep2.output, cluster 6`});await expect(binding.getByText('confirmed',{exact:true})).toBeVisible({timeout:60000});await verified(page,binding,'Verify binding');await expect(binding.getByText('confirmed',{exact:true})).toBeVisible({timeout:60000});await binding.getByRole('button',{name:'Remove binding'}).click();await binding.getByRole('button',{name:'Confirm removal'}).click();await removed(page,binding,'Binding removed.');
  await page.getByRole('button',{name:'Groups & scenes',exact:true}).click();await page.getByRole('button',{name:'Scenes',exact:true}).click();await page.getByLabel('Scene name',{exact:true}).fill('Native evening');await page.getByLabel('Scene execution').selectOption('device');await page.getByLabel('Scene group').selectOption({label:'Native lights'});await page.getByLabel(`${name} · output`,{exact:true}).check();await page.getByRole('button',{name:'Save scene',exact:true}).click();
  const scene=page.getByRole('article',{name:'Scene Native evening'});await expect(scene.getByText('confirmed',{exact:true})).toBeVisible();await scene.getByRole('button',{name:'Recall scene'}).click();await page.getByRole('button',{name:'Devices',exact:true}).click();await expect(page.getByRole('button',{name:`Turn ${name} · output off`,exact:true})).toBeVisible();await page.getByRole('button',{name:'Groups & scenes',exact:true}).click();await page.getByRole('button',{name:'Scenes',exact:true}).click();await scene.getByRole('button',{name:'Remove scene'}).click();await scene.getByRole('button',{name:'Confirm removal'}).click();await removed(page,scene,'Scene removed.');
  await page.getByRole('button',{name:'Devices',exact:true}).click();await page.getByRole('button',{name,exact:true}).click();
  // The exact color forms sit under the picker's Advanced section.
  await page.getByRole('region',{name:`Light color for ${name}`,exact:true}).getByText('Advanced: exact values',{exact:true}).click();
  const xy=page.getByRole('form',{name:`XY color for ${name}`,exact:true});
  // Both input events occur before the next render: one coordinate must not
  // restore the other's old value when Preact batches the state updates.
  await xy.evaluate(form=>{const inputs=form.querySelectorAll<HTMLInputElement>('input');for(const [index,value] of [[0,'0.5'],[1,'0.25']] as const){inputs[index].value=value;inputs[index].dispatchEvent(new Event('input',{bubbles:true}))}});
  await expect(xy.getByLabel(`X coordinate for ${name}`,{exact:true})).toHaveValue('0.5');await expect(xy.getByLabel(`Y coordinate for ${name}`,{exact:true})).toHaveValue('0.25');await xy.getByLabel(`XY color transition for ${name}`,{exact:true}).fill('123');
  await xy.getByRole('button',{name:`Set xy color for ${name}`,exact:true}).click();await expect(page.getByLabel(`color_x reading for ${name}`,{exact:true})).toContainText('0.5');await expect(page.getByLabel(`color_y reading for ${name}`,{exact:true})).toContainText('0.25');
  const hs=page.getByRole('form',{name:`Hue and saturation for ${name}`,exact:true});await hs.getByLabel(`Hue (degrees) for ${name}`,{exact:true}).fill('180');await hs.getByLabel(`Saturation (%) for ${name}`,{exact:true}).fill('50');await hs.getByRole('button',{name:`Set hue and saturation for ${name}`,exact:true}).click();await expect(page.getByLabel(`hue reading for ${name}`,{exact:true})).toContainText('180');await expect(page.getByLabel(`color_mode reading for ${name}`,{exact:true})).toContainText('hs');
  const ct=page.getByRole('form',{name:`Color temperature for ${name}`,exact:true}),mired=ct.getByLabel(`Color temperature (mired) for ${name}`,{exact:true});await expect(mired).toHaveAttribute('min','153');await expect(mired).toHaveAttribute('max','500');await mired.fill('500');await ct.getByRole('button',{name:`Set color temperature for ${name}`,exact:true}).click();await expect(page.getByLabel(`color_temperature_mired reading for ${name}`,{exact:true})).toContainText('500 mired');await expect(page.getByLabel(`color_mode reading for ${name}`,{exact:true})).toContainText('temperature');
  await mired.fill('501');expect(await mired.evaluate((input:HTMLInputElement)=>input.validity.rangeOverflow)).toBe(true);await mired.fill('250');
  // The interview is in the device page's Maintenance view, reporting in its Settings view.
  const views=page.getByRole('group',{name:`Views of ${name}`});await views.getByRole('button',{name:'Maintenance',exact:true}).click();
  const interview=page.getByRole('region',{name:'Device interview'});await interview.getByRole('button',{name:'Re-interview',exact:true}).click();await interview.getByRole('button',{name:'Keep name, groups and settings',exact:true}).click();await expect(interview.getByRole('status')).toContainText('Interview finished',{timeout:60000});await expect(interview.getByRole('table',{name:'Interviewed endpoints'})).toContainText('0x0104');await expect(interview.getByRole('table',{name:'Interviewed capability attributes'})).toContainText('25 (Hue/saturation, XY, Color temperature)');
  await views.getByRole('button',{name:'Settings',exact:true}).click();
  const reporting=page.getByRole('region',{name:'Reporting configuration'});await reporting.getByLabel('Reported property',{exact:true}).selectOption({label:'temperature · temperature'});await reporting.getByLabel('Change threshold (raw units)',{exact:true}).fill('25');await reporting.getByRole('button',{name:'Apply reporting',exact:true}).click();await expect(reporting.getByText('Device configuration confirmed.',{exact:true})).toBeVisible();await expect(reporting.getByText('25 raw units',{exact:true})).toBeVisible();await reporting.getByRole('button',{name:'Read reporting',exact:true}).click();await expect(reporting.getByText('Device configuration confirmed.',{exact:true})).toBeVisible();
  await page.getByRole('button',{name:'Groups & scenes',exact:true}).click();await page.getByRole('button',{name:'Direct control',exact:true}).click();await page.getByLabel('Binding source').selectOption({label:`${name} · temperature`});await page.getByLabel('Binding destination').selectOption({label:`Coordinator: Native ${backend} network`});await page.getByLabel('Cluster ID').fill('1026');await page.getByRole('button',{name:'Create binding',exact:true}).click();await expect(page.getByRole('article',{name:`Binding ${name} · temperature to Native ${backend} network, cluster 1026`}).getByText('confirmed',{exact:true})).toBeVisible();
  await page.getByRole('button',{name:'Groups & scenes',exact:true}).click();await page.getByRole('button',{name:'Scenes',exact:true}).click();
  await page.getByLabel('Scene name',{exact:true}).fill('Color evening');await page.getByLabel('Scene execution').selectOption('host');
  await page.getByLabel(`${name} · color_xy`,{exact:true}).check();
  await page.getByLabel(`Scene X coordinate for ${name} · color_xy`,{exact:true}).fill('0.5');
  await page.getByLabel(`Scene Y coordinate for ${name} · color_xy`,{exact:true}).fill('0.25');
  await page.getByLabel(`${name} · color_temperature`,{exact:true}).check();
  await expect(page.getByText('Select only one color mode for each light.',{exact:true})).toBeVisible();await expect(page.getByRole('button',{name:'Save scene',exact:true})).toBeDisabled();
  const sceneMired=page.getByLabel(`Scene Color temperature (mired) for ${name} · color_temperature`,{exact:true});await expect(sceneMired).toHaveAttribute('min','153');await expect(sceneMired).toHaveAttribute('max','500');
  await page.getByLabel(`${name} · color_temperature`,{exact:true}).uncheck();await page.getByRole('button',{name:'Save scene',exact:true}).click();
  const colorScene=page.getByRole('article',{name:'Scene Color evening'});await expect(colorScene.getByText('confirmed',{exact:true})).toBeVisible();await colorScene.getByRole('button',{name:'Recall scene'}).click();
  await page.getByRole('button',{name:'Devices',exact:true}).click();await page.getByRole('button',{name,exact:true}).click();await expect(page.getByLabel(`color_x reading for ${name}`,{exact:true})).toContainText('0.5');await expect(page.getByLabel(`color_mode reading for ${name}`,{exact:true})).toContainText('xy');
  await page.getByRole('button',{name:'Groups & scenes',exact:true}).click();await page.getByRole('button',{name:'Scenes',exact:true}).click();await colorScene.getByRole('button',{name:'Edit scene'}).click();await page.getByLabel(`Scene X coordinate for ${name} · color_xy`,{exact:true}).fill('0.25');await page.getByRole('button',{name:'Save scene',exact:true}).click();await expect(colorScene.getByText(`${name} · color_xy: XY 0.25, 0.25`,{exact:true})).toBeVisible();
  await page.reload();await page.getByRole('button',{name:'Groups & scenes',exact:true}).click();await page.getByRole('button',{name:'Scenes',exact:true}).click();await colorScene.getByRole('button',{name:'Recall scene'}).click();await page.getByRole('button',{name:'Devices',exact:true}).click();await page.getByRole('button',{name,exact:true}).click();await expect(page.getByLabel(`color_x reading for ${name}`,{exact:true})).toContainText('0.25');
  await page.getByRole('button',{name:'Groups & scenes',exact:true}).click();await page.getByRole('button',{name:'Scenes',exact:true}).click();await colorScene.getByRole('button',{name:'Remove scene'}).click();await colorScene.getByRole('button',{name:'Confirm removal'}).click();await removed(page,colorScene,'Scene removed.');
  await page.getByLabel('Scene name',{exact:true}).fill('Stored light');await page.getByLabel('Scene execution').selectOption('device');await page.getByLabel('Scene group').selectOption({label:'Native lights'});
  await page.getByLabel(`${name} · output`,{exact:true}).check();await page.getByLabel(`${name} · level`,{exact:true}).check();await page.getByLabel(`${name} · color_xy`,{exact:true}).check();
  await page.getByLabel(`Scene Brightness (0–254) for ${name} · level`,{exact:true}).fill('201');await page.getByLabel(`Scene X coordinate for ${name} · color_xy`,{exact:true}).fill('0.5');await page.getByLabel(`Scene Y coordinate for ${name} · color_xy`,{exact:true}).fill('0.25');
  await page.getByRole('button',{name:'Save scene',exact:true}).click();const storedLight=page.getByRole('article',{name:'Scene Stored light'});await expect(storedLight.getByText('confirmed',{exact:true})).toBeVisible();await storedLight.getByRole('button',{name:'Recall scene'}).click();
  await page.getByRole('button',{name:'Devices',exact:true}).click();await page.getByRole('button',{name,exact:true}).click();await expect(page.getByLabel(`level reading for ${name}`,{exact:true})).toContainText('201');await expect(page.getByLabel(`color_x reading for ${name}`,{exact:true})).toContainText('0.5');
  await page.getByRole('button',{name:'Groups & scenes',exact:true}).click();await page.getByRole('button',{name:'Scenes',exact:true}).click();await storedLight.getByRole('button',{name:'Edit scene'}).click();await page.getByLabel(`${name} · output`,{exact:true}).uncheck();await page.getByLabel(`${name} · color_xy`,{exact:true}).uncheck();await page.getByLabel(`Scene Brightness (0–254) for ${name} · level`,{exact:true}).fill('77');await page.getByRole('button',{name:'Save scene',exact:true}).click();await expect(storedLight.getByText(`${name} · level: Brightness 77/254`,{exact:true})).toBeVisible();
  // The edited scene shows at once; recall only after the device confirmed storing it.
  await expect(storedLight.getByText('confirmed',{exact:true})).toBeVisible();
  await storedLight.getByRole('button',{name:'Recall scene'}).click();await page.getByRole('button',{name:'Devices',exact:true}).click();await page.getByRole('button',{name,exact:true}).click();await expect(page.getByLabel(`level reading for ${name}`,{exact:true})).toContainText('77');
  await page.getByRole('button',{name:'Groups & scenes',exact:true}).click();await page.getByRole('button',{name:'Scenes',exact:true}).click();await storedLight.getByRole('button',{name:'Remove scene'}).click();await storedLight.getByRole('button',{name:'Confirm removal'}).click();await removed(page,storedLight,'Scene removed.');
  await page.getByRole('button',{name:'Networks',exact:true}).click();await expect(page.getByText(backend==='znp'?'0x00124b0000000000':backend==='xbee'?'0x0013a200407e1113':backend==='ezsp'?'0x00124b0001abcdef':'0x00124b000000c0db',{exact:true})).toHaveCount(backend==='ezsp'?1:2);if(backend==='ezsp')await expect(page.getByText('0x1122334455667788',{exact:true})).toBeVisible();
  await expect(page.getByText('Whole network: the coordinator and every router',{exact:true})).toBeVisible();
  await page.getByText('Coordinator capabilities',{exact:true}).click();
  // Every native backend creates networks; EZSP also exports security state, so it lists one unavailable capability fewer.
  // The ZNP emulator reports a Z-Stack build that cannot pair through one router alone, and
  // deCONZ cannot pair with install codes.
  await expect(page.getByText('Not available',{exact:true})).toHaveCount(backend==='ezsp'?1:backend==='znp'||backend==='deconz'?3:2);
  await expect(page.getByText(backend==='ezsp'?'82 bytes':backend==='xbee'?'84 bytes':'Not queried by this backend',{exact:true})).toBeVisible();
  await page.screenshot({path:`test-results/${backend}-network-capabilities.png`,fullPage:true});
  await stop(radio);radio=spawn(radioBinary,['--listen','127.0.0.1:19090','--pan-id','6755'],{stdio:'inherit'});
  // The card says it in plain words and keeps the gateway's own message under Technical details.
  const mismatch=page.getByRole('alert').filter({hasText:'The radio holds a different Zigbee network than the one saved for'});
  await expect(mismatch).toBeVisible();await mismatch.getByText('Technical details',{exact:true}).click();
  await expect(mismatch.getByText('coordinator/network identity mismatch; explicit migration or recovery required',{exact:true})).toBeVisible();await expect(page.getByRole('button',{name:'Open pairing for 1 minute'})).toBeDisabled();
  await expect(page.getByText('Coordinator capabilities',{exact:true})).toHaveCount(0);await expect(page.locator('dt:text-is("Pairing scope") + dd')).toHaveText('Unavailable until attached');
  await page.screenshot({path:`test-results/${backend}-network-recovery.png`,fullPage:true});expect(errors).toEqual([]);
});

});}
