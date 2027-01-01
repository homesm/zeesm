import {test,expect} from '@playwright/test';
import {spawn,type ChildProcess} from 'node:child_process';
import {mkdtemp,writeFile,rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {randomBytes} from 'node:crypto';
import {stopChildren} from './processes';
const children:ChildProcess[]=[],token=randomBytes(32).toString('hex'),url='http://127.0.0.1:18901';
const headers={Authorization:'Bearer '+token};
let directory='';
test.beforeAll(async()=>{
  directory=await mkdtemp(join(tmpdir(),'zeesm-group-lights-ui-'));
  await writeFile(join(directory,'token'),token,{mode:0o600});
  await writeFile(join(directory,'config.toml'),[
    'schema_version=1','data_dir='+JSON.stringify(join(directory,'data')),
    '[api]','unix_socket=""','listen="127.0.0.1:18901"','token_file='+JSON.stringify(join(directory,'token')),
    '[ui]','enabled=true','assets_dir='+JSON.stringify(resolve('dist')),
    '[[networks]]','id="fdc49662-98a4-47ed-a3ed-8dbd045c3e2d"','name="Living room network"','backend="emulator"','transport="tcp:127.0.0.1:19201"','mode="attach"'
  ].join('\n'));
  // A color light with brightness, a temperature sensor and a plain switch.
  children.push(spawn('../target/debug/zeesm-emulator',['--listen','127.0.0.1:19201','--devices','3','--standard-capabilities','--color-capabilities','25'],{stdio:'inherit'}));
  children.push(spawn('../target/debug/zeesm',['serve','--config',join(directory,'config.toml')],{stdio:'inherit'}));
  await expect.poll(async()=>{try{const items=(await(await fetch(url+'/api/v1/resources',{headers})).json()).items;return items?.length===3&&items.some((r:any)=>r.components.some((c:any)=>c.key==='color_xy'))}catch{return false}},{timeout:20000}).toBe(true);
});
test.afterAll(async()=>{await stopChildren(children);if(directory)await rm(directory,{recursive:true,force:true})});

async function operation(action:string){
  const items=(await(await fetch(url+'/api/v1/operations?limit=100',{headers})).json()).items;
  return items.filter((o:any)=>o.action===action).sort((a:any,b:any)=>b.updated_at.localeCompare(a.updated_at))[0];
}
async function reading(ieee:string,key:string,property:string){
  const resource=(await(await fetch(url+'/api/v1/resources',{headers})).json()).items.find((r:any)=>r.external_ids.ieee===ieee);
  const component=resource.components.find((c:any)=>c.key===key);
  const state=(await(await fetch(`${url}/api/v1/resources/${resource.id}/state`,{headers})).json()).items;
  return state.find((v:any)=>v.path===`${component.id}/${property}`)?.observation?.value;
}

test('groups get a number automatically and show the light controls their members offer',async({page})=>{
  test.setTimeout(90000);
  const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));
  const sent:Record<string,any>[]=[];page.on('request',r=>{if(r.method()==='POST'&&r.url().endsWith('/api/v1/operations'))sent.push(r.postDataJSON());});
  await page.setViewportSize({width:1440,height:1050});
  await page.goto(url);await page.getByRole('button',{name:'Sign in with an API credential'}).click();await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
  await page.getByRole('button',{name:'Groups & scenes',exact:true}).click();

  // The create form asks only for a name and members; the number sits under Advanced.
  await expect(page.getByRole('heading',{name:'Create a group'})).toBeVisible();
  await expect(page.getByLabel('Zigbee group ID')).toBeHidden();
  await expect(page.getByText('No groups yet. Create a group to control several devices together.')).toBeVisible();
  await page.getByLabel('Group name',{exact:true}).fill('Living room lights');
  await page.getByLabel('Emulated switch · output',{exact:true}).check();await page.getByLabel('Emulated switch 3 · output',{exact:true}).check();
  await page.screenshot({path:'test-results/group-create-desktop.png',fullPage:true});
  await page.getByRole('button',{name:'Create group',exact:true}).click();
  await expect.poll(()=>sent.find(b=>b.action==='group.create')?.arguments).toEqual({name:'Living room lights',members:expect.any(Array)});
  expect(sent.find(b=>b.action==='group.create').arguments.zigbee_group_id).toBeUndefined();
  const lights=page.getByRole('article',{name:'Group Living room lights'});
  await expect(lights.getByText('Group 1 · 2/2 members confirmed')).toBeVisible();

  // The light offers brightness and color; the plain switch only takes part in on/off.
  const controls=lights.getByRole('region',{name:'Light controls for Living room lights'});
  const picker=controls.getByRole('region',{name:'Light color for Living room lights'});
  await expect(controls.getByLabel('Brightness for Living room lights',{exact:true})).toBeVisible();
  await expect(picker.getByRole('slider',{name:'Color wheel for Living room lights',exact:true})).toBeVisible();
  await expect(picker.getByRole('button',{name:'Warm white',exact:true})).toBeVisible();
  await expect(picker.getByLabel('Warmth for Living room lights',{exact:true})).toBeVisible();
  // Exact values wait under Advanced.
  await expect(controls.getByRole('form',{name:'Color temperature for Living room lights',exact:true})).toBeHidden();
  await expect(controls.getByText('Only lights that support a setting receive it. Other members stay as they are.')).toBeVisible();
  await controls.getByLabel('Brightness for Living room lights',{exact:true}).fill('40');
  await expect(controls.getByText('40%')).toBeVisible();
  await controls.getByRole('button',{name:'Set brightness for Living room lights',exact:true}).click();
  await expect.poll(()=>sent.find(b=>b.action==='group.level.set')?.arguments).toEqual({level:102,with_on_off:true});
  await expect.poll(async()=>(await operation('group.level.set'))?.status).toBe('succeeded');
  await expect.poll(()=>reading('0x00124b0000000001','level','level')).toBe(102);
  // Warmth is picked in Kelvin and sent in mired inside the range the members share.
  await picker.getByLabel('Warmth for Living room lights',{exact:true}).fill('3330');
  await expect(picker.locator('.warmth output')).toHaveText('Neutral white · 3330 K');
  await expect.poll(()=>sent.find(b=>b.action==='group.color.temperature.set')?.arguments).toEqual({mired:300,transition_ms:0});
  await expect.poll(async()=>(await operation('group.color.temperature.set'))?.status).toBe('succeeded');
  await expect.poll(()=>reading('0x00124b0000000001','color_temperature','color_temperature_mired')).toBe(300);
  await picker.getByText('Advanced: exact values',{exact:true}).click();
  for(const form of ['Color temperature','XY color','Hue and saturation'])await expect(controls.getByRole('form',{name:`${form} for Living room lights`,exact:true})).toBeVisible();
  await expect(controls.getByText('153–500')).toBeVisible();
  await lights.scrollIntoViewIfNeeded();
  await lights.screenshot({path:'test-results/group-lights-desktop.png'});

  // A specific number is still available for people who need one.
  await page.getByLabel('Group name',{exact:true}).fill('Plugs');
  await page.getByLabel('Emulated switch · output',{exact:true}).uncheck();await page.getByLabel('Emulated switch 3 · output',{exact:true}).check();
  await page.getByText('Advanced',{exact:true}).click();
  await expect(page.getByText('Leave empty and the gateway picks a free number. Enter one only to match a number another system already uses.')).toBeVisible();
  await page.getByLabel('Zigbee group ID').fill('4000');
  await page.screenshot({path:'test-results/group-create-advanced-desktop.png',fullPage:true});
  await page.getByRole('button',{name:'Create group',exact:true}).click();
  const plugs=page.getByRole('article',{name:'Group Plugs'});
  await expect(plugs.getByText('Group 4000 · 1/1 members confirmed')).toBeVisible();
  await expect(plugs.getByRole('button',{name:'Turn group on'})).toBeVisible();
  await expect(plugs.getByRole('region')).toHaveCount(0);

  await page.setViewportSize({width:390,height:844});
  await expect.poll(()=>page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth)).toBe(true);
  await page.getByRole('heading',{name:'Create a group'}).scrollIntoViewIfNeeded();
  await page.screenshot({path:'test-results/group-create-mobile.png'});
  await lights.scrollIntoViewIfNeeded();
  await lights.screenshot({path:'test-results/group-lights-mobile.png'});
  expect(errors).toEqual([]);
});
