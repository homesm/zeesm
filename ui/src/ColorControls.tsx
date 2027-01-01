import type {ComponentChildren} from 'preact';
import {lazy,Suspense} from 'preact/compat';
import {useEffect,useRef,useState} from 'preact/hooks';
import {t} from './i18n';
import type {PickerProps} from './LightPicker';
type Json=Record<string,any>;
type Act=(target:Json,action:string,args:Json)=>Promise<boolean>;
export const colorDefinitions:Record<string,{action:string;label:string;fields:{key:string;property:string;label:string;initial:number}[]}>= {
  'zeesm.color_xy':{action:'color.xy.set',label:'XY color',fields:[{key:'x',property:'color_x',label:'X coordinate',initial:.3},{key:'y',property:'color_y',label:'Y coordinate',initial:.3}]},
  'zeesm.color_hs':{action:'color.hs.set',label:'Hue and saturation',fields:[{key:'hue',property:'hue',label:'Hue (degrees)',initial:180},{key:'saturation',property:'saturation',label:'Saturation (%)',initial:50}]},
  'zeesm.color_temperature':{action:'color.temperature.set',label:'Color temperature',fields:[{key:'mired',property:'color_temperature_mired',label:'Color temperature (mired)',initial:250}]},
};
const labelText=(key:string)=>({'XY color':t('XY color'),'Hue and saturation':t('Hue and saturation'),'Color temperature':t('Color temperature'),'X coordinate':t('X coordinate'),'Y coordinate':t('Y coordinate'),'Hue (degrees)':t('Hue (degrees)'),'Saturation (%)':t('Saturation (%)'),'Color temperature (mired)':t('Color temperature (mired)')} as Record<string,string>)[key]??key;
const setText=(key:string)=>({'XY color':t('Set xy color'),'Hue and saturation':t('Set hue and saturation'),'Color temperature':t('Set color temperature')} as Record<string,string>)[key]??key;
/** One color setting form. A device or a group supplies its own target, action and limits. */
export function ColorForm({capability,limits,name,target,action,readings,offline,unavailable,note,act}:{capability:string;limits:Json;name:string;target:Json;action:string;readings:unknown[];offline:boolean;unavailable:boolean;note:ComponentChildren;act:Act}){
  const definition=colorDefinitions[capability];
  const [values,setValues]=useState<Record<string,string>>(()=>Object.fromEntries(definition.fields.map((f,i)=>[f.key,String(readings[i]??f.initial)])));
  const [dirty,setDirty]=useState(false),[pending,setPending]=useState(false),[transition,setTransition]=useState('0'),dirtyNow=useRef(false);
  useEffect(()=>{if(!dirtyNow.current)setValues(previous=>Object.fromEntries(definition.fields.map((f,i)=>[f.key,typeof readings[i]==='number'?String(readings[i]):previous[f.key]])))},[JSON.stringify(readings),dirty]);
  const title=labelText(definition.label),setLabel=setText(definition.label);
  return <form class="color-control" aria-label={t('{control} for {device}',{control:title,device:name})} onSubmit={async e=>{
    e.preventDefault();if(unavailable)return;setPending(true);
    try{if(await act(target,action,{...Object.fromEntries(Object.entries(values).map(([key,value])=>[key,Number(value)])),transition_ms:Number(transition)})){dirtyNow.current=false;setDirty(false)}}
    finally{setPending(false)}
  }}>
    <fieldset disabled={pending||unavailable||offline}><legend>{title}</legend>
      {definition.fields.map(field=>{const range=limits[field.key],fieldLabel=labelText(field.label);return <label>{fieldLabel}<input aria-label={t('{control} for {device}',{control:fieldLabel,device:name})} type="number" min={range.minimum} max={range.maximum} step={range.type==='integer'?'1':'any'} required value={values[field.key]} onInput={e=>{const value=e.currentTarget.value;dirtyNow.current=true;setDirty(true);setValues(previous=>({...previous,[field.key]:value}))}}/><small>{range.minimum}–{range.maximum}</small></label>})}
      <label>{t('Transition (milliseconds)')}<input aria-label={t('{control} transition for {device}',{control:title,device:name})} type="number" min="0" max="6553400" step="1" required value={transition} onInput={e=>setTransition(e.currentTarget.value)}/></label>
      <button aria-label={t('{control} for {device}',{control:setLabel,device:name})}>{pending?t('Setting…'):setLabel}</button>
    </fieldset>
    {note}
    {capability==='zeesm.color_temperature'&&<small>{t('Higher mired values are warmer; 250 mired is 4000 K.')}</small>}
  </form>
}
const unverified=()=>t('Color temperature limits are unverified. Retry the device interview before changing temperature.');
function Control({capability,component,resource,observations,act}:{capability:Json;component:Json;resource:Json;observations:Json;act:Act}){
  const definition=colorDefinitions[capability.id],command=capability.commands[definition.action];
  const readings=definition.fields.map(f=>observations[`${component.id}/${f.property}`]?.value);
  const unavailable=command.available===false;
  return <ColorForm capability={capability.id} limits={command.arguments} name={resource.name} target={{kind:'component',id:component.id}} action={definition.action} readings={readings} offline={resource.availability!=='online'} unavailable={unavailable} act={act}
    note={unavailable?<p role="status">{unverified()}</p>:<small>{t('Preserves the device’s on/off setting. Transition rounds up to 100 ms.')}</small>}/>;
}
// The picker is loaded only when a light is on screen.
const LightPicker=lazy(()=>import('./LightPicker'));
export function Picker(props:PickerProps){return <Suspense fallback={null}><LightPicker {...props}/></Suspense>}
/** One picker per light: shown with the first component of an endpoint that has a color
 *  capability and fed by the color components of that endpoint. Their exact forms sit under Advanced. */
