import {test,expect} from '@playwright/test';
import {spawn,type ChildProcess} from 'node:child_process';
import {mkdtemp,writeFile,rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {randomBytes} from 'node:crypto';
import {stopChildren} from './processes';
// An EmberZNet 9 radio whose 16-entry Zigbee 4.0 key table holds 9 keys: the network lists
// Zigbee 3.0 and 4.0, a snapshot counts the keys, the backups screen shows the count and the
// network card warns that the table is nearly full.
const children:ChildProcess[]=[],token=randomBytes(32).toString('hex'),url='http://127.0.0.1:18854';
const network='6f2d4c1a-9b3e-4f5a-8c7d-2e1f0a9b8c72';let directory='';
test.beforeAll(async()=>{
 directory=await mkdtemp(join(tmpdir(),'zeesm-zigbee4-keytable-ui-'));await writeFile(join(directory,'token'),token,{mode:0o600});
 const config=['data_dir='+JSON.stringify(join(directory,'data')),'[api]','unix_socket=""','listen="127.0.0.1:18854"','token_file='+JSON.stringify(join(directory,'token')),'[ui]','enabled=true','assets_dir='+JSON.stringify(resolve('dist')),'[[networks]]','id="'+network+'"','name="Kitchen"','backend="ember"','transport="tcp:127.0.0.1:19154"','mode="attach"'].join('\n');
 await writeFile(join(directory,'config.toml'),config);
 children.push(spawn('../target/debug/zeesm-ezsp-emulator',['--listen','127.0.0.1:19154','--backup-mode','key-table-nearly-full','--stack-version','9110'],{stdio:'inherit'}));
 children.push(spawn('../target/debug/zeesm',['serve','--config',join(directory,'config.toml')],{stdio:'inherit'}));
 await expect.poll(async()=>{try{return(await(await fetch(url+'/api/v1/resources',{headers:{Authorization:'Bearer '+token}})).json()).items?.length}catch{return 0}}).toBe(1);
});
test.afterAll(async()=>{await stopChildren(children);if(directory)await rm(directory,{recursive:true,force:true})});
test('a snapshot counts the radio key table and the network warns before it fills',async({page})=>{
 test.setTimeout(60000);
 const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));await page.setViewportSize({width:1440,height:1100});
 await page.goto(url);await page.getByRole('button',{name:'Sign in with an API credential'}).click();await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
 await page.getByRole('button',{name:'Networks',exact:true}).click();
 // No count yet, so no warning.
 await expect(page.getByText('1 of 1 Zigbee network running',{exact:true})).toBeVisible({timeout:20000});
 await expect(page.getByText(/key table is/)).toHaveCount(0);
 await page.getByRole('button',{name:'Backups',exact:true}).click();
 const screen=page.getByRole('region',{name:'Network backups'});
 await screen.getByRole('button',{name:'Save coordinator snapshot',exact:true}).click();
 const snapshot=screen.getByRole('article',{name:'Coordinator snapshot',exact:true});
 await expect(snapshot.getByRole('status')).toContainText('Snapshot succeeded',{timeout:30000});
 await expect(snapshot.getByText('Zigbee 4.0 key table: 9 of 16 in use.',{exact:true})).toBeVisible();
 await page.screenshot({path:'test-results/zigbee4-keytable-snapshot.png',fullPage:true});
 await screen.getByRole('button',{name:'Back to networks',exact:true}).click();
 const notice=page.getByText('The Zigbee 4.0 key table is nearly full: 9 of 16 keys are in use. New Zigbee 4.0 devices may not be able to join.',{exact:false});
 await expect(notice).toBeVisible();
 await expect(notice).toContainText('Counted at');
 // EmberZNet 9 firmware runs Zigbee 4.0 key negotiation itself; the card shows the count.
 const row=(term:string)=>page.getByRole('term').filter({hasText:new RegExp('^'+term+'$')}).locator('xpath=following-sibling::dd[1]');
 await expect(row('Firmware')).toContainText('EmberZNet 9.1.1.0');
 await expect(row('Zigbee version')).toHaveText('Zigbee 3.0, Zigbee 4.0');
 await expect(row('Zigbee 4.0 key table')).toHaveText('9 of 16 in use');
 await expect(page.getByRole('term').filter({hasText:/^Zigbee 4.0 key exchange$/})).toHaveCount(0);
 await page.screenshot({path:'test-results/zigbee4-keytable-warning.png',fullPage:true});
 // The count is part of the published network record.
 const record=await(await fetch(url+'/api/v1/networks/'+network,{headers:{Authorization:'Bearer '+token}})).json();
 expect(record.key_table.used).toBe(9);expect(record.key_table.size).toBe(16);
 await page.setViewportSize({width:390,height:844});expect(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth)).toBe(true);
 await page.screenshot({path:'test-results/zigbee4-keytable-warning-mobile.png',fullPage:true});
 expect(errors).toEqual([]);
});
