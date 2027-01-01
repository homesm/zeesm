import {test,expect} from '@playwright/test';
import {spawn,type ChildProcess} from 'node:child_process';
import {mkdtemp,writeFile,rm} from 'node:fs/promises';
import {join,resolve} from 'node:path';
import {tmpdir} from 'node:os';
import {randomBytes} from 'node:crypto';
import {stopChildren} from './processes';
// Network creation on the native deCONZ and XBee emulators, each started blank.
const cases=[
  {backend:'deconz',name:'Hallway network',radio:19154,api:18854,extra:'',emulator:'zeesm-deconz-emulator',verified:true},
  {backend:'xbee',name:'Garage network',radio:19164,api:18864,extra:'xbee={api_mode=2}\n',emulator:'zeesm-xbee-emulator',verified:false},
];
for(const c of cases){
  test.describe(c.backend,()=>{
    const network='5d3b1a2e-7c4f-4a8e-9b61-0f2d3c4e5a'+(c.backend==='xbee'?'71':'60');
    const url=`http://127.0.0.1:${c.api}`,token=randomBytes(32).toString('hex');let dir='';const children:ChildProcess[]=[];
    test.beforeAll(async()=>{
      test.setTimeout(60000);
      dir=await mkdtemp(join(tmpdir(),`zeesm-${c.backend}-creation-ui-`));await writeFile(join(dir,'token'),token,{mode:0o600});
      children.push(spawn(`../target/debug/${c.emulator}`,['--listen',`127.0.0.1:${c.radio}`,'--blank'],{stdio:'inherit'}));
      await writeFile(join(dir,'config.toml'),`data_dir=${JSON.stringify(join(dir,'data'))}\n[device_setup]\nenabled=false\n[api]\nunix_socket=""\nlisten="127.0.0.1:${c.api}"\ntoken_file=${JSON.stringify(join(dir,'token'))}\n[ui]\nenabled=true\nassets_dir=${JSON.stringify(resolve('dist'))}\n[[networks]]\nid="${network}"\nname="${c.name}"\nbackend="${c.backend}"\ntransport="tcp:127.0.0.1:${c.radio}"\nmode="attach"\nautostart=false\n${c.extra}`);
      children.push(spawn('../target/debug/zeesm',['serve','--config',join(dir,'config.toml')],{stdio:'inherit'}));
      await expect.poll(async()=>{try{return(await(await fetch(`${url}/api/v1/networks/${network}`,{headers:{Authorization:'Bearer '+token}})).json()).state}catch{return ''}},{timeout:30000}).toBe('stopped');
    });
    test.afterAll(async()=>{await stopChildren(children);if(dir)await rm(dir,{recursive:true,force:true})});
    test(`create a ${c.backend} network, report key readback, start it and pair`,async({page})=>{
      const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));await page.setViewportSize({width:1440,height:1100});
      await page.goto(url);await page.getByRole('button',{name:'Sign in with an API credential'}).click();await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
      await page.getByRole('button',{name:'Networks',exact:true}).click();await page.getByRole('button',{name:'Create network',exact:true}).click();
      const screen=page.getByRole('region',{name:'Network creation',exact:true});await screen.getByRole('combobox',{name:'Zigbee channel',exact:true}).selectOption('25');
      await screen.getByRole('button',{name:'Review creation',exact:true}).click();await page.screenshot({path:`test-results/${c.backend}-creation-review.png`,fullPage:true});
      await page.getByRole('alertdialog',{name:`Create ${c.name}?`,exact:true}).getByRole('button',{name:'Create on blank coordinator',exact:true}).click();
      await expect(screen.getByRole('heading',{name:'Network created',exact:true})).toBeVisible();
      const note=screen.getByRole('note');
      if(c.verified)await expect(note).toHaveCount(0);else await expect(note).toContainText('cannot report its network key');
      await page.screenshot({path:`test-results/${c.backend}-creation-ready.png`,fullPage:true});
      await screen.getByRole('button',{name:'Back to networks',exact:true}).click();
      const card=page.getByRole('article',{name:c.name,exact:true});await card.getByRole('button',{name:'Start network',exact:true}).click();await expect(card.locator('.badge')).toHaveText('Running');
      await card.getByRole('button',{name:'Open pairing for 1 minute',exact:true}).click();await page.getByRole('button',{name:'Devices',exact:true}).click();
      await expect(page.getByRole('button',{name:/Turn .* on/,exact:false}).first()).toBeVisible();await page.screenshot({path:`test-results/${c.backend}-creation-paired.png`,fullPage:true});expect(errors).toEqual([]);
    });
  });
}
// The same adapters holding another network: nothing is erased until the dialog is confirmed.
for(const c of cases){
  test.describe(`${c.backend} erase`,()=>{
    const network='7a1c2e3f-4b5d-4e6f-8a9b-1c2d3e4f5a'+(c.backend==='xbee'?'91':'80');
    const radio=c.radio+5,api=c.api+5,name=c.name.replace('network','workshop network');
    const url=`http://127.0.0.1:${api}`,token=randomBytes(32).toString('hex');let dir='';const children:ChildProcess[]=[];
    test.beforeAll(async()=>{
      test.setTimeout(60000);
      dir=await mkdtemp(join(tmpdir(),`zeesm-${c.backend}-erase-ui-`));await writeFile(join(dir,'token'),token,{mode:0o600});
      children.push(spawn(`../target/debug/${c.emulator}`,['--listen',`127.0.0.1:${radio}`],{stdio:'inherit'}));
      await writeFile(join(dir,'config.toml'),`data_dir=${JSON.stringify(join(dir,'data'))}\n[device_setup]\nenabled=false\n[api]\nunix_socket=""\nlisten="127.0.0.1:${api}"\ntoken_file=${JSON.stringify(join(dir,'token'))}\n[ui]\nenabled=true\nassets_dir=${JSON.stringify(resolve('dist'))}\n[[networks]]\nid="${network}"\nname="${name}"\nbackend="${c.backend}"\ntransport="tcp:127.0.0.1:${radio}"\nmode="attach"\nautostart=false\n${c.extra}`);
      children.push(spawn('../target/debug/zeesm',['serve','--config',join(dir,'config.toml')],{stdio:'inherit'}));
      await expect.poll(async()=>{try{return(await(await fetch(`${url}/api/v1/networks/${network}`,{headers:{Authorization:'Bearer '+token}})).json()).state}catch{return ''}},{timeout:30000}).toBe('stopped');
    });
    test.afterAll(async()=>{await stopChildren(children);if(dir)await rm(dir,{recursive:true,force:true})});
    test(`erase the other network from a ${c.backend} coordinator only after confirmation`,async({page})=>{
      const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));await page.setViewportSize({width:1440,height:1100});
      await page.goto(url);await page.getByRole('button',{name:'Sign in with an API credential'}).click();await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
      await page.getByRole('button',{name:'Networks',exact:true}).click();await page.getByRole('button',{name:'Create network',exact:true}).click();
      const screen=page.getByRole('region',{name:'Network creation',exact:true});await screen.getByRole('combobox',{name:'Zigbee channel',exact:true}).selectOption('20');
      await screen.getByRole('button',{name:'Review creation',exact:true}).click();await page.getByRole('alertdialog',{name:`Create ${name}?`,exact:true}).getByRole('button',{name:'Create on blank coordinator',exact:true}).click();
      const question=screen.getByRole('group',{name:'This coordinator holds another Zigbee network',exact:true});
      await expect(question).toContainText(`To use it for ${name}, the settings of that other network will be erased from the coordinator.`);
      await question.getByRole('button',{name:'Erase the coordinator and create the network',exact:true}).click();
      const dialog=page.getByRole('alertdialog',{name:'Erase the coordinator?',exact:true});
      await expect(dialog).toContainText('This cannot be undone.');
      await page.screenshot({path:`test-results/${c.backend}-erase-confirm.png`,fullPage:true});
      await dialog.getByRole('button',{name:'Erase the coordinator and create the network',exact:true}).click();
      await expect(screen.getByRole('heading',{name:'Network created',exact:true})).toBeVisible({timeout:60000});
      await page.screenshot({path:`test-results/${c.backend}-erase-ready.png`,fullPage:true});
      await screen.getByRole('button',{name:'Back to networks',exact:true}).click();
      const card=page.getByRole('article',{name,exact:true});await card.getByRole('button',{name:'Start network',exact:true}).click();await expect(card.locator('.badge')).toHaveText('Running');
      expect(errors).toEqual([]);
    });
  });
}
