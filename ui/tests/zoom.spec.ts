import {test,expect,type Browser,type Page} from '@playwright/test';
import {expectAccessible} from './axe';
import {close,signIn,type Gateway} from './gateways';
import {panels,questions,reviewGateway,screens,show} from './review';
import {expectReflow,reflowProblems} from './structure';
// Browser zoom: a 1280 × 1024 window at 200 % lays the page out in 640 × 512 CSS px, at 400 % in
// 320 × 256 CSS px, the width WCAG 1.4.10 asks content to reflow into. Every view, the panels of
// a network card and every kind of question reflow there without sideways scrolling and without
// clipped, covered or unreachable controls; at 400 % they also pass the automated rules.
const ZOOMS=[{name:'200 %',width:640,height:512,scale:2},{name:'400 %',width:320,height:256,scale:4}];
let g:Gateway,device='';
test.beforeAll(async()=>{test.setTimeout(90000);({g,device}=await reviewGateway(18924,19628,19629))});
test.afterAll(async()=>{if(g)await close(g)});

async function zoomed(browser:Browser,zoom:typeof ZOOMS[number]){
  const context=await browser.newContext({viewport:{width:zoom.width,height:zoom.height},deviceScaleFactor:zoom.scale});
  return {context,page:await context.newPage()};
}
async function signedIn(page:Page){await signIn(page,g);await expect(page.locator('article.device').first()).toBeVisible({timeout:30000})}

for(const zoom of ZOOMS){
  test(`every view reflows at ${zoom.name} zoom`,async({browser})=>{
    test.setTimeout(300000);
    const {context,page}=await zoomed(browser,zoom);
    try{
      await page.goto(g.url);
      await expect(page.getByRole('button',{name:'Sign in with an API credential'})).toBeVisible();
      await expectReflow(page,`sign-in at ${zoom.name}`);
      await signedIn(page);
      for(const [name,hash,ready] of screens(device)){
        await show(page,hash,ready);
        await expectReflow(page,`${name} at ${zoom.name}`);
        if(zoom.scale===4)await expectAccessible(page,`${name} at ${zoom.name}`);
      }
      await panels(page,async name=>{
        await expectReflow(page,`${name} at ${zoom.name}`);
        if(zoom.scale===4)await expectAccessible(page,`${name} at ${zoom.name}`);
      });
    }finally{await context.close()}
  });
  test(`every kind of question reflows at ${zoom.name} zoom`,async({browser})=>{
    test.setTimeout(180000);
    const {context,page}=await zoomed(browser,zoom);
    try{
      await signedIn(page);
      await questions(page,device,async({name,dialog,modal})=>{
        await expect(dialog).toBeVisible();
        // A modal dialog is checked on its own (the page behind it is inert); a question asked in
        // place is checked with the page around it.
        const id=modal?await dialog.evaluate(e=>{e.id||=`question-${Date.now()}`;return e.id}):undefined;
        await expectReflow(page,`${name} at ${zoom.name}`,id?`#${id}`:undefined);
        // The check leaves focus on the page; a question asked in place hears Escape from inside.
        if(!modal)await dialog.focus();
        await page.keyboard.press('Escape');
        await expect(dialog).toHaveCount(0);
      });
    }finally{await context.close()}
  });
}

test('the reflow check reports a clipped, a covered and a too wide control',async({page})=>{
  await page.setViewportSize({width:320,height:256});
  await page.goto(g.url);
  await expect(page.getByRole('button',{name:'Sign in with an API credential'})).toBeVisible();
  await page.evaluate(()=>{
    const box=document.createElement('div');box.style.cssText='width:120px;height:40px;overflow:hidden';
    const clipped=document.createElement('button');clipped.textContent='Clipped';clipped.style.cssText='margin-left:100px;width:80px';box.append(clipped);
    const covered=document.createElement('button');covered.textContent='Covered';covered.style.cssText='position:relative;width:120px;height:40px';
    const cover=document.createElement('div');cover.style.cssText='position:relative;margin-top:-40px;width:120px;height:40px;background:red';
    const wide=document.createElement('button');wide.textContent='Wide';wide.style.cssText='display:block;width:600px';
    document.body.append(box,covered,cover,wide);
  });
  const problems=await reflowProblems(page);
  expect(problems.filter(p=>!p.startsWith('the page scrolls sideways')).map(p=>p.replace(/ at \d+,\d+$/,''))).toEqual([
    'button "Clipped" is cut off by div "Clipped"',
    'button "Covered" is covered by div',
    'button "Wide" is 600 px wide in 320 px',
  ]);
  expect(problems.some(p=>p.startsWith('the page scrolls sideways'))).toBe(true);
});
