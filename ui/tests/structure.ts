import {expect,type Locator,type Page} from '@playwright/test';

// Checks of what a screen reader and a zoomed browser get from a screen, beyond the axe rules:
// reflow without clipped, covered or unreachable controls, and the structure assistive technology
// reads (landmarks, headings, names, live regions, dialogs, tables and lists), taken from
// Chromium's accessibility tree. Each check returns its findings; the specs expect none.

/** Controls and other keyboard stops of the page or of `scope`, as the reflow check sees them:
 * shown (not inside a closed disclosure), not hidden from assistive technology and in the Tab
 * order (a switch kept behind "+N more" is out of it until the row is expanded). */
const CONTROLS='a[href],button,input:not([type=hidden]),select,textarea,summary,[role=slider],[role=button],[tabindex]';

/** At the current viewport the page does not scroll sideways, and every control can be scrolled
 * into view whole, is not cut off by a container that hides or scrolls its overflow, and is not
 * covered by anything else. The page is read as it is painted: a row that measures itself
 * (ChipRow) corrects that measure when the browser reports its new width, just before it paints,
 * so between a change and the paint the page can be in a state that nobody sees. */
export async function reflowProblems(page:Page,scope?:string):Promise<string[]>{
  return page.evaluate(async([selector,within])=>{
    // Two whole frames: the timer that a frame starts runs after that frame was painted, and what
    // changed too late for the first frame is in the second.
    for(let frame=0;frame<2;frame++)await new Promise(painted=>requestAnimationFrame(()=>setTimeout(painted)));
    const problems:string[]=[],root=document.documentElement,width=root.clientWidth,height=root.clientHeight;
    const describe=(e:Element)=>{
      const field=e as HTMLInputElement,label=field.labels?.[0]?.innerText;
      const text=(e.getAttribute('aria-label')||label||(e as HTMLElement).innerText||e.getAttribute('title')||field.placeholder||'').trim().replace(/\s+/g,' ').slice(0,48);
      return `${e.tagName.toLowerCase()}${e instanceof HTMLInputElement?`[type=${field.type}]`:''}${typeof e.className==='string'&&e.className.trim()?'.'+e.className.trim().split(/\s+/).join('.'):''}${text?` "${text}"`:''}`;
    };
    if(root.scrollWidth>width+1)problems.push(`the page scrolls sideways: ${root.scrollWidth} px of content in ${width} px`);
    const area=within?document.querySelector(within):document.body;
    if(!area)return [`no ${within} on the page`];
    const controls=[...area.querySelectorAll<HTMLElement>(selector)].filter(e=>e.tabIndex>=0&&e.checkVisibility({visibilityProperty:true})&&!e.closest('[aria-hidden=true],[inert]'));
    for(const control of controls){
      if(!control.isConnected)continue;
      // Focus first, as the keyboard would: a control that shows only when focused (the skip
      // link) is then measured where it appears.
      if(!control.matches(':disabled'))control.focus({preventScroll:true});
      control.scrollIntoView({block:'center',inline:'center'});
      const r=control.getBoundingClientRect();
      if(r.width>width+1){problems.push(`${describe(control)} is ${Math.round(r.width)} px wide in ${width} px`);continue;}
      let cut='';
      for(let parent=control.parentElement;parent&&parent!==document.body&&parent!==root;parent=parent.parentElement){
        const s=getComputedStyle(parent),x=s.overflowX!=='visible',y=s.overflowY!=='visible';
        if(!x&&!y)continue;
        const p=parent.getBoundingClientRect();
        // A container that scrolls was scrolled to the control above, as a user can. One that
        // hides its overflow cannot be scrolled by a user, so the control is measured where
        // that container shows its content unscrolled.
        const scrolls=s.overflowX==='auto'||s.overflowX==='scroll'||s.overflowY==='auto'||s.overflowY==='scroll';
        const left=r.left-p.left-parent.clientLeft+(scrolls?0:parent.scrollLeft),top=r.top-p.top-parent.clientTop+(scrolls?0:parent.scrollTop);
        if(x&&(left<-1||left+r.width>parent.clientWidth+1)||y&&(top<-1||top+r.height>parent.clientHeight+1)){cut=describe(parent);break;}
      }
      if(cut){problems.push(`${describe(control)} is cut off by ${cut}`);continue;}
      const left=Math.max(r.left,0),top=Math.max(r.top,0),right=Math.min(r.right,width),bottom=Math.min(r.bottom,height);
      if(right-left<1||bottom-top<1){problems.push(`${describe(control)} cannot be scrolled into view`);continue;}
      // The middle and four points inside the corners must show the control itself.
      for(const [fx,fy] of [[.5,.5],[.2,.2],[.8,.2],[.2,.8],[.8,.8]]){
        const x=left+(right-left)*fx,y=top+(bottom-top)*fy,hit=document.elementFromPoint(x,y);
        if(hit&&(hit===control||control.contains(hit)||hit instanceof HTMLLabelElement&&hit.control===control))continue;
        problems.push(`${describe(control)} is covered by ${hit?describe(hit):'nothing'} at ${Math.round(x)},${Math.round(y)}`);break;
      }
    }
    if(document.activeElement instanceof HTMLElement)document.activeElement.blur();
    window.scrollTo(0,0);
    return problems;
  },[CONTROLS,scope??''] as const);
}
// The expect helpers assert softly: every screen's findings are reported in one run, and any
// finding fails the test.
export async function expectReflow(page:Page,screen:string,scope?:string){
  expect.soft({screen,problems:await reflowProblems(page,scope)}).toEqual({screen,problems:[]});
}

