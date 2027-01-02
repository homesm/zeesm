import {test,expect,type Page} from '@playwright/test';
import {close,signIn,type Gateway} from './gateways';
import {panels,questions,reviewGateway,screens,show} from './review';
import {expectDialogFocus,expectStructure,structureProblems} from './structure';
// What a screen reader gets from every view, the panels of a network card and every kind of
// question, read from Chromium's accessibility tree: one main landmark, headings in order, a
// name for every control and field, status and error messages in live regions, dialogs that take
// and return focus, and tables and lists exposed as such. Sessions with real screen readers
// (NVDA, VoiceOver) are a separate review.
let g:Gateway,device='';
test.beforeAll(async()=>{test.setTimeout(90000);({g,device}=await reviewGateway(18925,19630,19631))});
test.afterAll(async()=>{if(g)await close(g)});
async function signedIn(page:Page){await signIn(page,g);await expect(page.locator('article.device').first()).toBeVisible({timeout:30000})}

test('every view has the structure a screen reader needs',async({page})=>{
  test.setTimeout(240000);await page.setViewportSize({width:1280,height:900});
  await page.goto(g.url);
  await expect(page.getByRole('button',{name:'Sign in with an API credential'})).toBeVisible();
  await expectStructure(page,'sign-in');
  await signedIn(page);
  for(const [name,hash,ready] of screens(device)){
    await show(page,hash,ready);
    await expectStructure(page,name);
  }
  await panels(page,name=>expectStructure(page,name));
});

test('every kind of question is named, takes focus and gives it back',async({page})=>{
  test.setTimeout(180000);await page.setViewportSize({width:1280,height:900});
  await signedIn(page);
  await questions(page,device,async({name,dialog,opener,modal})=>{
    await expect(dialog).toBeVisible();
    await expectStructure(page,name,{modal});
    await expectDialogFocus(page,dialog,opener,{modal});
  });
});

test('outcomes and progress reach live regions while the page changes',async({page})=>{
  test.setTimeout(120000);await page.setViewportSize({width:1280,height:900});
  await signedIn(page);
  // The connection state in the menu is a status the page updates by itself.
  await expect(page.getByRole('complementary').getByRole('status')).toHaveText('Live updates on');
  // A command's outcome replaces the polite feedback line's text.
  const feedback=page.locator('main .feedback');
  await expect(feedback).toHaveAttribute('aria-live','polite');
  await page.getByRole('button',{name:'Turn Emulated switch on'}).or(page.getByRole('button',{name:'Turn Emulated switch off'})).first().click();
  await expect(feedback).toContainText(/Done|Sent|Command accepted|Changes saved/,{timeout:30000});
  await expectStructure(page,'All devices after a command');
  // A check's result arrives in its panel while the page shows it.
  await show(page,'#/networks','article');
  await page.getByRole('article',{name:'Living room network'}).getByRole('button',{name:'Check network health',exact:true}).click();
  await expectStructure(page,'network health while it loads');
});

test('the structure check reports what a screen reader would miss',async({page})=>{
  await page.setViewportSize({width:1280,height:900});
  await page.goto(g.url);
  await expect(page.getByRole('button',{name:'Sign in with an API credential'})).toBeVisible();
  await page.evaluate(()=>{
    document.body.insertAdjacentHTML('beforeend',[
      '<main><h3>Skipped level</h3></main>',
      '<button></button>','<input type="text">',
      '<table><tr><td>No</td><td>headers</td></tr></table>',
      '<ul id="unmarked"><li>Unmarked</li></ul>','<ul><li>Item</li><p>Not an item</p></ul>',
      '<p class="error">Silent failure</p>','<p>Saving…</p>',
      '<div role="dialog"><button>Inside</button></div>',
    ].join(''));
    // Style through the CSS object model: the page's Content Security Policy refuses style attributes.
    document.getElementById('unmarked')!.style.listStyle='none';
  });
  const problems=(await structureProblems(page)).map(p=>p.replace(/: <.*$/,''));
  expect(problems).toEqual([
    '2 main landmarks',
    'heading "Skipped level" (level 3) follows "Set up your gateway" (level 1)',
    'a button without a name',
    'a textbox without a name',
    'a dialog without a name',
    'a table without header cells',
    'a list holding a paragraph instead of list items',
    'an unstyled ul without role="list" (WebKit then reads no list): "Unmarked"',
    'an error message outside a live region: "Silent failure"',
    'a progress message outside a live region: "Saving…"',
  ]);
});
