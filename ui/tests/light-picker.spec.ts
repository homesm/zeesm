import {test,expect,type Page} from '@playwright/test';
import {spawn,type ChildProcess} from 'node:child_process';
import {mkdtemp,writeFile,rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {randomBytes} from 'node:crypto';
import {stopChildren} from './processes';
import {COLORS,hsToRgb,kelvinToXy,miredFor,miredToKelvin,rgbToHs,rgbToXy,warmthPosition,warmthRange,wheelPoint,wheelPosition,xyToRgb} from '../src/lightColor';
const children:ChildProcess[]=[],token=randomBytes(32).toString('hex'),url='http://127.0.0.1:18927';
const headers={Authorization:'Bearer '+token};
let directory='';
test.beforeAll(async()=>{
  directory=await mkdtemp(join(tmpdir(),'zeesm-light-picker-ui-'));
  await writeFile(join(directory,'token'),token,{mode:0o600});
  await writeFile(join(directory,'config.toml'),[
    'schema_version=1','data_dir='+JSON.stringify(join(directory,'data')),
    '[api]','unix_socket=""','listen="127.0.0.1:18927"','token_file='+JSON.stringify(join(directory,'token')),
    '[ui]','enabled=true','assets_dir='+JSON.stringify(resolve('dist')),
    '[[networks]]','id="fdc49662-98a4-47ed-a3ed-8dbd045c3e2d"','name="Living room network"','backend="emulator"','transport="tcp:127.0.0.1:19227"','mode="attach"'
  ].join('\n'));
  // A color light (hue/saturation, XY and color temperature 153–500 mired) and a plain switch.
  children.push(spawn('../target/debug/zeesm-emulator',['--listen','127.0.0.1:19227','--devices','3','--standard-capabilities','--color-capabilities','25'],{stdio:'inherit'}));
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
/** Sign in and record the operation requests this page sends. */
async function start(page:Page){
  const errors:string[]=[],sent:Record<string,any>[]=[];
  page.on('pageerror',e=>errors.push(e.message));
  page.on('request',r=>{if(r.method()==='POST'&&r.url().endsWith('/api/v1/operations'))sent.push(r.postDataJSON())});
  await page.setViewportSize({width:1440,height:1050});await page.emulateMedia({colorScheme:'light'});
  await page.goto(url);await page.getByRole('button',{name:'Sign in with an API credential'}).click();await page.getByLabel('API credential',{exact:true}).fill(token);await page.getByRole('button',{name:'Connect',exact:true}).click();
  await expect(page.locator('html')).toHaveAttribute('data-theme','light');
  return {errors,last:(action:string)=>[...sent].reverse().find(b=>b.action===action)?.arguments};
}
async function theme(page:Page,mode:'light'|'dark'){await page.emulateMedia({colorScheme:mode});await expect(page.locator('html')).toHaveAttribute('data-theme',mode)}
const swatches=['Warm white','Neutral white','Daylight','Red','Orange','Yellow','Green','Turquoise','Blue','Purple','Pink'];

test('warmth and color arithmetic stays inside the light’s range',()=>{
  // Kelvin positions convert to mired values inside the verified range, ends included.
  const range=warmthRange(153,500);
  expect(range).toEqual({min:2000,max:6530,step:10});
  for(let kelvin=range.min;kelvin<=range.max;kelvin+=range.step){const mired=miredFor(kelvin,153,500);expect(mired).toBeGreaterThanOrEqual(153);expect(mired).toBeLessThanOrEqual(500)}
  expect([miredFor(range.min,153,500),miredFor(range.max,153,500),miredFor(2700,153,500),miredFor(6500,153,500)]).toEqual([500,153,370,154]);
  expect([miredFor(1500,153,454),miredFor(9000,200,500)]).toEqual([454,200]);
  expect([miredToKelvin(370),miredToKelvin(300),warmthPosition(300,range),warmthPosition(153,range)]).toEqual([2700,3330,3330,6530]);
  const narrow=warmthRange(251,252);expect(narrow.min).toBeLessThanOrEqual(narrow.max);
  for(const kelvin of [narrow.min,narrow.max])expect(miredFor(kelvin,251,252)).toBeGreaterThanOrEqual(251);
  // Swatch colors survive the trip through XY for lights that only take XY.
  expect(rgbToHs(hsToRgb({hue:30,saturation:100}))).toEqual({hue:30,saturation:100});
  for(const color of COLORS){const back=rgbToHs(xyToRgb(rgbToXy(hsToRgb(color))));expect(Math.abs(((back.hue-color.hue+540)%360)-180)).toBeLessThanOrEqual(3);expect(Math.abs(back.saturation-color.saturation)).toBeLessThanOrEqual(3)}
  const red=rgbToXy([1,0,0]),white=rgbToXy([1,1,1]),warm=kelvinToXy(2700);
  expect(red.x).toBeCloseTo(0.64,2);expect(red.y).toBeCloseTo(0.33,2);expect(white.x).toBeCloseTo(0.3127,3);expect(white.y).toBeCloseTo(0.329,3);expect(warm.x).toBeCloseTo(0.46,2);expect(warm.y).toBeCloseTo(0.41,2);
  // The wheel has red at the top, turns clockwise and is white in the middle.
  expect([wheelPoint(0,-100,100),wheelPoint(50,0,100),wheelPoint(2,2,100).saturation]).toEqual([{hue:0,saturation:100},{hue:90,saturation:50},0]);
  const right=wheelPosition({hue:90,saturation:100});expect(right.left).toBeCloseTo(100,6);expect(right.top).toBeCloseTo(50,6);
});

test('a light’s color, warmth and fade are picked in plain words on its page',async({page})=>{
  test.setTimeout(90000);
  const {errors,last}=await start(page);
  await page.getByRole('button',{name:'Emulated switch',exact:true}).click();
  const picker=page.getByRole('region',{name:'Light color for Emulated switch',exact:true});
  const wheel=picker.getByRole('slider',{name:'Color wheel for Emulated switch',exact:true}),warmth=picker.getByLabel('Warmth for Emulated switch',{exact:true}),speed=picker.getByLabel('Speed for Emulated switch',{exact:true});
  await expect(wheel).toBeVisible();
  for(const name of swatches)await expect(picker.getByRole('button',{name,exact:true})).toBeVisible();
  await expect(speed).toHaveValue('0');await expect(speed.locator('option:checked')).toHaveText('Instant');
  await expect(picker.getByRole('form',{name:'XY color for Emulated switch',exact:true})).toBeHidden();

  // A named swatch sends hue and saturation at once; the light's report then takes over.
  await picker.getByRole('button',{name:'Red',exact:true}).click();
  await expect.poll(()=>last('color.hs.set')).toEqual({hue:0,saturation:100,transition_ms:0});
  await expect(page.getByLabel('color_mode reading for Emulated switch',{exact:true})).toContainText('hs');
  await expect(picker.getByText('Reported by the light',{exact:true})).toBeVisible();
  await expect(picker.getByRole('button',{name:'Red',exact:true})).toHaveAttribute('aria-pressed','true');

  // A fade is chosen in seconds and sent in milliseconds; arrow keys turn the wheel.
  await speed.selectOption('1000');await expect(speed.locator('option:checked')).toHaveText('Fade over 1 s');
  await wheel.focus();for(let i=0;i<6;i++)await wheel.press('ArrowRight');
  await expect(wheel).toHaveAttribute('aria-valuenow','30');await expect(wheel).toHaveAttribute('aria-valuetext','Orange, 30°');
  await expect.poll(()=>last('color.hs.set')).toEqual({hue:30,saturation:100,transition_ms:1000});
  await expect(page.getByLabel('hue reading for Emulated switch',{exact:true})).toContainText('29.76');
  await picker.screenshot({path:'test-results/light-picker-device-focus.png'});

  // Warmth reads in plain words and Kelvin and sends mired inside the verified 153–500 range.
  await speed.selectOption('0');
  await expect(warmth).toHaveAttribute('min','2000');await expect(warmth).toHaveAttribute('max','6530');
  await warmth.fill('2700');
  await expect(picker.locator('.warmth output')).toHaveText('Warm white · 2700 K');await expect(warmth).toHaveAttribute('aria-valuetext','Warm white · 2700 K');
  await expect.poll(()=>last('color.temperature.set')).toEqual({mired:370,transition_ms:0});
  await expect(page.getByLabel('color_temperature_mired reading for Emulated switch',{exact:true})).toContainText('370');
  await expect(picker.getByRole('button',{name:'Warm white',exact:true})).toHaveAttribute('aria-pressed','true');
  await warmth.fill('6530');
  await expect.poll(()=>last('color.temperature.set')).toEqual({mired:153,transition_ms:0});
  await picker.getByRole('button',{name:'Daylight',exact:true}).click();
  await expect.poll(()=>last('color.temperature.set')).toEqual({mired:154,transition_ms:0});
  await expect(page.getByLabel('color_temperature_mired reading for Emulated switch',{exact:true})).toContainText('154');
  await picker.getByRole('button',{name:'Purple',exact:true}).click();
  await expect.poll(()=>last('color.hs.set')).toEqual({hue:275,saturation:100,transition_ms:0});
  await expect(page.getByLabel('color_mode reading for Emulated switch',{exact:true})).toContainText('hs');
  await picker.scrollIntoViewIfNeeded();
  await picker.screenshot({path:'test-results/light-picker-device-light.png'});
  await page.screenshot({path:'test-results/light-picker-device-desktop.png',fullPage:true});

  // Exact values stay available for power users.
  await picker.getByText('Advanced: exact values',{exact:true}).click();
  for(const form of ['XY color','Hue and saturation','Color temperature'])await expect(picker.getByRole('form',{name:`${form} for Emulated switch`,exact:true})).toBeVisible();
  await expect(picker.getByLabel('Color temperature (mired) for Emulated switch',{exact:true})).toHaveAttribute('min','153');
  // The exact form shows the light's own report (hue travels as 0–254, so 275° comes back as 274.96°).
  expect(Number(await picker.getByLabel('Hue (degrees) for Emulated switch',{exact:true}).inputValue())).toBeCloseTo(275,0);
  await picker.screenshot({path:'test-results/light-picker-device-advanced.png'});
  await picker.getByText('Advanced: exact values',{exact:true}).click();
  await expect(picker.getByRole('form',{name:'XY color for Emulated switch',exact:true})).toBeHidden();

  await theme(page,'dark');
  await picker.screenshot({path:'test-results/light-picker-device-dark.png'});
  await page.setViewportSize({width:390,height:844});
  await expect.poll(()=>page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth)).toBe(true);
  await picker.scrollIntoViewIfNeeded();
  await page.screenshot({path:'test-results/light-picker-device-mobile.png'});
  await theme(page,'light');
  await picker.screenshot({path:'test-results/light-picker-device-mobile-light.png'});
  expect(errors).toEqual([]);
});

test('a group’s lights take a color or warmth from the same picker',async({page})=>{
  test.setTimeout(90000);
  const {errors,last}=await start(page);
  await page.getByRole('button',{name:'Groups & scenes',exact:true}).click();
  await page.getByLabel('Group name',{exact:true}).fill('Evening lights');
  await page.getByLabel('Emulated switch · output',{exact:true}).check();await page.getByLabel('Emulated switch 3 · output',{exact:true}).check();
  await page.getByRole('button',{name:'Create group',exact:true}).click();
  const card=page.getByRole('article',{name:'Group Evening lights'});
  await expect(card.getByText('2/2 members confirmed',{exact:false})).toBeVisible();
  const picker=card.getByRole('region',{name:'Light color for Evening lights',exact:true});
  await expect(picker.getByRole('slider',{name:'Color wheel for Evening lights',exact:true})).toBeVisible();
  for(const name of swatches)await expect(picker.getByRole('button',{name,exact:true})).toBeVisible();
  await expect(picker.getByText('Pick a color or a white.',{exact:true})).toBeVisible();
  await expect(card.getByText('Only lights that support a setting receive it. Other members stay as they are.')).toBeVisible();

  // Groups report no color of their own, so the picker shows the choice it sent.
  await picker.getByRole('button',{name:'Blue',exact:true}).click();
  await expect.poll(()=>last('group.color.hs.set')).toEqual({hue:225,saturation:100,transition_ms:0});
  await expect.poll(async()=>(await operation('group.color.hs.set'))?.status).toBe('succeeded');
  await expect(picker.getByText('Your choice',{exact:true})).toBeVisible();
  await expect(picker.getByRole('button',{name:'Blue',exact:true})).toHaveAttribute('aria-pressed','true');
  await expect.poll(()=>reading('0x00124b0000000001','color_mode','color_mode')).toBe('hs');

  // A white uses color temperature, clamped to the range every receiving light shares.
  await picker.getByLabel('Speed for Evening lights',{exact:true}).selectOption('500');
  await picker.getByRole('button',{name:'Warm white',exact:true}).click();
  await expect.poll(()=>last('group.color.temperature.set')).toEqual({mired:370,transition_ms:500});
  await expect.poll(async()=>(await operation('group.color.temperature.set'))?.status).toBe('succeeded');
  await expect.poll(()=>reading('0x00124b0000000001','color_temperature','color_temperature_mired')).toBe(370);
  await expect(picker.locator('.warmth output')).toHaveText('Warm white · 2700 K');
  await card.scrollIntoViewIfNeeded();
  await card.screenshot({path:'test-results/light-picker-group-light.png'});

  await picker.getByText('Advanced: exact values',{exact:true}).click();
  for(const form of ['Color temperature','XY color','Hue and saturation'])await expect(picker.getByRole('form',{name:`${form} for Evening lights`,exact:true})).toBeVisible();
  await expect(picker.getByText('153–500')).toBeVisible();
  await card.screenshot({path:'test-results/light-picker-group-advanced.png'});
  await picker.getByText('Advanced: exact values',{exact:true}).click();

  await theme(page,'dark');
  await card.screenshot({path:'test-results/light-picker-group-dark.png'});
  await page.setViewportSize({width:390,height:844});
  await expect.poll(()=>page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth)).toBe(true);
  await card.scrollIntoViewIfNeeded();
  await card.screenshot({path:'test-results/light-picker-group-mobile.png'});
  expect(errors).toEqual([]);
});
