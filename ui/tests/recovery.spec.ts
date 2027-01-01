import {test,expect} from '@playwright/test';
import {randomBytes} from 'node:crypto';
import {stopChildren} from './processes';
import {expectAccessible,expectNoSidewaysScroll} from './axe';
import {close,gateway,networkNamed,operation,radio,signIn} from './gateways';
// The states a network can end up in, explained on its card with the way back, and the network
// settings of an administrator of one network.

test('an unfinished restore is checked from the network card and the network starts again',async({page})=>{
  test.setTimeout(240000);
  const network='2e7c4a91-6b3d-4f58-9a1e-0c2b3d4e5f61';
  const g=await gateway(18916,['[[networks]]','id="'+network+'"','name="Kitchen"','backend="ember"','transport="tcp:127.0.0.1:19621"','mode="attach"','recovery="manual"'],[['zeesm-ezsp-emulator',['--listen','127.0.0.1:19621']]]);
  try{
    const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));await page.setViewportSize({width:1280,height:1100});
    await expect.poll(async()=>(await networkNamed(g,'Kitchen')).state,{timeout:30000}).toBe('ready');
    await signIn(page,g);
    await page.getByRole('button',{name:'Networks',exact:true}).click();
    const card=page.getByRole('article',{name:'Kitchen'});
    await card.getByRole('button',{name:'Stop network',exact:true}).click();
    await expect(page.getByText('Network stopped. Coordinator snapshot saved.',{exact:true})).toBeVisible({timeout:60000});
    // A blank replacement radio whose first readback after the restore is lost.
    await stopChildren([g.children.shift()!]);
    await radio(g,'zeesm-ezsp-emulator',['--listen','127.0.0.1:19621','--no-network','--restore-mode','lost-readback'],true);
    await card.getByRole('button',{name:'Start network',exact:true}).click();
    const choice=card.getByRole('group',{name:'Radio without a network'});
    await choice.getByRole('button',{name:'Restore the last backup',exact:true}).click({timeout:60000});
    await page.getByRole('alertdialog',{name:'Restore the last backup of Kitchen?',exact:true}).getByRole('button',{name:'Restore the last backup',exact:true}).click();
    // The write could not be confirmed: the card says so and offers the check.
    const unfinished=card.getByRole('alert',{name:'Unfinished restore'});
    await expect(unfinished).toContainText('A restore onto the radio did not finish, so zeesm cannot tell what the radio holds now.',{timeout:90000});
    await expect(card.getByRole('button',{name:'Start network',exact:true})).toBeDisabled();
    await expectAccessible(page,'network card with an unfinished restore');
    await unfinished.getByRole('button',{name:'Check the restore',exact:true}).click();
    const question=page.getByRole('alertdialog',{name:'Check the restore of Kitchen?',exact:true});
    await expect(question).toContainText('Devices stay paired');
    await question.getByRole('button',{name:'Check the restore',exact:true}).click();
    await expect(page.locator('.feedback')).toHaveText('Coordinator restored. Start the network to use it.',{timeout:90000});
    await expect(unfinished).toHaveCount(0);
    await card.getByRole('button',{name:'Start network',exact:true}).click();
    await expect(page.getByText('1 of 1 Zigbee network running',{exact:true})).toBeVisible({timeout:60000});
    expect(errors).toEqual([]);
  }finally{await close(g)}
});

