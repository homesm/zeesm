import AxeBuilder from '@axe-core/playwright';
import {expect,type Page} from '@playwright/test';

// Automated accessibility rules (axe-core) for the screen as shown: WCAG 2.0 and 2.1 levels A and
// AA and the WCAG 2.2 AA additions, which include color contrast, names and roles of controls,
// labels, target sizes and keyboard access to scrolling regions. A violation lists the rule and
// the first elements that break it.
export const TAGS=['wcag2a','wcag2aa','wcag21a','wcag21aa','wcag22aa'];
export async function expectAccessible(page:Page,screen:string){
  const result=await new AxeBuilder({page}).withTags(TAGS).analyze();
  const found=result.violations.map(v=>`${screen}: ${v.id} (${v.impact}) ${v.help}: ${v.nodes.slice(0,6).map(n=>n.target.join(' ')+(n.failureSummary?` [${n.failureSummary.replace(/\s+/g,' ').slice(0,160)}]`:'')).join(' | ')}`);
  expect(found).toEqual([]);
}
/** The page does not scroll sideways: every element fits the viewport's width or sits inside a
 * region that scrolls or clips on its own, such as a wide table. */
export async function expectNoSidewaysScroll(page:Page,screen:string){
  const result=await page.evaluate(()=>{
    const width=document.documentElement.clientWidth;
    const contained=(element:HTMLElement)=>{
      for(let parent=element.parentElement;parent&&parent!==document.body;parent=parent.parentElement)
        if(['auto','scroll','hidden','clip'].includes(getComputedStyle(parent).overflowX)&&parent.getBoundingClientRect().right<=width+1)return true;
      return false;
    };
    const wide=[...document.querySelectorAll<HTMLElement>('body *')].filter(e=>{const r=e.getBoundingClientRect();return r.width>0&&r.height>0&&r.right>width+1&&getComputedStyle(e).position!=='fixed'&&!contained(e)});
    return {fits:document.documentElement.scrollWidth<=width,wide:wide.slice(0,4).map(e=>`${e.tagName.toLowerCase()}${e.className&&typeof e.className==='string'?'.'+e.className.trim().replace(/\s+/g,'.'):''} right ${Math.round(e.getBoundingClientRect().right)} of ${width}`)};
  });
  expect({screen,...result}).toEqual({screen,fits:true,wide:[]});
}
