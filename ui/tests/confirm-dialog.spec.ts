import {test,expect,type Page,type Request} from '@playwright/test';
import {spawn,spawnSync,type ChildProcess} from 'node:child_process';
import {mkdtemp,writeFile,readFile,rm} from 'node:fs/promises';
import {createServer,type Server} from 'node:http';
import {join,resolve} from 'node:path';
import {tmpdir} from 'node:os';
import {randomBytes} from 'node:crypto';
import {stopChildren} from './processes';
// The standard question before a dangerous action, shown with network removal: networks without a
// radio need no coordinator emulator. Spare network is never removed; Old network is removed once.
const spare='5b1e7c2d-3a4f-4b6c-9d8e-0f1a2b3c4d5e',old='6c2f8d3e-4b5a-4c7d-8e9f-1a2b3c4d5e6f',url='http://127.0.0.1:18887';
const token=randomBytes(32).toString('hex'),headers={Authorization:'Bearer '+token};
let dir='',source:Server|null=null;const children:ChildProcess[]=[];
type Operation={action:string;status:string;target:{id:string}};
const removals=async(id:string):Promise<Operation[]>=>(await(await fetch(`${url}/api/v1/operations`,{headers})).json()).items.filter((o:Operation)=>o.action==='network.remove'&&o.target.id===id);
test.beforeAll(async()=>{
  test.setTimeout(60000);
  // German comes from the language packs, offered by a local source like a release host.
  const generated=spawnSync(process.execPath,['scripts/i18n.mjs','index'],{encoding:'utf8'});expect(generated.status,generated.stderr).toBe(0);
  source=createServer(async(request,response)=>{const name=(request.url||'').replace(/^\/packs\//,'');if(!/^[A-Za-z-]+\.json$/.test(name)){response.writeHead(404).end();return;}try{response.writeHead(200,{'content-type':'application/json'}).end(await readFile(join('dist-languages',name)));}catch{response.writeHead(404).end();}});
  await new Promise<void>(done=>source!.listen(19289,'127.0.0.1',done));
  dir=await mkdtemp(join(tmpdir(),'zeesm-confirm-dialog-ui-'));await writeFile(join(dir,'token'),token,{mode:0o600});
  await writeFile(join(dir,'config.toml'),`schema_version=1\ndata_dir=${JSON.stringify(join(dir,'data'))}\n[backup]\nautomatic_refresh=false\n[device_setup]\nenabled=false\n[api]\nunix_socket=""\nlisten="127.0.0.1:18887"\ntoken_file=${JSON.stringify(join(dir,'token'))}\n[ui]\nenabled=true\nassets_dir=${JSON.stringify(resolve('dist'))}\nlanguage_packs_url="http://127.0.0.1:19289/packs/"\n[[networks]]\nid="${spare}"\nname="Spare network"\nmode="attach"\nautostart=false\n[[networks]]\nid="${old}"\nname="Old network"\nmode="attach"\nautostart=false\n`);
  children.push(spawn('../target/debug/zeesm',['serve','--config',join(dir,'config.toml')],{stdio:'inherit'}));
  await expect.poll(async()=>{try{return(await(await fetch(`${url}/api/v1/networks/${spare}`,{headers})).json()).state}catch{return ''}},{timeout:30000}).toBe('stopped');
  const german=await fetch(`${url}/api/v1/ui/languages/de`,{method:'PUT',headers});expect(german.ok,await german.text()).toBe(true);
});
test.afterAll(async()=>{await stopChildren(children);source?.close();if(dir)await rm(dir,{recursive:true,force:true})});
async function signIn(page:Page){
  await page.goto(url);await page.getByRole('button',{name:'Sign in with an API credential'}).click();await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
  await page.getByRole('button',{name:'Networks',exact:true}).click();
}
/** Every operation request the page sends from now on. */
function operationPosts(page:Page){
  const posts:string[]=[];
  page.on('request',(request:Request)=>{if(request.method()==='POST'&&new URL(request.url()).pathname==='/api/v1/operations')posts.push(request.postData()??'')});
  return posts;
}
/** Opens the removal choices on a network card, then the question behind its Remove network button. */
async function askRemoval(page:Page,name:string){
  const card=page.getByRole('article',{name,exact:true});
  await card.getByRole('button',{name:'Remove network',exact:true}).click();
  const choices=card.getByRole('group',{name:`Remove ${name}`,exact:true}),opener=choices.getByRole('button',{name:'Remove network',exact:true});
  await opener.click();
  const dialog=page.getByRole('alertdialog',{name:`Remove ${name}?`,exact:true});
  await expect(dialog).toBeVisible();
  return {card,choices,opener,dialog};
}

test('Cancel closes the question and sends nothing',async({page})=>{
  const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));await page.setViewportSize({width:1280,height:900});
  await signIn(page);
  const {choices,dialog}=await askRemoval(page,'Spare network');
  await expect(dialog).toHaveAttribute('aria-modal','true');
  await expect(dialog).toHaveAccessibleDescription('This deletes Spare network from zeesm: its devices, groups, bindings, scenes, settings, history and saved coordinator snapshots. This cannot be undone.');
  await expect(dialog.getByRole('button')).toHaveText(['Cancel','Remove network']);
  await page.screenshot({path:'test-results/confirm-dialog.png'});
  const posts=operationPosts(page);
  await dialog.getByRole('button',{name:'Cancel',exact:true}).click();
  await expect(dialog).toHaveCount(0);await expect(choices).toBeVisible();
  expect(posts).toEqual([]);
  expect(await removals(spare)).toEqual([]);
  expect((await(await fetch(`${url}/api/v1/networks/${spare}`,{headers})).json()).name).toBe('Spare network');
  expect(errors).toEqual([]);
});

test('Escape cancels like Cancel',async({page})=>{
  await page.setViewportSize({width:1280,height:900});await signIn(page);
  const {choices,dialog}=await askRemoval(page,'Spare network');
  const posts=operationPosts(page);
  await page.keyboard.press('Escape');
  await expect(dialog).toHaveCount(0);await expect(choices).toBeVisible();
  expect(posts).toEqual([]);
  expect(await removals(spare)).toEqual([]);
  expect((await fetch(`${url}/api/v1/networks/${spare}`,{headers})).status).toBe(200);
});

test('focus starts on Cancel, stays in the dialog and returns to the button that opened it',async({page})=>{
  await page.setViewportSize({width:1280,height:900});await signIn(page);
  const {opener,dialog}=await askRemoval(page,'Spare network');
  const cancel=dialog.getByRole('button',{name:'Cancel',exact:true}),remove=dialog.getByRole('button',{name:'Remove network',exact:true});
  await expect(cancel).toBeFocused();
  expect(await dialog.evaluate(element=>element.contains(document.activeElement))).toBe(true);
  // Tab and Shift+Tab cycle through the dialog's own buttons.
  await page.keyboard.press('Tab');await expect(remove).toBeFocused();
  await page.keyboard.press('Tab');await expect(cancel).toBeFocused();
  await page.keyboard.press('Shift+Tab');await expect(remove).toBeFocused();
  await page.keyboard.press('Shift+Tab');await expect(cancel).toBeFocused();
  // A click on the backdrop leaves the question open.
  await page.mouse.click(5,5);await expect(dialog).toBeVisible();
  await cancel.click();
  await expect(dialog).toHaveCount(0);await expect(opener).toBeFocused();
  // Escape returns focus the same way.
  await opener.click();await expect(cancel).toBeFocused();
  await page.keyboard.press('Escape');await expect(dialog).toHaveCount(0);await expect(opener).toBeFocused();
});

test('confirming sends the removal once and the network goes away',async({page})=>{
  const errors:string[]=[];page.on('pageerror',e=>errors.push(e.message));await page.setViewportSize({width:1280,height:900});
  await signIn(page);
  const {card,dialog}=await askRemoval(page,'Old network');
  const posts=operationPosts(page);
  await dialog.getByRole('button',{name:'Remove network',exact:true}).click();
  await expect(dialog).toHaveCount(0);
  await expect(card).toHaveCount(0,{timeout:15000});
  await expect(page.getByRole('article',{name:'Spare network',exact:true})).toBeVisible();
  expect(posts).toHaveLength(1);
  const sent=JSON.parse(posts[0]);
  expect(sent).toMatchObject({action:'network.remove',target:{kind:'network',id:old},arguments:{keep_backups:true}});
  expect(sent).not.toHaveProperty('confirmation_id');
  expect((await fetch(`${url}/api/v1/networks/${old}`,{headers})).status).toBe(404);
  expect((await removals(old)).map(o=>o.status)).toEqual(['succeeded']);
  expect(errors).toEqual([]);
});

test('on a phone the question fits the screen with 16 px gutters and no sideways scrolling',async({page})=>{
  await page.setViewportSize({width:375,height:812});await signIn(page);
  const {dialog}=await askRemoval(page,'Spare network');
  await expect(dialog).toBeInViewport({ratio:1});
  const box=await dialog.boundingBox();
  expect(box).not.toBeNull();
  expect(box!.x).toBeGreaterThanOrEqual(16);
  expect(box!.x+box!.width).toBeLessThanOrEqual(375-16);
  for(const name of ['Cancel','Remove network'])await expect(dialog.getByRole('button',{name,exact:true})).toBeInViewport({ratio:1});
  expect(await page.evaluate(()=>document.documentElement.scrollWidth<=document.documentElement.clientWidth)).toBe(true);
  await page.screenshot({path:'test-results/confirm-dialog-mobile.png'});
  await dialog.getByRole('button',{name:'Cancel',exact:true}).click();await expect(dialog).toHaveCount(0);
});

test('the question is asked in the interface language',async({page})=>{
  await page.setViewportSize({width:1280,height:900});
  await page.goto(url);await page.getByRole('button',{name:'Sign in with an API credential'}).click();await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
  await page.getByLabel('Language',{exact:true}).selectOption('de');await expect(page.locator('html')).toHaveAttribute('lang','de');
  await page.getByRole('button',{name:'Netzwerke',exact:true}).click();
  const card=page.getByRole('article',{name:'Spare network',exact:true});
  await card.getByRole('button',{name:'Netzwerk entfernen',exact:true}).click();
  await card.getByRole('group',{name:'Spare network entfernen',exact:true}).getByRole('button',{name:'Netzwerk entfernen',exact:true}).click();
  const dialog=page.getByRole('alertdialog',{name:'Spare network entfernen?',exact:true});
  await expect(dialog).toHaveAccessibleDescription('Dadurch wird Spare network aus zeesm gelöscht: seine Geräte, Gruppen, Bindungen, Szenen, Einstellungen, der Verlauf und gespeicherte Koordinator-Snapshots. Dies kann nicht rückgängig gemacht werden.');
  await expect(dialog.getByRole('button')).toHaveText(['Abbrechen','Netzwerk entfernen']);
  await page.screenshot({path:'test-results/confirm-dialog-german.png'});
  const posts=operationPosts(page);
  await dialog.getByRole('button',{name:'Abbrechen',exact:true}).click();await expect(dialog).toHaveCount(0);
  expect(posts).toEqual([]);
  expect(await removals(spare)).toEqual([]);
});
