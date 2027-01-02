import {test,expect,type Page} from '@playwright/test';
import AxeBuilder from '@axe-core/playwright';
import {expectAccessible,expectNoSidewaysScroll,TAGS} from './axe';
import {close,gateway,operation,saveAppearance,signIn,type Gateway} from './gateways';
import {screens as allScreens,show} from './review';
// Accessibility review of the whole UI: automated WCAG rules on every screen in light and dark and
// in every style, the keyboard path into the page with a visible focus ring on each control, the
// live region for outcomes, reduced motion, and phone width without sideways scrolling.
const network='6c1a8e35-0f7b-4d9c-9e52-4a6b7c8d9ea5';
let g:Gateway,device='';
test.beforeAll(async()=>{
  test.setTimeout(90000);
  g=await gateway(18920,['[[networks]]','id="'+network+'"','name="Living room network"','backend="emulator"','transport="tcp:127.0.0.1:19625"','mode="attach"'],
    [['zeesm-emulator',['--listen','127.0.0.1:19625','--network-id',network,'--devices','2']]]);
  let items:{id:string;name:string;components:{id:string;key:string}[]}[]=[];
  await expect.poll(async()=>{items=(await(await fetch(g.url+'/api/v1/resources',{headers:g.headers})).json()).items??[];return items.length},{timeout:30000}).toBe(2);
  const switched=items.find(r=>r.name==='Emulated switch')!;device=switched.id;
  // A group so the group cards are reviewed too.
  expect((await operation(g,{kind:'network',id:network},'group.create',{name:'Evening lights',members:[switched.components[0].id]})).status).toBe('succeeded');
});
test.afterAll(async()=>{if(g)await close(g)});
// Each test signs in afresh, so a sharded run can spread them over several containers, each with its own gateway.
test.describe.configure({mode:'parallel'});
// Every view of every section and the device page's views (review.ts), and the panels of a network card.
const screens=()=>allScreens(device);
async function review(page:Page,scheme:'light'|'dark',style:string,only?:string[]){
  await page.emulateMedia({colorScheme:scheme});
  // The browser's copy draws the first paint; the saved settings apply after sign-in.
  await page.addInitScript(chosen=>{localStorage.setItem('zeesm-appearance','system');localStorage.setItem('zeesm-style',chosen)},style);
  await saveAppearance(g,'system',style);
  await signIn(page,g);
  await expect(page.locator('article.device').first()).toBeVisible({timeout:30000});
  for(const [name,hash,ready] of screens().filter(([name])=>!only||only.includes(name))){
    await show(page,hash,ready);
    await expectAccessible(page,`${name} (${style}, ${scheme})`);
  }
  // The panels a network card opens in place.
  if(!only||only.includes('Network list')){
    await show(page,'#/networks','article');
    const card=page.getByRole('article',{name:'Living room network'});
    await card.getByRole('button',{name:'Check network health',exact:true}).click();
    await expect(card.getByRole('heading',{name:'Network health',exact:true})).toBeVisible({timeout:15000});
    await expectAccessible(page,`network health (${style}, ${scheme})`);
    await card.getByRole('button',{name:'Edit network',exact:true}).click();
    await expect(page.getByRole('region',{name:'Network settings'}).getByLabel('Network name')).toBeVisible({timeout:15000});
    await expectAccessible(page,`network editor (${style}, ${scheme})`);
    await page.getByRole('button',{name:'Close editor',exact:true}).click();
    await card.getByRole('button',{name:'Backups',exact:true}).click();
    await expect(page.getByRole('region',{name:'Network backups'})).toBeVisible({timeout:15000});
    await expectAccessible(page,`backups (${style}, ${scheme})`);
    await page.getByRole('button',{name:'Back to networks',exact:true}).click();
    await card.getByRole('button',{name:'View network map',exact:true}).click();
    await expect(page.getByRole('heading',{name:'Network map',exact:true})).toBeVisible({timeout:15000});
    await expectAccessible(page,`network map (${style}, ${scheme})`);
  }
}

