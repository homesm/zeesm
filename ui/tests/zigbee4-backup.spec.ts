import {test,expect} from '@playwright/test';
import {spawn,type ChildProcess} from 'node:child_process';
import {mkdtemp,writeFile,rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {randomBytes} from 'node:crypto';
import {connect} from 'node:net';
import {stopChildren} from './processes';
// An Ember network whose snapshot holds a Zigbee 4.0 device key that synchronizes APS frame
// counters, which EZSP cannot write back: recovery names the device and restores the rest only
// after the user accepts it.
const children:ChildProcess[]=[],token=randomBytes(32).toString('hex'),url='http://127.0.0.1:18851';
const network='6f2d4c1a-9b3e-4f5a-8c7d-2e1f0a9b8c71';let directory='';
test.beforeAll(async()=>{
 directory=await mkdtemp(join(tmpdir(),'zeesm-zigbee4-backup-ui-'));await writeFile(join(directory,'token'),token,{mode:0o600});
 const config=['data_dir='+JSON.stringify(join(directory,'data')),'[api]','unix_socket=""','listen="127.0.0.1:18851"','token_file='+JSON.stringify(join(directory,'token')),'[ui]','enabled=true','assets_dir='+JSON.stringify(resolve('dist')),'[[networks]]','id="'+network+'"','name="Kitchen"','backend="ember"','transport="tcp:127.0.0.1:19151"','mode="attach"'].join('\n');
 await writeFile(join(directory,'config.toml'),config);
 children.push(spawn('../target/debug/zeesm-ezsp-emulator',['--listen','127.0.0.1:19151','--backup-mode','zigbee4-keys'],{stdio:'inherit'}));
 children.push(spawn('../target/debug/zeesm',['serve','--config',join(directory,'config.toml')],{stdio:'inherit'}));
 await expect.poll(async()=>{try{return(await(await fetch(url+'/api/v1/resources',{headers:{Authorization:'Bearer '+token}})).json()).items?.length}catch{return 0}}).toBe(1);
});
test.afterAll(async()=>{await stopChildren(children);if(directory)await rm(directory,{recursive:true,force:true})});
test('recovery names the Zigbee 4.0 devices it cannot restore completely and restores the rest after confirmation',async({page})=>{
 test.setTimeout(90000);
 const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));await page.setViewportSize({width:1440,height:1300});
 await page.goto(url);await page.getByRole('button',{name:'Sign in with an API credential'}).click();await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
 await page.getByRole('button',{name:'Networks',exact:true}).click();await page.getByRole('button',{name:'Backups',exact:true}).click();
 const screen=page.getByRole('region',{name:'Network backups'});
 await screen.getByRole('button',{name:'Stop network for backup'}).click();
 await expect(page.getByText('Network stopped. Coordinator snapshot saved.',{exact:true})).toBeVisible({timeout:30000});
 // Replace the stopped source radio with a blank NCP on the same transport.
 const source=children.shift()!;await stopChildren([source]);
 children.unshift(spawn('../target/debug/zeesm-ezsp-emulator',['--listen','127.0.0.1:19151','--no-network'],{stdio:'inherit'}));
 await expect.poll(()=>new Promise<boolean>(ok=>{const s=connect(19151,'127.0.0.1',()=>{s.destroy();ok(true)});s.on('error',()=>ok(false))})).toBe(true);
 const recovery=screen.getByRole('region',{name:'Coordinator recovery'});
 await recovery.getByRole('button',{name:'Recover coordinator',exact:true}).click();
 await page.getByRole('alertdialog',{name:'Recover the coordinator of Kitchen?',exact:true}).getByRole('button',{name:'Recover coordinator',exact:true}).click();
 const incomplete=recovery.getByRole('group',{name:'Incomplete restore',exact:true});
 await expect(incomplete.getByRole('heading',{name:'Some Zigbee 4.0 devices cannot be restored completely',exact:true})).toBeVisible({timeout:30000});
 await expect(incomplete.getByRole('listitem')).toHaveText(['0x00124b0000000001']);
 await expect(recovery.getByRole('article',{name:'Coordinator recovery operation'}).getByRole('status')).toHaveText('Recovery failed');
 // The screen explains it; no notice repeats the API wording.
 await expect(page.getByText('accept_incomplete_devices')).toHaveCount(0);
 await page.screenshot({path:'test-results/zigbee4-restore-incomplete.png',fullPage:true});
 // Nothing is written until restoring the rest is confirmed in the standard dialog, which names the devices.
 await incomplete.getByRole('button',{name:'Restore everything else',exact:true}).click();
 const question=page.getByRole('alertdialog',{name:'Restore everything else?',exact:true});
 await expect(question.getByRole('listitem')).toHaveText(['0x00124b0000000001']);
 await question.getByRole('button',{name:'Restore everything else',exact:true}).click();
 await expect(recovery.getByText('Everything else was restored and verified. The network is ready to start.',{exact:true})).toBeVisible({timeout:30000});
 await expect(recovery.getByText('These Zigbee 4.0 devices were not restored completely and may need pairing again:',{exact:true})).toBeVisible();
 await expect(incomplete).toHaveCount(0);
 await page.screenshot({path:'test-results/zigbee4-restore-rest.png',fullPage:true});
 // The restore records the accepted devices; operations carry no confirmation record.
 const operations=await(await fetch(url+'/api/v1/operations',{headers:{Authorization:'Bearer '+token}})).json();
 const restored=operations.items.find((o:{action:string;status:string})=>o.action==='network.recover'&&o.status==='succeeded');
 expect(restored.result.incomplete_devices).toEqual(['0x00124b0000000001']);expect(restored.result.security_state_verified).toBe(false);expect(restored).not.toHaveProperty('confirmation');
 await recovery.getByRole('button',{name:'Start recovered network',exact:true}).click();
 await expect(page.getByText('1 of 1 Zigbee network running',{exact:true})).toBeVisible({timeout:20000});
 await page.setViewportSize({width:390,height:844});expect(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth)).toBe(true);
 expect(errors).toEqual([]);
});
