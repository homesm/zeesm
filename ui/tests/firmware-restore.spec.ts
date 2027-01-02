import {test,expect} from '@playwright/test';
import {spawn,type ChildProcess} from 'node:child_process';
import {mkdtemp,writeFile,rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {randomBytes} from 'node:crypto';
import {connect} from 'node:net';
import {stopChildren} from './processes';
// An Ember network whose snapshot was taken on EZSP 14 firmware; the replacement radio runs EZSP
// 19. Recovery says which firmware each side runs and restores onto the new one after confirmation.
const children:ChildProcess[]=[],token=randomBytes(32).toString('hex'),url='http://127.0.0.1:18853';
const network='4a7e2c1d-6b3f-4e8a-9d2c-1f0e3b5a7c92';let directory='';
test.beforeAll(async()=>{
 directory=await mkdtemp(join(tmpdir(),'zeesm-firmware-restore-ui-'));await writeFile(join(directory,'token'),token,{mode:0o600});
 const config=['data_dir='+JSON.stringify(join(directory,'data')),'[api]','unix_socket=""','listen="127.0.0.1:18853"','token_file='+JSON.stringify(join(directory,'token')),'[ui]','enabled=true','assets_dir='+JSON.stringify(resolve('dist')),'[[networks]]','id="'+network+'"','name="Kitchen"','backend="ember"','transport="tcp:127.0.0.1:19153"','mode="attach"'].join('\n');
 await writeFile(join(directory,'config.toml'),config);
 children.push(spawn('../target/debug/zeesm-ezsp-emulator',['--listen','127.0.0.1:19153','--protocol-version','14'],{stdio:'inherit'}));
 children.push(spawn('../target/debug/zeesm',['serve','--config',join(directory,'config.toml')],{stdio:'inherit'}));
 await expect.poll(async()=>{try{return(await(await fetch(url+'/api/v1/resources',{headers:{Authorization:'Bearer '+token}})).json()).items?.length}catch{return 0}}).toBe(1);
});
test.afterAll(async()=>{await stopChildren(children);if(directory)await rm(directory,{recursive:true,force:true})});
test('recovery onto other EmberZNet firmware names both versions and restores after confirmation',async({page})=>{
 test.setTimeout(90000);
 const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));await page.setViewportSize({width:1440,height:1300});
 await page.goto(url);await page.getByRole('button',{name:'Sign in with an API credential'}).click();await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
 await page.getByRole('button',{name:'Networks',exact:true}).click();await page.getByRole('button',{name:'Backups',exact:true}).click();
 const screen=page.getByRole('region',{name:'Network backups'});
 await screen.getByRole('button',{name:'Stop network for backup'}).click();
 await expect(page.getByText('Network stopped. Coordinator snapshot saved.',{exact:true})).toBeVisible({timeout:30000});
 // Replace the stopped radio with a blank NCP on newer firmware, on the same transport.
 const source=children.shift()!;await stopChildren([source]);
 children.unshift(spawn('../target/debug/zeesm-ezsp-emulator',['--listen','127.0.0.1:19153','--no-network','--protocol-version','19'],{stdio:'inherit'}));
 await expect.poll(()=>new Promise<boolean>(ok=>{const s=connect(19153,'127.0.0.1',()=>{s.destroy();ok(true)});s.on('error',()=>ok(false))})).toBe(true);
 const recovery=screen.getByRole('region',{name:'Coordinator recovery'});
 await recovery.getByRole('button',{name:'Recover coordinator',exact:true}).click();
 await page.getByRole('alertdialog',{name:'Recover the coordinator of Kitchen?',exact:true}).getByRole('button',{name:'Recover coordinator',exact:true}).click();
 const card=recovery.getByRole('group',{name:'Other firmware',exact:true});
 await expect(card.getByRole('heading',{name:'The radio runs other firmware than this snapshot',exact:true})).toBeVisible({timeout:30000});
 await expect(card).toContainText(/The snapshot was taken with EmberZNet [\d.]+ \(EZSP 14\)\. The radio now runs EmberZNet [\d.]+ \(EZSP 19\)\./);
 await expect(card).toContainText('Nothing was written yet.');
 await expect(recovery.getByRole('article',{name:'Coordinator recovery operation'}).getByRole('status')).toHaveText('Recovery failed');
 // The card explains it; no notice repeats the API wording.
 await expect(page.getByText('accept_firmware_change')).toHaveCount(0);
 await page.screenshot({path:'test-results/firmware-restore-card.png',fullPage:true});
 // Nothing is written until the restore onto the new firmware is confirmed in the standard dialog.
 await card.getByRole('button',{name:'Restore onto the new firmware',exact:true}).click();
 const question=page.getByRole('alertdialog',{name:'Restore onto the new firmware?',exact:true});
 await expect(question).toContainText('Settings the old firmware kept for itself are not carried over.');
 await question.getByRole('button',{name:'Restore onto the new firmware',exact:true}).click();
 await expect(recovery.getByText('Coordinator security state verified. The network is ready to start.',{exact:true})).toBeVisible({timeout:30000});
 await expect(recovery.getByText(/^Restored onto firmware EmberZNet [\d.]+ \(EZSP 19\); the snapshot came from EmberZNet [\d.]+ \(EZSP 14\)\.$/)).toBeVisible();
 await expect(card).toHaveCount(0);
 await page.screenshot({path:'test-results/firmware-restore-done.png',fullPage:true});
 // The restore records the accepted firmware change; operations carry no confirmation record.
 const operations=await(await fetch(url+'/api/v1/operations',{headers:{Authorization:'Bearer '+token}})).json();
 const restored=operations.items.find((o:{action:string;status:string})=>o.action==='network.recover'&&o.status==='succeeded');
 expect(restored.result.firmware_change.from).toMatch(/^EZSP\/14\//);expect(restored.result.firmware_change.to).toMatch(/^EZSP\/19\//);expect(restored).not.toHaveProperty('confirmation');
 await recovery.getByRole('button',{name:'Start recovered network',exact:true}).click();
 await expect(page.getByText('1 of 1 Zigbee network running',{exact:true})).toBeVisible({timeout:20000});
 await page.setViewportSize({width:390,height:844});expect(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth)).toBe(true);
 expect(errors).toEqual([]);
});