test('an unfinished restore can be left for a fresh network from the network card',async({page})=>{
  test.setTimeout(240000);
  const network='4a9e6c13-8d5f-4b7a-9c3e-2f4d5e6a7b83';
  const g=await gateway(18940,['[[networks]]','id="'+network+'"','name="Pantry"','backend="ember"','transport="tcp:127.0.0.1:19640"','mode="attach"','recovery="manual"'],[['zeesm-ezsp-emulator',['--listen','127.0.0.1:19640']]]);
  try{
    const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));await page.setViewportSize({width:1280,height:1100});
    await expect.poll(async()=>(await networkNamed(g,'Pantry')).state,{timeout:30000}).toBe('ready');
    await signIn(page,g);
    await page.getByRole('button',{name:'Networks',exact:true}).click();
    const card=page.getByRole('article',{name:'Pantry'});
    await card.getByRole('button',{name:'Stop network',exact:true}).click();
    await expect(page.getByText('Network stopped. Coordinator snapshot saved.',{exact:true})).toBeVisible({timeout:60000});
    await stopChildren([g.children.shift()!]);
    await radio(g,'zeesm-ezsp-emulator',['--listen','127.0.0.1:19640','--no-network','--restore-mode','lost-readback'],true);
    await card.getByRole('button',{name:'Start network',exact:true}).click();
    await card.getByRole('group',{name:'Radio without a network'}).getByRole('button',{name:'Restore the last backup',exact:true}).click({timeout:60000});
    await page.getByRole('alertdialog',{name:'Restore the last backup of Pantry?',exact:true}).getByRole('button',{name:'Restore the last backup',exact:true}).click();
    const unfinished=card.getByRole('alert',{name:'Unfinished restore'});
    await expect(unfinished).toContainText('You can also start a fresh network instead; the unfinished restore then ends.',{timeout:90000});
    // The owner gives up on the old network: the radio is blank again, and a fresh network ends
    // the restore.
    await stopChildren([g.children.shift()!]);
    await radio(g,'zeesm-ezsp-emulator',['--listen','127.0.0.1:19640','--no-network'],true);
    await unfinished.getByRole('button',{name:'Start a fresh network',exact:true}).click();
    const question=page.getByRole('alertdialog',{name:'Start a fresh network?',exact:true});
    await expect(question).toContainText('A fresh network gets new security keys.');
    await question.getByRole('button',{name:'Start a fresh network',exact:true}).click();
    await expect(unfinished).toHaveCount(0,{timeout:90000});
    await expect.poll(async()=>(await networkNamed(g,'Pantry')).lifecycle_operation??null,{timeout:30000}).toBeNull();
    await card.getByRole('button',{name:'Start network',exact:true}).click();
    await expect(page.getByText('1 of 1 Zigbee network running',{exact:true})).toBeVisible({timeout:60000});
    expect(errors).toEqual([]);
  }finally{await close(g)}
});

test('a start that cannot reach the radio is explained in plain words with the way to check it',async({page})=>{
  test.setTimeout(120000);
  const network='3f8d5b02-7c4e-4a69-8b2f-1d3c4e5f6a72';
  // Nothing listens at the radio's address.
  const g=await gateway(18917,['[[networks]]','id="'+network+'"','name="Attic"','backend="ember"','transport="tcp:127.0.0.1:19622"','mode="attach"','autostart=false','reconnect=false'],[]);
  try{
    await page.setViewportSize({width:1280,height:1000});
    await signIn(page,g);
    await page.getByRole('button',{name:'Networks',exact:true}).click();
    const card=page.getByRole('article',{name:'Attic'});
    await card.getByRole('button',{name:'Start network',exact:true}).click();
    const problem=card.getByRole('alert').filter({hasText:'zeesm cannot reach the radio.'});
    await expect(problem).toContainText('Check that the coordinator is powered and connected, and that its address or serial port is right.',{timeout:60000});
    await expect(problem.getByText('Technical details',{exact:true})).toBeVisible();
    await expectAccessible(page,'network card after a failed start');
    await page.setViewportSize({width:390,height:844});
    await expectNoSidewaysScroll(page,'network card after a failed start on a phone');
    await problem.getByRole('button',{name:'Check the radio',exact:true}).click();
    await expect(page).toHaveURL(/#\/networks\/coordinators$/);
    await expect(page.getByRole('article',{name:'Attic radio'}).getByRole('button',{name:'Check firmware',exact:true})).toBeVisible();
  }finally{await close(g)}
});

test('an administrator of one network changes its own settings without gateway configuration access',async({page})=>{
  test.setTimeout(120000);
  const network='4a9e6c13-8d5f-4b7a-9c30-2e4d5f6a7b83',operator=randomBytes(32).toString('hex');
  const g=await gateway(18918,['[[networks]]','id="'+network+'"','name="Living room"','backend="emulator"','transport="tcp:127.0.0.1:19623"','mode="attach"',
    '[[api.credentials]]','principal="operator"','token_file="{dir}/operator-token"','scopes=["read","network.manage"]','networks=["'+network+'"]'],
    [['zeesm-emulator',['--listen','127.0.0.1:19623','--network-id',network]]],{files:{'operator-token':operator}});
  try{
    const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));await page.setViewportSize({width:1280,height:1000});
    await expect.poll(async()=>(await networkNamed(g,'Living room')).state,{timeout:30000}).toBe('ready');
    await signIn(page,g,operator);
    await page.getByRole('button',{name:'Networks',exact:true}).click();
    const card=page.getByRole('article',{name:'Living room'});
    // Gateway configuration stays with gateway administrators; the network's own settings do not.
    await expect(card.getByRole('button',{name:'Edit network',exact:true})).toHaveCount(0);
    await expect(page.getByRole('button',{name:'Coordinators',exact:true})).toHaveCount(0);
    await card.getByRole('button',{name:'Network settings',exact:true}).click();
    const form=page.getByRole('region',{name:'Network settings'});
    await expect(form.getByLabel('Network name')).toHaveValue('Living room');
    await expect(form.getByLabel('Requested transmit power (dBm)')).toBeDisabled();
    await expectAccessible(page,'network settings of one network');
    await form.getByLabel('Network name').fill('Lounge');
    await form.getByLabel('Start with daemon').uncheck();
    await form.getByLabel('Keep trying for').selectOption('3600');
    await form.getByRole('button',{name:'Save settings',exact:true}).click();
    await expect(form.getByText('Network settings saved.',{exact:true})).toBeVisible({timeout:30000});
    const saved=await networkNamed(g,'Lounge');
    expect({autostart:saved.autostart,limit:saved.reconnect_limit_seconds,state:saved.state}).toEqual({autostart:false,limit:3600,state:'ready'});
    await expect(page.getByRole('article',{name:'Lounge'})).toBeVisible();
    // Nothing changed is refused in the form without a request.
    await form.getByRole('button',{name:'Save settings',exact:true}).click();
    await expect(form.getByRole('alert')).toHaveText('Nothing changed.');
    await page.setViewportSize({width:390,height:844});
    await expectNoSidewaysScroll(page,'network settings on a phone');
    expect(errors).toEqual([]);
  }finally{await close(g)}
});

