import type {ComponentChildren} from 'preact';
import {useEffect,useRef,useState} from 'preact/hooks';
import {intl,t} from './i18n';
import {COLORS,WHEEL,WHITES,css,hsToRgb,hueName,kelvinToRgb,kelvinToXy,miredFor,miredToKelvin,rgbToHs,rgbToXy,warmthPosition,warmthRange,warmthTrack,wheelPoint,wheelPosition,whiteName,xyToRgb,type HueSaturation,type Rgb} from './lightColor';
type Json=Record<string,any>;
type Act=(target:Json,action:string,args:Json)=>Promise<boolean>;
export type Channel={target:Json;action:string};
/** Color temperature with the verified physical range in mired; `note` explains why it cannot be set. */
export type Temperature=Channel&{minimum?:number;maximum?:number;note?:ComponentChildren};
/** The light's own last reports. Groups have none. */
export type Observed={mode?:string;hue?:number;saturation?:number;x?:number;y?:number;mired?:number};
export type PickerProps={name:string;hs?:Channel;xy?:Channel;temperature?:Temperature;observed?:Observed;disabled:boolean;act:Act;advanced:ComponentChildren};
type Look={rgb:Rgb;text:string;hs?:HueSaturation;mired?:number;swatch?:string};
type Preset={key:string;kelvin?:number;hs?:HueSaturation};
const SPEEDS=[0,500,1000,2000,5000,10000];
const names=():Record<string,string>=>({red:t('Red'),orange:t('Orange'),yellow:t('Yellow'),green:t('Green'),turquoise:t('Turquoise'),blue:t('Blue'),purple:t('Purple'),pink:t('Pink'),white:t('White'),warm:t('Warm white'),neutral:t('Neutral white'),daylight:t('Daylight')});
// Kelvin without digit grouping ("2700 K"); one formatter per selected language.
let plain:{locale:string;format:Intl.NumberFormat}|undefined;
const kelvinNumber=(value:number)=>{const locale=intl();if(plain?.locale!==locale)plain={locale,format:new Intl.NumberFormat(locale,{useGrouping:false})};return plain.format.format(value)};
const kelvinText=(mired:number)=>t('{white} · {kelvin} K',{white:names()[whiteName(miredToKelvin(mired))],kelvin:kelvinNumber(miredToKelvin(mired))});
const colorLook=(hs:HueSaturation,swatch?:string):Look=>({rgb:hsToRgb(hs),text:names()[swatch??hueName(hs)],hs,swatch});
const whiteLook=(mired:number,swatch?:string):Look=>({rgb:kelvinToRgb(1e6/mired),text:kelvinText(mired),mired,swatch});
const near=(a:HueSaturation,b:HueSaturation)=>Math.abs(((a.hue-b.hue+540)%360)-180)<=3&&Math.abs(a.saturation-b.saturation)<=3;
/** What the light last reported, using its active color mode when it has one. */
function reported(o:Observed|undefined,temperature:boolean):Look|undefined{
  if(!o)return;
  const hs=typeof o.hue==='number'&&typeof o.saturation==='number'?{hue:Math.round(o.hue)%360,saturation:Math.round(o.saturation)}:undefined;
  const xy=typeof o.x==='number'&&typeof o.y==='number'?{x:o.x,y:o.y}:undefined;
  const white=typeof o.mired==='number'&&o.mired>0?o.mired:undefined;
  if(o.mode==='temperature')return white?whiteLook(white):undefined;
  if(o.mode==='hs')return hs?colorLook(hs):undefined;
  if(o.mode==='xy')return xy?colorLook(rgbToHs(xyToRgb(xy))):undefined;
  if(white&&temperature&&!hs&&!xy)return whiteLook(white);
  if(hs)return colorLook(hs);
  if(xy)return colorLook(rgbToHs(xyToRgb(xy)));
  if(white)return whiteLook(white);
}
/** A friendly color and warmth picker for one light or a group. Swatches and the wheel send
 *  hue and saturation (or XY when the light only takes XY); whites use color temperature when
 *  the light has a verified range. Exact values stay available under Advanced. */
