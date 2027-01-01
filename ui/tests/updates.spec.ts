import {test,expect,type Page} from '@playwright/test';
import {close,gateway,signIn,type Gateway} from './gateways';
import {expectAccessible,expectNoSidewaysScroll} from './axe';

// A real gateway whose own update answers are given by the test: installs are covered end to end by
// tests/support/update.rs.
let g:Gateway;
test.beforeAll(async()=>{g=await gateway(18931,[],[])});
test.afterAll(async()=>{if(g)await close(g)});

const BUILD='0123456789abcdef0123456789abcdef01234567',at=()=>new Date().toISOString();
const offered={version:'99.0.0',build:BUILD,released_at:'2027-01-01T08:00:00Z',notes:'https://example.org/notes',changes:'- Battery estimates use more readings\n- Fixes a wrong unit on some power meters',bytes:18400000};
type View=Record<string,unknown>;
const answer=(extra:View={}):View=>({installed:{version:'0.9.0',build:BUILD},installed_as:'archive',installs_itself:true,channel:'stable',automatic_checks:true,checked_at:at(),available:offered,problem:null,install:null,previous:null,last:null,...extra});
/** Answers the page's update requests with `state.view`; what it posts is kept. */
async function updates(page:Page,view:View){
  const state={view,away:false,posts:[] as {path:string;body:unknown}[]};
  await page.route(/\/api\/v1\/update(\/|$)/,async route=>{
    const request=route.request(),path=new URL(request.url()).pathname.replace('/api/v1/','');
    if(state.away)return route.abort('connectionrefused');
    if(request.method()!=='GET')state.posts.push({path:request.method()+' '+path,body:request.postDataJSON()});
    await route.fulfill({status:path==='update/install'?202:200,contentType:'application/json',body:JSON.stringify(state.view)});
  });
  return state;
}
const open=async(page:Page)=>{await page.getByRole('button',{name:'User settings',exact:true}).click();const section=page.getByRole('region',{name:'Updates',exact:true});await expect(section).toBeVisible();await section.scrollIntoViewIfNeeded();return section};