test('every screen passes the automated accessibility rules in dark mode',async({page})=>{
  test.setTimeout(300000);await page.setViewportSize({width:1280,height:900});
  await review(page,'dark','classic');
});
test('every screen passes the automated accessibility rules in light mode',async({page})=>{
  test.setTimeout(300000);await page.setViewportSize({width:1280,height:900});
  await review(page,'light','classic');
});
for(const style of ['contrast','compact','home-assistant','zigbee2mqtt']){
  test(`the main screens pass the automated accessibility rules in the ${style} style`,async({page})=>{
    test.setTimeout(240000);await page.setViewportSize({width:1280,height:900});
    for(const scheme of ['dark','light'] as const){
      await review(page,scheme,style,['All devices','Device overview','Network list','Setup guide','Groups','Runtime','User settings']);
      await page.context().clearCookies();
    }
  });
}

test('the automated check reports a control without a name',async({page})=>{
  await page.goto(g.url);
  await expect(page.getByRole('button',{name:'Sign in with an API credential'})).toBeVisible();
  await page.evaluate(()=>{const input=document.createElement('input');input.type='text';document.body.appendChild(input);const image=document.createElement('img');image.src='data:image/gif;base64,R0lGODlhAQABAAAAACw=';document.body.appendChild(image)});
  const result=await new AxeBuilder({page}).withTags(TAGS).analyze();
  expect(result.violations.map(v=>v.id).filter(id=>['label','image-alt'].includes(id)).sort()).toEqual(['image-alt','label']);
});
test('the sign-in page passes the automated accessibility rules',async({page})=>{
  for(const scheme of ['dark','light'] as const){
    await page.emulateMedia({colorScheme:scheme});await page.goto(g.url);
    await expect(page.getByRole('button',{name:'Sign in with an API credential'})).toBeVisible();
    await expectAccessible(page,`sign-in (${scheme})`);
  }
});