type AXValue={value?:unknown};
type AXNode={nodeId:string;ignored:boolean;role?:AXValue;name?:AXValue;properties?:{name:string;value:AXValue}[];childIds?:string[];parentId?:string;backendDOMNodeId?:number};
// Roles a user operates; each needs a name. Dialogs, progress bars and radio groups too.
const NAMED=new Set(['button','link','textbox','searchbox','combobox','listbox','checkbox','radio','switch','slider','spinbutton','menuitem','menuitemcheckbox','menuitemradio','tab','treeitem','dialog','alertdialog','progressbar','radiogroup']);

/** The accessibility tree in reading order without the nodes Chromium leaves out, and every
 * node by its id (an ignored node can still hold exposed children, such as a table's rows). */
async function readingOrder(page:Page):Promise<{order:AXNode[];byId:Map<string,AXNode>}>{
  const cdp=await page.context().newCDPSession(page);
  try{
    await cdp.send('Accessibility.enable');
    const {nodes}=await cdp.send('Accessibility.getFullAXTree') as {nodes:AXNode[]};
    const byId=new Map(nodes.map(node=>[node.nodeId,node])),order:AXNode[]=[];
    const visit=(node:AXNode)=>{if(!node.ignored)order.push(node);for(const id of node.childIds??[]){const child=byId.get(id);if(child)visit(child);}};
    for(const node of nodes.filter(node=>!node.parentId||!byId.has(node.parentId)))visit(node);
    return {order,byId};
  }finally{await cdp.detach();}
}
const role=(node:AXNode)=>String(node.role?.value??'');
const nameOf=(node:AXNode)=>String(node.name?.value??'').trim();
const level=(node:AXNode)=>Number(node.properties?.find(p=>p.name==='level')?.value.value??0);

/** What assistive technology reads from the page: one main landmark (none while a modal dialog
 * makes the page inert), headings that start at level 1 once and never skip a level going down
 * (inside a modal dialog they start at its own heading), a name for every control, form field,
 * dialog and progress bar, tables exposed as data tables with header cells, lists with their
 * items and unstyled lists marked as lists for WebKit, and every error or progress message the
 * page shows inside a live region or tied to its field. */
