import {test,expect} from '@playwright/test';
import {spawn,type ChildProcess} from 'node:child_process';
import {mkdtemp,writeFile,rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {randomBytes} from 'node:crypto';
import {connect} from 'node:net';
import {stopChildren} from './processes';
// An Ember network whose radio is replaced by a blank one: Start offers, in place on the network
// card, to restore the last backup or to start a fresh network on the same record.
const children:ChildProcess[]=[],token=randomBytes(32).toString('hex'),url='http://127.0.0.1:18857';
const network='7d2c9e41-5a3b-4f6c-8e1d-0b9a2c3d4e5f';let directory='';
const listening=()=>new Promise<boolean>(ok=>{const s=connect(19157,'127.0.0.1',()=>{s.destroy();ok(true)});s.on('error',()=>ok(false))});
async function blankRadio(){
 const radio=children.shift()!;await stopChildren([radio]);
 children.unshift(spawn('../target/debug/zeesm-ezsp-emulator',['--listen','127.0.0.1:19157','--no-network'],{stdio:'inherit'}));
 await expect.poll(listening).toBe(true);
}
test.beforeAll(async()=>{
 directory=await mkdtemp(join(tmpdir(),'zeesm-blank-radio-ui-'));await writeFile(join(directory,'token'),token,{mode:0o600});
 const config=['data_dir='+JSON.stringify(join(directory,'data')),'[api]','unix_socket=""','listen="127.0.0.1:18857"','token_file='+JSON.stringify(join(directory,'token')),'[ui]','enabled=true','assets_dir='+JSON.stringify(resolve('dist')),'[[networks]]','id="'+network+'"','name="Kitchen"','backend="ember"','transport="tcp:127.0.0.1:19157"','mode="attach"','recovery="manual"'].join('\n');
 await writeFile(join(directory,'config.toml'),config);
 children.push(spawn('../target/debug/zeesm-ezsp-emulator',['--listen','127.0.0.1:19157'],{stdio:'inherit'}));
 children.push(spawn('../target/debug/zeesm',['serve','--config',join(directory,'config.toml')],{stdio:'inherit'}));
 await expect.poll(async()=>{try{return(await(await fetch(url+'/api/v1/resources',{headers:{Authorization:'Bearer '+token}})).json()).items?.length}catch{return 0}}).toBe(1);
});
test.afterAll(async()=>{await stopChildren(children);if(directory)await rm(directory,{recursive:true,force:true})});
test('a blank radio offers to restore the last backup or start a fresh network in place',async({page})=>{
 test.setTimeout(120000);
 const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));await page.setViewportSize({width:1440,height:1300});
 await page.goto(url);await page.getByRole('button',{name:'Sign in with an API credential'}).click();await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
 await page.getByRole('button',{name:'Networks',exact:true}).click();
 const card=page.getByRole('article',{name:'Kitchen'}),choice=card.getByRole('group',{name:'Radio without a network'});
 await card.getByRole('button',{name:'Stop network',exact:true}).click();
 await expect(page.getByText('Network stopped. Coordinator snapshot saved.',{exact:true})).toBeVisible({timeout:30000});
 // The radio is replaced by a blank one: Start writes nothing and offers both choices.
 await blankRadio();
 await card.getByRole('button',{name:'Start network',exact:true}).click();
 await expect(choice).toContainText('This radio has no network. Restore the last backup, or start a fresh network here.',{timeout:30000});
 await expect(choice.getByRole('button',{name:'Restore the last backup',exact:true})).toBeVisible();
 await expect(choice.getByRole('button',{name:'Start a fresh network',exact:true})).toBeVisible();
 // The gateway's own wording stays behind Technical details.
 await expect(choice.getByText('Technical details')).toBeVisible();await expect(card.getByRole('alert')).toHaveCount(0);
 await page.screenshot({path:'test-results/blank-radio-card.png',fullPage:true});
 // Restore the last backup after the standard question, then start the restored network.
 await choice.getByRole('button',{name:'Restore the last backup',exact:true}).click();
 const restore=page.getByRole('alertdialog',{name:'Restore the last backup of Kitchen?',exact:true});
 await expect(restore).toContainText('Devices stay paired');
 await restore.getByRole('button',{name:'Restore the last backup',exact:true}).click();
 await expect(page.getByText('Coordinator restored. Start the network to use it.',{exact:true})).toBeVisible({timeout:30000});
 await expect(choice).toHaveCount(0);
 await card.getByRole('button',{name:'Start network',exact:true}).click();
 await expect(page.getByText('1 of 1 Zigbee network running',{exact:true})).toBeVisible({timeout:30000});
 // Blank again: a fresh network names what happens to the device before it is created.
 await card.getByRole('button',{name:'Stop network',exact:true}).click();
 await expect(page.getByText('Network stopped. Coordinator snapshot saved.',{exact:true})).toBeVisible({timeout:30000});
 await blankRadio();
 await card.getByRole('button',{name:'Start network',exact:true}).click();
 await choice.getByRole('button',{name:'Start a fresh network',exact:true}).click({timeout:30000});
 const confirm=page.getByRole('alertdialog',{name:'Start a fresh network?',exact:true});
 await expect(confirm).toContainText('Your 1 device will need to pair again; it keeps its name and settings when you pair it.');
 await expect(confirm).toContainText('Backups of the old network are kept.');
 await page.screenshot({path:'test-results/blank-radio-fresh.png',fullPage:true});
 await confirm.getByRole('button',{name:'Start a fresh network',exact:true}).click();
 await expect(choice).toHaveCount(0,{timeout:30000});
 // The fresh network replaced the identity; the device record waits to pair again.
 const creation=async()=>(await(await fetch(url+'/api/v1/operations',{headers:{Authorization:'Bearer '+token}})).json()).items.find((o:{action:string})=>o.action==='network.create');
 await expect.poll(async()=>(await creation())?.status,{timeout:30000}).toBe('succeeded');
 const created=await creation();expect(created.result.devices_to_pair_again).toBe(1);expect(created).not.toHaveProperty('confirmation');
 await card.getByRole('button',{name:'Start network',exact:true}).click();
 await expect(page.getByText('1 of 1 Zigbee network running',{exact:true})).toBeVisible({timeout:30000});
 await page.setViewportSize({width:390,height:844});expect(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth)).toBe(true);
 expect(errors).toEqual([]);
});
