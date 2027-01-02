import {useState} from 'preact/hooks';
import {ColorForm,Picker} from './ColorControls';
import {formatNumber,t} from './i18n';
type Json=Record<string,any>;
type Act=(target:Json,action:string,args:Json)=>Promise<boolean>;
type Offer={members:number;capability:Json;minimum?:number;maximum?:number};
const lights=[
  {key:'level',action:'group.level.set',command:'level.set',capability:'zeesm.level'},
  {key:'color_temperature',action:'group.color.temperature.set',command:'color.temperature.set',capability:'zeesm.color_temperature'},
  {key:'color_xy',action:'group.color.xy.set',command:'color.xy.set',capability:'zeesm.color_xy'},
  {key:'color_hs',action:'group.color.hs.set',command:'color.hs.set',capability:'zeesm.color_hs'},
] as const;
// The gateway's own rule, applied to the inventory this view already has: a control is offered
// when a confirmed member's endpoint supports it, and color temperature uses the range every
// receiving member reports. The gateway checks again when the command arrives.
const shared=()=>t('These lights share no color temperature range. Set it on each light instead.');
export function groupLights(group:Json,resources:Json[]):Record<string,Offer>{
  const byComponent=new Map<string,{resource:Json;component:Json}>();
  for(const resource of resources)for(const component of resource.components)byComponent.set(component.id,{resource,component});
  const offers:Record<string,Offer>={};
  for(const light of lights){
    let members=0,confirmed=0,capability:Json|undefined,minimum:number|undefined,maximum:number|undefined;
    for(const id of group.members as string[]){
      const found=byComponent.get(id);if(!found)continue;
      const cap=found.resource.components.filter((c:Json)=>c.endpoint===found.component.endpoint).flatMap((c:Json)=>c.capabilities).find((c:Json)=>c.id===light.capability);
      if(!cap)continue;
      if(light.key==='color_temperature'){
        const command=cap.commands?.[light.command],mired=command?.arguments?.mired;
        if(command?.available===false||typeof mired?.minimum!=='number'||typeof mired?.maximum!=='number')continue;
        minimum=Math.max(minimum??mired.minimum,mired.minimum);maximum=Math.min(maximum??mired.maximum,mired.maximum);
      }
      members++;capability??=cap;if(group.confirmed_members.includes(id))confirmed++;
    }
    if(confirmed>0&&capability)offers[light.key]={members,capability,minimum,maximum};
  }
  return offers;
}
export default function GroupLights({group,resources,act}:{group:Json;resources:Json[];act:Act}){
  const [brightness,setBrightness]=useState('50'),[pending,setPending]=useState(false);
  const offers=groupLights(group,resources);
  if(!Object.keys(offers).length)return null;
  const target={kind:'group',id:group.id},blocked=group.pending_removals?.length>0;
  const partial=Object.values(offers).some(offer=>offer.members<group.members.length);
  const colors=lights.filter(light=>light.key!=='level'&&offers[light.key]),temperature=offers.color_temperature;
  const disjoint=!!temperature&&temperature.minimum!>temperature.maximum!;
  return <section class="group-lights" aria-label={t('Light controls for {name}',{name:group.name})}>
    {offers.level&&<form class="level-control" onSubmit={async e=>{e.preventDefault();setPending(true);try{await act(target,'group.level.set',{level:Math.max(1,Math.round(Number(brightness)*254/100)),with_on_off:true})}finally{setPending(false)}}}>
      <label>{t('Brightness')}<input aria-label={t('Brightness for {name}',{name:group.name})} type="range" min="1" max="100" step="1" disabled={pending||blocked} value={brightness} onInput={e=>setBrightness(e.currentTarget.value)}/></label>
      <output>{formatNumber(Number(brightness)/100,{style:'percent'})}</output>
      <button aria-label={t('Set brightness for {name}',{name:group.name})} disabled={pending||blocked}>{pending?t('Setting…'):t('Set brightness')}</button>
      <small>{t('Setting brightness also updates on/off.')}</small>
    </form>}
    {colors.length>0&&<Picker name={group.name} disabled={blocked} act={act}
      hs={offers.color_hs&&{target,action:'group.color.hs.set'}} xy={offers.color_xy&&{target,action:'group.color.xy.set'}}
      temperature={temperature&&{target,action:'group.color.temperature.set',minimum:disjoint?undefined:temperature.minimum,maximum:disjoint?undefined:temperature.maximum,note:disjoint?shared():undefined}}
      advanced={colors.map(light=>{
        const offer=offers[light.key],isTemperature=light.key==='color_temperature';
        const limits=isTemperature?{mired:{type:'integer',minimum:offer.minimum,maximum:offer.maximum}}:offer.capability.commands[light.command].arguments;
        return <ColorForm key={light.key} capability={light.capability} limits={limits} name={group.name} target={target} action={light.action} readings={isTemperature&&!disjoint?[Math.min(Math.max(250,offer.minimum!),offer.maximum!)]:[]} offline={blocked} unavailable={isTemperature&&disjoint} act={act}
          note={isTemperature&&disjoint?<p role="status">{shared()}</p>:<small>{t('Preserves each light’s on/off setting. Transition rounds up to 100 ms.')}</small>}/>;
      })}/>}
    {partial&&<p class="muted">{t('Only lights that support a setting receive it. Other members stay as they are.')}</p>}
  </section>
}
