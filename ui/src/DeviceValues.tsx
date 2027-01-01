import {useEffect,useRef,useState} from 'preact/hooks';
import {ColorControls} from './ColorControls';
import {CapabilityCommands} from './CapabilityCommands';
import {t,formatNumber} from './i18n';
type Json=Record<string,any>;
export const labels=():Record<string,string>=>({temperature:t('Temperature'),humidity:t('Humidity'),battery:t('Battery'),illuminance:t('Illuminance'),occupancy:t('Occupancy'),level:t('Level'),color_x:t('X coordinate'),color_y:t('Y coordinate'),hue:t('Hue'),saturation:t('Saturation'),color_temperature_mired:t('Color temperature'),color_mode:t('Active color mode')});
/** A reading in words, with its unit; the device page and the compact card share it. */
export function readingText(property:string,schema:Json,observation:Json|undefined){
  const known=observation?.quality==='known'&&observation.value!==null;
  const value=!known?t('Waiting for a report'):typeof observation!.value==='boolean'?(property==='occupancy'?(observation!.value?t('Occupied'):t('Clear')):schema.label?(observation!.value?t('Yes'):t('No')):(observation!.value?t('On'):t('Off'))):typeof observation!.value==='number'?formatNumber(observation!.value,{maximumFractionDigits:2}):String(observation!.value).replaceAll('_',' ');
  return `${value}${known&&schema.unit?` ${schema.unit}`:''}`;
}
/** On/off for one switch component; both buttons until the device reports its state. */
export function SwitchControl({component,resource,observations,act}:{component:Json;resource:Json;observations:Json;act:(target:Json,action:string,args:Json)=>Promise<boolean>}){
  const on=observations[`${component.id}/on`];const known=on?.quality==='known'&&typeof on.value==='boolean';
  const name=resource.name+(resource.components.filter((c:Json)=>c.capabilities.some((v:Json)=>v.id==='zeesm.switch')).length>1?` · ${component.key}`:'');
  const offline=resource.availability!=='online';
  return known?<button aria-label={on.value?t('Turn {name} off',{name}):t('Turn {name} on',{name})} disabled={offline} onClick={()=>act({kind:'component',id:component.id},'switch.set',{on:!on.value})}>{on.value?t('Turn off'):t('Turn on')}</button>:<div class="unknown-switch"><button aria-label={t('Turn {name} on',{name})} disabled={offline} onClick={()=>act({kind:'component',id:component.id},'switch.set',{on:true})}>{t('Turn on')}</button><button aria-label={t('Turn {name} off',{name})} disabled={offline} onClick={()=>act({kind:'component',id:component.id},'switch.set',{on:false})}>{t('Turn off')}</button></div>;
}
/** Readings and controls of one component; `title` names it in words. */
export function DeviceValues({component,title,resource,observations,act}:{component:Json;title:string;resource:Json;observations:Json;act:(target:Json,action:string,args:Json)=>Promise<boolean>}){
  const levelObservation=observations[`${component.id}/level`];
  const [level,setLevel]=useState(levelObservation?.value??127),[dirty,setDirty]=useState(false),[pending,setPending]=useState(false),dirtyNow=useRef(false);
  useEffect(()=>{if(!dirtyNow.current&&typeof levelObservation?.value==='number')setLevel(levelObservation.value)},[levelObservation?.value,dirty]);
  // Friendly properties are always listed; generic cluster attributes only once reported.
  // Generic entries first so a friendly property's label and unit win for a shared name.
  const ordered=[...component.capabilities].sort((a:Json,b:Json)=>Number(!a.id.startsWith('zeesm.zcl.'))-Number(!b.id.startsWith('zeesm.zcl.')));
  const properties=Object.assign({},...ordered.map((c:Json)=>Object.fromEntries(Object.entries(c.properties||{}).filter(([property])=>!c.id.startsWith('zeesm.zcl.')||observations[`${component.id}/${property}`]?.quality==='known'))));
  const isSwitch=component.capabilities.some((c:Json)=>c.id==='zeesm.switch'),isLevel=component.capabilities.some((c:Json)=>c.id==='zeesm.level');
  return <section class="component-values" aria-label={t('{component} of {name}',{component:title,name:resource.name})}>
    <ColorControls component={component} resource={resource} observations={observations} act={act}/>
    <CapabilityCommands component={component} resource={resource} observations={observations} act={act}/>
    {Object.entries(properties).map(([property,definition])=>{
      const observation=observations[`${component.id}/${property}`],schema=definition as Json;
      return <div class="device-value" aria-label={t('{property} reading for {name}',{property,name:resource.name})}><span>{property==='on'?t('Observed'):labels()[property]||schema.label||property}: <strong>{readingText(property,schema,observation)}</strong>{observation?.stale?' · '+t('stale'):''}</span></div>
    })}
    {isSwitch&&<SwitchControl component={component} resource={resource} observations={observations} act={act}/>}
    {isLevel&&<form class="level-control" onSubmit={async e=>{e.preventDefault();setPending(true);try{if(await act({kind:'component',id:component.id},'level.set',{level:Number(level),with_on_off:true})){dirtyNow.current=false;setDirty(false)}}finally{setPending(false)}}}><label>{t('Brightness')}<input aria-label={t('Level for {name}',{name:resource.name})} type="number" min="0" max="254" step="1" required disabled={pending} value={level} onInput={e=>{dirtyNow.current=true;setDirty(true);setLevel(e.currentTarget.value)}}/></label><button aria-label={t('Set level for {name}',{name:resource.name})} disabled={pending||resource.availability!=='online'}>{pending?t('Setting…'):t('Set level')}</button><small>0–254 · {t('Setting brightness also updates on/off.')}</small></form>}
  </section>
}