export function ColorControls({component,resource,observations,act}:{component:Json;resource:Json;observations:Json;act:Act}){
  const colorful=(c:Json)=>c.capabilities.some((cap:Json)=>colorDefinitions[cap.id]);
  const siblings=resource.components.filter((c:Json)=>c.endpoint===component.endpoint);
  if(siblings.find(colorful)?.id!==component.id)return null;
  const find=(id:string)=>{for(const c of siblings){const capability=c.capabilities.find((cap:Json)=>cap.id===id);if(capability)return {component:c,capability}}return undefined};
  const reading=(found:{component:Json}|undefined,property:string)=>{const o=found&&observations[`${found.component.id}/${property}`];return o?.quality==='known'?o.value:undefined};
  const number=(value:unknown)=>typeof value==='number'?value:undefined;
  const xy=find('zeesm.color_xy'),hs=find('zeesm.color_hs'),temperature=find('zeesm.color_temperature'),mode=find('zeesm.color_mode');
  const command=temperature?.capability.commands['color.temperature.set'],verified=command&&command.available!==false;
  const channel=(found:{component:Json}|undefined,action:string)=>found&&{target:{kind:'component',id:found.component.id},action};
  const active=reading(mode,'color_mode');
  const name=new Set(resource.components.filter(colorful).map((c:Json)=>c.endpoint)).size>1?`${resource.name} · ${component.key}`:resource.name;
  return <Picker name={name} disabled={resource.availability!=='online'} act={act} hs={channel(hs,'color.hs.set')} xy={channel(xy,'color.xy.set')}
    temperature={temperature&&{...channel(temperature,'color.temperature.set')!,minimum:verified?command.arguments?.mired?.minimum:undefined,maximum:verified?command.arguments?.mired?.maximum:undefined,note:verified?undefined:unverified()}}
    observed={{mode:typeof active==='string'?active:undefined,hue:number(reading(hs,'hue')),saturation:number(reading(hs,'saturation')),x:number(reading(xy,'color_x')),y:number(reading(xy,'color_y')),mired:number(reading(temperature,'color_temperature_mired'))}}
    advanced={<>{[xy,hs,temperature].filter((found):found is {component:Json;capability:Json}=>found!==undefined).map(found=><Control key={found.capability.id} capability={found.capability} component={found.component} resource={resource} observations={observations} act={act}/>)}</>}/>;
}