test('the keyboard reaches the page through the skip link and every control shows its focus',async({page})=>{
  test.setTimeout(120000);await page.setViewportSize({width:1280,height:900});
  await signIn(page,g);
  await expect(page.locator('article.device').first()).toBeVisible({timeout:30000});
  // Opening a view puts focus on its heading, so a screen reader names the view first.
  await expect(page.getByRole('heading',{level:1})).toBeFocused();
  // The skip link comes into view when focused and moves focus to the content without leaving the view.
  await show(page,'#/networks','article');
  const skip=page.getByRole('link',{name:'Skip to content'});
  await skip.focus();
  expect(await skip.evaluate(e=>e.getBoundingClientRect().top>=0)).toBe(true);
  await page.keyboard.press('Enter');
  await expect(page.locator('main#content')).toBeFocused();
  await expect(page).toHaveURL(/#\/networks$/);
  await page.keyboard.press('Tab');
  await expect(page.getByRole('button',{name:'Network list',exact:true})).toBeFocused();
  // Every control reached with Tab shows a focus ring of at least 2 px.
  for(const [name,hash,ready] of [['All devices','#/devices','article.device'],['Network list','#/networks','article'],['Setup guide','#/networks/setup','.setup-steps'],['User settings','#/settings','h1']]){
    await show(page,hash,ready);
    // An opened list asks for the states: until a switch's is there it has a button for on and one
    // for off, afterwards a single one. The walk needs the buttons that stay.
    await expect(page.locator('.unknown-switch')).toHaveCount(0,{timeout:30000});
    await page.locator('main#content').focus();
    // Controls the Tab key should stop at in the content: enabled, shown, one per radio group.
    const tabbable:string[]=await page.evaluate(()=>{
      const groups=new Set<string>(),all=document.getElementsByTagName('*');
      return [...document.querySelectorAll<HTMLElement>('main a[href],main button,main input,main select,main textarea,main summary,main [tabindex]')].filter(e=>{
        if((e as HTMLButtonElement).disabled||e.tabIndex<0||!e.getClientRects().length||getComputedStyle(e).visibility==='hidden'||(e as HTMLInputElement).type==='hidden')return false;
        // The content of a closed disclosure is not shown; its summary is.
        if((e.tagName==='SUMMARY'?e.parentElement?.parentElement?.closest('details:not([open])'):e.closest('details:not([open])')))return false;
        // A radio group is one stop, at its checked radio or else its first.
        if(e instanceof HTMLInputElement&&e.type==='radio'){const group=[...document.querySelectorAll<HTMLInputElement>(`input[type=radio][name="${e.name}"]`)].filter(r=>!r.disabled);const stop=group.find(r=>r.checked)??group[0];if(stop!==e||groups.has(e.name))return false;groups.add(e.name)}
        return true;
      }).map(e=>`${Array.prototype.indexOf.call(all,e)} ${e.tagName.toLowerCase()} ${(e.getAttribute('aria-label')||e.textContent||'').trim().slice(0,40)}`);
    });
    const missing:string[]=[],seen=new Set<string>();
    // A date and time field takes several presses for its parts, so presses outnumber stops.
    for(let step=0;step<120;step++){
      await page.keyboard.press('Tab');
      const focus=await page.evaluate(()=>{
        const e=document.activeElement as HTMLElement|null;
        if(!e||e===document.body)return null;
        const style=getComputedStyle(e),ring=style.outlineStyle!=='none'&&parseFloat(style.outlineWidth)>=2||style.boxShadow!=='none';
        // The position in the document tells controls with the same text apart.
        const position=Array.prototype.indexOf.call(document.getElementsByTagName('*'),e);
        return {key:`${position} ${e.tagName.toLowerCase()} ${(e.getAttribute('aria-label')||e.textContent||'').trim().slice(0,40)}`,ring,inside:!!e.closest('main')};
      });
      if(!focus||!focus.inside)break;
      if(seen.has(focus.key))continue;
      seen.add(focus.key);
      if(!focus.ring)missing.push(focus.key);
    }
    const skipped=tabbable.filter(key=>!seen.has(key));
    expect({screen:name,stops:seen.size,skipped,missing},`Tab stops: ${[...seen].join(' | ')}`).toEqual({screen:name,stops:tabbable.length,skipped:[],missing:[]});
  }
});

test('outcomes are announced in a polite live region and motion stops when the system asks',async({page})=>{
  await page.setViewportSize({width:1280,height:900});await page.emulateMedia({reducedMotion:'reduce'});
  await signIn(page,g);
  await expect(page.locator('article.device').first()).toBeVisible({timeout:30000});
  await expect(page.locator('.feedback')).toHaveAttribute('aria-live','polite');
  await page.getByRole('button',{name:'Turn Emulated switch on'}).or(page.getByRole('button',{name:'Turn Emulated switch off'})).first().click();
  await expect(page.locator('.feedback')).toContainText(/Done|Sent|Command accepted|Changes saved/,{timeout:30000});
  for(const [,hash,ready] of [['','#/devices','article.device'],['','#/networks/channels','h1'],['','#/networks','article']]){
    await show(page,hash,ready);
    const moving=await page.evaluate(()=>{
      const out:string[]=[];
      for(const e of document.querySelectorAll('*'))for(const pseudo of [null,'::before','::after']){
        const s=getComputedStyle(e,pseudo);
        const transition=s.transitionDuration.split(',').some(v=>parseFloat(v)>0),animation=s.animationName!=='none'&&s.animationDuration.split(',').some(v=>parseFloat(v)>0);
        if(transition||animation)out.push(`${e.tagName.toLowerCase()}.${typeof e.className==='string'?e.className:''}${pseudo??''}`);
      }
      return out.slice(0,6);
    });
    expect({hash,moving}).toEqual({hash,moving:[]});
  }
});

test('every screen fits a phone without sideways scrolling',async({page})=>{
  test.setTimeout(240000);await page.setViewportSize({width:390,height:844});
  await signIn(page,g);
  await expect(page.locator('article.device').first()).toBeVisible({timeout:30000});
  for(const [name,hash,ready] of screens()){
    await show(page,hash,ready);
    await expectNoSidewaysScroll(page,name);
  }
});