export async function structureProblems(page:Page,{modal=false}:{modal?:boolean}={}):Promise<string[]>{
  const problems:string[]=[],{order:nodes,byId}=await readingOrder(page);
  const mains=nodes.filter(node=>role(node)==='main').length;
  if(mains!==(modal?0:1))problems.push(`${mains} main landmarks`);
  const headings=nodes.filter(node=>role(node)==='heading');
  if(!modal&&headings.filter(node=>level(node)===1).length!==1)problems.push(`${headings.filter(node=>level(node)===1).length} level-1 headings: ${headings.filter(node=>level(node)===1).map(nameOf).join(' | ')}`);
  if(!modal&&headings.length&&level(headings[0])!==1)problems.push(`the first heading "${nameOf(headings[0])}" is level ${level(headings[0])}`);
  headings.forEach((node,index)=>{if(index&&level(node)>level(headings[index-1])+1)problems.push(`heading "${nameOf(node)}" (level ${level(node)}) follows "${nameOf(headings[index-1])}" (level ${level(headings[index-1])})`);});
  for(const node of nodes)if(NAMED.has(role(node))&&!nameOf(node))problems.push(`a ${role(node)} without a name: ${await outline(page,node)}`);
  for(const node of nodes){
    if(role(node)==='LayoutTable')problems.push(`a table exposed as layout only: ${await outline(page,node)}`);
    if(['table','grid'].includes(role(node))&&!descendants(byId,node).some(child=>['columnheader','rowheader'].includes(role(child))))problems.push(`a table without header cells: ${await outline(page,node)}`);
    // An empty list is a list of nothing yet; anything else in a list must be its items.
    if(role(node)==='list'){const other=children(byId,node).filter(child=>role(child)!=='listitem');if(other.length)problems.push(`a list holding a ${role(other[0])} instead of list items: ${await outline(page,node)}`);}
  }
  problems.push(...await page.evaluate(()=>{
    const found:string[]=[],shown=(e:Element)=>e.checkVisibility({visibilityProperty:true})&&!e.closest('[aria-hidden=true],[inert]');
    const text=(e:Element)=>((e as HTMLElement).innerText||'').trim().replace(/\s+/g,' ').slice(0,60);
    for(const list of document.querySelectorAll('ul,ol'))
      if(shown(list)&&getComputedStyle(list).listStyleType==='none'&&list.getAttribute('role')!=='list')found.push(`an unstyled ${list.tagName.toLowerCase()} without role="list" (WebKit then reads no list): "${text(list)}"`);
    const live=(e:Element)=>!!e.closest('[role=alert],[role=status],[role=log],[aria-live]:not([aria-live=off])');
    // A field's own error is read with the field (aria-describedby or aria-errormessage).
    const fieldError=(e:Element)=>!!e.id&&!!document.querySelector(`[aria-describedby~="${CSS.escape(e.id)}"],[aria-errormessage="${CSS.escape(e.id)}"]`);
    // Error messages; an error recorded in a table row (an operation's history) is content, not a message.
    for(const error of document.querySelectorAll('p.error,div.error,span.error,small.error,strong.error'))
      if(shown(error)&&text(error)&&!error.closest('td')&&!live(error)&&!fieldError(error))found.push(`an error message outside a live region: "${text(error)}"`);
    // Text that reports work in progress ("Loading…", "Saving the settings…", "Loading map.")
    // outside a control.
    for(const e of document.querySelectorAll('p,span,small,div,li,dd,strong'))
      if(shown(e)&&[...e.childNodes].some(n=>n.nodeType===Node.TEXT_NODE&&/…\s*$|^\s*Loading\b/.test(n.textContent||''))&&!e.closest('button,a,label,option,select,summary,h1,h2,h3,h4,h5,h6,legend,dt,th')&&!live(e))found.push(`a progress message outside a live region: "${text(e)}"`);
    const feedback=document.querySelectorAll('main .feedback[aria-live=polite]').length;
    if(document.querySelector('main.workspace')&&feedback!==1)found.push(`${feedback} polite feedback regions in the workspace`);
    return found;
  }));
  return problems;
}
/** The exposed nodes directly below `parent`, looking through ignored wrappers. */
function children(byId:Map<string,AXNode>,parent:AXNode){
  const out:AXNode[]=[],stack=[...(parent.childIds??[])].reverse();
  while(stack.length){const node=byId.get(stack.pop()!);if(!node)continue;if(node.ignored)stack.push(...[...(node.childIds??[])].reverse());else out.push(node);}
  return out;
}
/** The exposed nodes below `parent`, also those under ignored wrappers. */
function descendants(byId:Map<string,AXNode>,parent:AXNode){
  const out:AXNode[]=[],stack=[...(parent.childIds??[])];
  while(stack.length){const node=byId.get(stack.pop()!);if(node){if(!node.ignored)out.push(node);stack.push(...(node.childIds??[]));}}
  return out;
}
async function outline(page:Page,node:AXNode){
  if(!node.backendDOMNodeId)return role(node);
  const cdp=await page.context().newCDPSession(page);
  try{
    const {object}=await cdp.send('DOM.resolveNode',{backendNodeId:node.backendDOMNodeId}) as {object:{objectId:string}};
    const {result}=await cdp.send('Runtime.callFunctionOn',{objectId:object.objectId,functionDeclaration:'function(){return (this.outerHTML||this.textContent||"").slice(0,160)}',returnByValue:true}) as {result:{value:string}};
    return result.value;
  }finally{await cdp.detach();}
}
export async function expectStructure(page:Page,screen:string,options?:{modal?:boolean}){
  expect.soft({screen,problems:await structureProblems(page,options)}).toEqual({screen,problems:[]});
}

/** A dialog takes focus when it opens, has a name, keeps Tab and Shift+Tab inside while it is
 * modal, closes with Escape and gives focus back to `opener`. */
export async function expectDialogFocus(page:Page,dialog:Locator,opener:Locator,{modal}:{modal:boolean}){
  await expect(dialog).toBeVisible();
  expect(await dialog.evaluate(e=>e.contains(document.activeElement)),'focus moved into the dialog').toBe(true);
  expect((await dialog.getAttribute('aria-label'))||(await dialog.getAttribute('aria-labelledby')),'the dialog is named').toBeTruthy();
  if(modal){
    await expect(dialog).toHaveAttribute('aria-modal','true');
    const count=await dialog.locator('button:not([disabled]),input:not([disabled]),select:not([disabled]),textarea:not([disabled]),a[href]').count();
    for(let step=0;step<count+2;step++){
      await page.keyboard.press('Tab');
      expect(await dialog.evaluate(e=>e.contains(document.activeElement)),`Tab ${step+1} stays in the dialog`).toBe(true);
    }
    for(let step=0;step<count+2;step++){
      await page.keyboard.press('Shift+Tab');
      expect(await dialog.evaluate(e=>e.contains(document.activeElement)),`Shift+Tab ${step+1} stays in the dialog`).toBe(true);
    }
  }
  await page.keyboard.press('Escape');
  await expect(dialog).toHaveCount(0);
  await expect(opener).toBeFocused();
}