export default function LightPicker({name,hs,xy,temperature,observed,disabled,act,advanced}:PickerProps){
  const color=hs?{...hs,kind:'hs' as const}:xy?{...xy,kind:'xy' as const}:undefined;
  const range=temperature&&typeof temperature.minimum==='number'&&typeof temperature.maximum==='number'&&temperature.minimum>0&&temperature.minimum<=temperature.maximum?{minimum:temperature.minimum,maximum:temperature.maximum,slider:warmthRange(temperature.minimum,temperature.maximum)}:undefined;
  const seen=JSON.stringify(observed??null),last=reported(observed,!!temperature);
  const [picked,setPicked]=useState<{look:Look;seen:string}|null>(null),[pending,setPending]=useState(0);
  const [live,setLive]=useState<Look|null>(null),[warmth,setWarmth]=useState<number|null>(null),[speed,setSpeed]=useState(0);
  const timer=useRef(0),dragging=useRef(false),wheelNow=useRef<HueSaturation|null>(null),generation=useRef(0);
  // Delayed sends read the latest report and speed, not the ones from when they were scheduled.
  const now=useRef({seen,speed});now.current={seen,speed};
  useEffect(()=>()=>clearTimeout(timer.current),[]);
  // A choice stays shown until the light reports again; the report then wins.
  const chosen=picked&&(picked.seen===seen||!last)?picked.look:undefined;
  const shown=live??chosen??last;
  async function send(look:Look,channel:Channel,args:Json){
    clearTimeout(timer.current);
    const mine=++generation.current;
    setPicked({look,seen:now.current.seen});setLive(null);setWarmth(null);wheelNow.current=null;setPending(n=>n+1);
    try{if(!await act(channel.target,channel.action,{...args,transition_ms:now.current.speed})&&mine===generation.current)setPicked(null)}
    finally{setPending(n=>n-1)}
  }
  function sendColor(value:HueSaturation,swatch?:string){
    if(!color||disabled)return;
    const look=colorLook(value,swatch);
    if(color.kind==='hs')void send(look,color,{hue:value.hue%360,saturation:value.saturation});
    else void send(look,color,rgbToXy(look.rgb));
  }
  function sendWhite(kelvin:number,swatch?:string){
    if(disabled)return;
    if(range&&temperature){const mired=miredFor(kelvin,range.minimum,range.maximum);void send(whiteLook(mired,swatch),temperature,{mired});return}
    if(!color)return;
    const rgb=xyToRgb(kelvinToXy(kelvin)),value=rgbToHs(rgb),look:Look={rgb,text:names()[swatch??whiteName(kelvin)],hs:value,swatch};
    if(color.kind==='hs')void send(look,color,value);
    else void send(look,color,rgbToXy(rgb));
  }
  const later=(action:()=>void,ms:number)=>{clearTimeout(timer.current);timer.current=window.setTimeout(action,ms)};
  const point=(e:{clientX:number;clientY:number;currentTarget:EventTarget|null})=>{const box=(e.currentTarget as HTMLElement).getBoundingClientRect();return wheelPoint(e.clientX-box.left-box.width/2,e.clientY-box.top-box.height/2,box.width/2)};
  function drag(value:HueSaturation){wheelNow.current=value;setLive(colorLook(value))}
  function wheelKey(e:KeyboardEvent){
    if(disabled)return;
    const steps:Record<string,number>={ArrowRight:5,ArrowUp:5,ArrowLeft:-5,ArrowDown:-5,PageUp:30,PageDown:-30};
    const base=wheelNow.current??shown?.hs??{hue:0,saturation:100};
    const saturation=base.saturation<12?100:base.saturation;
    let next:HueSaturation;
    if(e.key in steps)next={hue:(base.hue+steps[e.key]+360)%360,saturation};
    else if(e.key==='Home'||e.key==='End')next={hue:e.key==='Home'?0:355,saturation};
    else return;
    e.preventDefault();drag(next);
    // Keys repeat quickly; send once the hue has settled.
    later(()=>{const value=wheelNow.current;if(value)sendColor(value)},400);
  }
  const busy=pending>0,words=names();
  const presets:Preset[]=[...(range||color?WHITES.map(w=>({key:w.key,kelvin:w.kelvin})):[]),...(color?COLORS.map(c=>({key:c.key,hs:{hue:c.hue,saturation:c.saturation}})):[])];
  const marker=color&&shown?.hs?wheelPosition(shown.hs):undefined;
  const slider=range?warmth??warmthPosition(shown?.mired??miredFor(4000,range.minimum,range.maximum),range.slider):0;
  const sliderMired=range?miredFor(slider,range.minimum,range.maximum):0;
  const caption=busy?t('Setting…'):live||(chosen&&shown===chosen)?t('Your choice'):shown?t('Reported by the light'):observed?t('The light has not reported its color yet.'):t('Pick a color or a white.');
  return <section class="light-picker" aria-label={t('Light color for {name}',{name})}>
    <div class="light-preview">
      <span class="light-bulb" aria-hidden="true" style={shown?{background:css(shown.rgb),boxShadow:`0 0 22px 4px ${css(shown.rgb)}`}:undefined}/>
      <div><strong>{shown?.text??t('Light color')}</strong><small role="status">{caption}</small></div>
    </div>
    <fieldset class="light-picker-body" disabled={disabled}>
      {color&&<div class="color-wheel" role="slider" tabIndex={disabled?-1:0} aria-disabled={disabled||undefined}
        aria-label={t('Color wheel for {name}',{name})} aria-valuemin={0} aria-valuemax={359} aria-valuenow={shown?.hs?.hue??0}
        aria-valuetext={shown?.hs?t('{color}, {hue}°',{color:shown.text,hue:shown.hs.hue}):t('Light color')} style={{background:WHEEL}}
        onPointerDown={e=>{if(disabled)return;e.currentTarget.setPointerCapture(e.pointerId);dragging.current=true;drag(point(e))}}
        onPointerMove={e=>{if(dragging.current)drag(point(e))}}
        onPointerUp={e=>{if(!dragging.current)return;dragging.current=false;sendColor(point(e))}}
        onPointerCancel={()=>{dragging.current=false;wheelNow.current=null;setLive(null)}}
        onKeyDown={wheelKey}>
        {marker&&shown&&<span class="wheel-marker" style={{left:`${marker.left}%`,top:`${marker.top}%`,background:css(shown.rgb)}}/>}
      </div>}
      <div class="light-choices">
        {presets.length>0&&<ul role="list" class="swatches" aria-label={t('Color presets')}>{presets.map(preset=>{
          const label=words[preset.key],mired=preset.kelvin&&range?miredFor(preset.kelvin,range.minimum,range.maximum):undefined;
          const rgb=preset.hs?hsToRgb(preset.hs):kelvinToRgb(mired?1e6/mired:preset.kelvin??4000);
          const pressed=!!shown&&(shown.swatch?shown.swatch===preset.key:preset.hs?!!shown.hs&&shown.mired===undefined&&near(shown.hs,preset.hs):mired!==undefined&&shown.mired===mired);
          return <li key={preset.key}><button type="button" class="swatch" aria-label={label} title={mired?kelvinText(mired):label} aria-pressed={pressed} style={{background:css(rgb)}}
            onClick={()=>preset.hs?sendColor(preset.hs,preset.key):sendWhite(preset.kelvin??4000,preset.key)}/></li>;
        })}</ul>}
        {temperature&&(range?<label class="warmth">
          <span class="warmth-heading"><span>{t('Warmth')}</span><output>{kelvinText(sliderMired)}</output></span>
          <input type="range" aria-label={t('Warmth for {name}',{name})} aria-valuetext={kelvinText(sliderMired)} min={range.slider.min} max={range.slider.max} step={range.slider.step} value={slider} style={{background:warmthTrack(range.slider)}}
            onInput={e=>{
              // Preview while the slider moves; send once it has rested for a moment.
              const kelvin=Number(e.currentTarget.value),mired=miredFor(kelvin,range.minimum,range.maximum);
              setWarmth(kelvin);setLive(whiteLook(mired));later(()=>void send(whiteLook(mired),temperature,{mired}),300);
            }}/>
          <span class="warmth-scale" aria-hidden="true"><span>{t('Warm')}</span><span>{t('Cool')}</span></span>
        </label>:temperature.note&&<p class="hint">{temperature.note}</p>)}
        <label class="light-speed">{t('Speed')}<select aria-label={t('Speed for {name}',{name})} value={String(speed)} onChange={e=>setSpeed(Number(e.currentTarget.value))}>
          {SPEEDS.map(ms=><option key={ms} value={String(ms)}>{ms?t('Fade over {seconds} s',{seconds:ms/1000}):t('Instant')}</option>)}
        </select></label>
      </div>
    </fieldset>
    <details class="light-advanced"><summary>{t('Advanced: exact values')}</summary>{advanced}</details>
  </section>;
}