test('an update is offered, confirmed, followed through its steps and reported after the restart',async({page})=>{
  const state=await updates(page,answer());await signIn(page,g);
  await expect(page.getByRole('button',{name:'Version 99.0.0 is available'})).toBeVisible();
  await page.getByRole('button',{name:'Version 99.0.0 is available'}).click();
  const section=page.getByRole('region',{name:'Updates',exact:true});
  await expect(section.getByText('Version 0.9.0 is installed.')).toBeVisible();
  await expect(section.getByRole('heading',{name:'Version 99.0.0 is available'})).toBeVisible();
  await expect(section.getByText('Battery estimates use more readings')).toBeVisible();
  await expect(section.getByRole('link',{name:'Full release notes'})).toHaveAttribute('href',offered.notes);
  await expect(section.getByRole('button',{name:'Look for updates now'})).toBeEnabled();
  expect(state.posts.map(post=>post.path)).toEqual(['POST update/check']);
  await expectAccessible(page,'an offered update');
  await section.screenshot({path:'test-results/updates-ready.png'});await page.screenshot({path:'test-results/updates-ready-page.png',fullPage:true});
  await section.getByRole('button',{name:'Update',exact:true}).click();
  const dialog=page.getByRole('alertdialog');await expect(dialog).toContainText('zeesm then restarts');await page.screenshot({path:'test-results/updates-confirm.png'});
  state.view=answer({install:{version:'99.0.0',state:'downloading',bytes_done:7400000,bytes_total:18400000}});
  await dialog.getByRole('button',{name:'Update',exact:true}).click();
  expect(state.posts.at(-1)).toEqual({path:'POST update/install',body:{version:'99.0.0',build:BUILD}});
  await expect(section.getByText('Downloading version 99.0.0…')).toBeVisible();await expect(section.getByRole('progressbar')).toHaveAttribute('value','7400000');
  await expect(section.getByLabel('Versions to offer')).toBeDisabled();
  await section.screenshot({path:'test-results/updates-progress.png'});
  state.view=answer({install:{version:'99.0.0',state:'saving',bytes_done:18400000,bytes_total:18400000}});
  await expect(section.getByText('Saving your settings and data before version 99.0.0 starts…')).toBeVisible();
  state.away=true;await expect(section.getByText('Restarting into version 99.0.0…')).toBeVisible();
  await section.screenshot({path:'test-results/updates-restarting.png'});
  state.view=answer({installed:{version:'99.0.0',build:BUILD},available:null,previous:'0.9.0',last:{version:'99.0.0',build:BUILD,outcome:'installed',at:at()}});
  const loaded=page.waitForEvent('load');state.away=false;await loaded;
  await expect(section.getByText(/^Version 99\.0\.0 was installed /)).toBeVisible();await expect(section.getByText('zeesm is up to date.')).toBeVisible();
  await expect(page.getByRole('button',{name:'Version 99.0.0 is available'})).toHaveCount(0);
  await section.screenshot({path:'test-results/updates-done.png'});
});
test('a failed install, a failed look and a copy that cannot update itself are explained',async({page})=>{
  const state=await updates(page,answer({last:{version:'99.0.0',build:BUILD,outcome:'failed',reason:'damaged',detail:'the SHA-512 of the file is another one',at:at()}}));
  await signIn(page,g);const section=await open(page);
  await expect(section.getByText(/^Version 99\.0\.0 was not installed \(.*\)\. Nothing changed\. The downloaded file is not the one that was released/)).toBeVisible();
  await section.getByText('Technical details').click();await expect(section.getByText('the SHA-512 of the file is another one')).toBeVisible();
  await expect(section.getByRole('button',{name:'Update',exact:true})).toBeEnabled();
  await expectAccessible(page,'a failed update');await section.screenshot({path:'test-results/updates-failed.png'});
  for(const [code,text] of [['unreachable',/could not look for a new version/],['nothing',/No version of this kind has been released yet/],['refused',/did not pass zeesm's checks/]] as const){
    state.view=answer({available:null,problem:{code,message:'x'}});await section.getByRole('button',{name:'Look for updates now'}).click();await expect(section.getByText(text)).toBeVisible();
    await expect(section.getByText('zeesm is up to date.')).toHaveCount(0);
  }
  await section.screenshot({path:'test-results/updates-problem.png'});
  state.view=answer({installs_itself:false,installed_as:'unknown',channel:'beta'});await section.getByLabel('Versions to offer').selectOption('beta');
  expect(state.posts.at(-1)).toEqual({path:'PATCH update',body:{channel:'beta'}});
  await expect(section.getByText(/was not installed from a release/)).toBeVisible();await expect(section.getByRole('button',{name:'Update',exact:true})).toHaveCount(0);await expect(section.getByText('New versions a little earlier.')).toBeVisible();
});
test('zeesm can be told not to look by itself, and a person can still ask',async({page})=>{
  const state=await updates(page,answer({available:null}));await signIn(page,g);let section=await open(page);
  const automatic=()=>section.getByLabel('Look for updates automatically');
  await expect(automatic()).toBeChecked();await expect(section.getByText(/once a day and when this page is opened/)).toBeVisible();
  state.view=answer({available:null,automatic_checks:false});await automatic().uncheck();
  expect(state.posts.at(-1)).toEqual({path:'PATCH update',body:{automatic_checks:false}});
  await expect(section.getByText(/^zeesm does not look for new versions by itself\./)).toBeVisible();await expectAccessible(page,'updates without automatic looks');
  // Opening the page again asks for nothing; the button does.
  state.posts.length=0;state.view=answer({available:null,automatic_checks:false,checked_at:null});await page.reload();
  section=page.getByRole('region',{name:'Updates',exact:true});await expect(automatic()).not.toBeChecked();await expect(section.getByText('Not looked yet')).toBeVisible();
  expect(state.posts).toEqual([]);await section.scrollIntoViewIfNeeded();
  const box=(await automatic().boundingBox())!,text=(await section.getByText('Look for updates automatically').boundingBox())!;expect(box.y,'the box is beside its text').toBeLessThan(text.y+text.height/2);expect(text.height).toBeLessThan(30);
  await section.screenshot({path:'test-results/updates-manual.png'});
  state.view=answer({automatic_checks:false});await section.getByRole('button',{name:'Look for updates now'}).click();
  await expect(section.getByRole('heading',{name:'Version 99.0.0 is available'})).toBeVisible();expect(state.posts.map(post=>post.path)).toEqual(['POST update/check']);
  state.view=answer();await automatic().check();expect(state.posts.at(-1)).toEqual({path:'PATCH update',body:{automatic_checks:true}});
  await expect(section.getByText(/once a day and when this page is opened/)).toBeVisible();await section.screenshot({path:'test-results/updates-automatic.png'});
});
test('the gateway\'s own answers are shown, and nothing where updates are left to the installer',async({page})=>{
  // This gateway was started without an address for updates.
  await signIn(page,g);const section=await open(page);
  await expect(section.getByText(/started with updates turned off/)).toBeVisible();await expect(section.getByRole('button',{name:'Look for updates now'})).toHaveCount(0);
  await page.route(/\/api\/v1\/update(\/|$)/,route=>route.fulfill({status:404,contentType:'application/json',body:JSON.stringify({code:'not_found',message:'route not found',request_id:null})}));
  await page.reload();await expect(page.getByRole('heading',{name:'User settings',exact:true})).toBeVisible();await expect(page.getByRole('region',{name:'Updates',exact:true})).toHaveCount(0);
});
test('the section fits a phone in both color schemes',async({browser})=>{
  for(const colorScheme of ['light','dark'] as const){
    const context=await browser.newContext({viewport:{width:375,height:812},colorScheme}),page=await context.newPage();await updates(page,answer());await signInPhone(page);
    const section=page.getByRole('region',{name:'Updates',exact:true});await expect(section).toBeVisible();await section.scrollIntoViewIfNeeded();
    await expectNoSidewaysScroll(page,`updates, ${colorScheme}`);
    await section.screenshot({path:`test-results/updates-phone-${colorScheme}.png`});await context.close();
  }
});
async function signInPhone(page:Page){await page.goto(g.url+'/#/settings');await page.getByRole('button',{name:'Sign in with an API credential'}).click();await page.getByLabel('API credential',{exact:true}).fill(g.token);await page.getByRole('button',{name:'Connect',exact:true}).click()}