test('a host-stack network changes its network key after the standard question',async({page})=>{
  test.setTimeout(150000);
  const network='5b0f7d24-9e6a-4c8b-8d41-3f5e6a7b8c94';
  const g=await gateway(18919,['[host_stack]','enabled=true','[[networks]]','id="'+network+'"','name="Workshop"','backend="zhs"','transport="tcp:127.0.0.1:19624"','mode="attach"','autostart=false'],
    [['zeesm-rcp-emulator',['--listen','127.0.0.1:19624','--hwaddr','00:12:4b:00:00:00:00:21','--devices','light','--seed','11']]]);
  try{
    const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));await page.setViewportSize({width:1280,height:1000});
    const stopped=await networkNamed(g,'Workshop');
    expect((await operation(g,{kind:'network',id:network},'network.create',{channel:15},stopped.revision)).status).toBe('succeeded');
    const created=await networkNamed(g,'Workshop');
    expect((await operation(g,{kind:'network',id:network},'network.start',{},created.revision)).status).toBe('succeeded');
    await signIn(page,g);
    await page.getByRole('button',{name:'Networks',exact:true}).click();
    const card=page.getByRole('article',{name:'Workshop'});
    await card.getByRole('button',{name:'Change the network key',exact:true}).click();
    const panel=card.getByRole('region',{name:'Network key'});
    await expect(panel).toContainText('loses the network until it joins again');
    await expectAccessible(page,'network key panel');
    await panel.getByRole('button',{name:'Change network key',exact:true}).click();
    const question=page.getByRole('alertdialog',{name:'Change the network key of Workshop?',exact:true});
    await question.getByRole('button',{name:'Cancel',exact:true}).click();
    await expect(question).toHaveCount(0);
    await panel.getByRole('button',{name:'Change network key',exact:true}).click();
    await question.getByRole('button',{name:'Change network key',exact:true}).click();
    await expect(panel.getByRole('status').filter({hasText:'The network switched to key'})).toContainText(/The network switched to key \d+\. \d+ devices? (was|were) sent the new key\./,{timeout:90000});
    expect(errors).toEqual([]);
  }finally{await close(g)}
});
