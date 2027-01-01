import {useEffect, useState} from 'preact/hooks';
import {t} from './i18n';
type Json=Record<string,any>;
// Capabilities with dedicated controls elsewhere; generic cluster access is in the advanced device console.
const dedicated=(id:string)=>id==='zeesm.switch'||id==='zeesm.level'||id.startsWith('zeesm.color')||id.startsWith('zeesm.zcl.')||id==='zeesm.button';
// A setting whose only values are on and off (a boolean, or two values named so in any case) is
// a switch: its on and off values as the setting takes them.
function onOff(schema:Json,choices?:string[]):{on:string;off:string}|undefined{
  if(schema.type==='boolean')return {on:'true',off:'false'};
  const on=choices?.find(v=>v.toLowerCase()==='on'),off=choices?.find(v=>v.toLowerCase()==='off');
  return choices?.length===2&&on&&off?{on,off}:undefined;
}
function Command({action,command,property,component,resource,observations,act}:{action:string;command:Json;property?:Json;component:Json;resource:Json;observations:Json;act:(target:Json,action:string,args:Json)=>Promise<boolean>}){
  const [name,schema]:[string|undefined,Json]=(Object.entries(command.arguments?.properties||{})[0] as [string,Json]|undefined)||[undefined,{}];
  // Booleans are offered as a two-value choice.
  const choices:string[]|undefined=schema.type==='boolean'?['true','false']:schema.enum;
  const [value,setValue]=useState<string>(()=>{const current=name?observations[`${component.id}/${name}`]:undefined;return current?.quality==='known'&&current.value!==null?String(current.value):choices?.[0]??(schema?.type==='string'?'':String(schema?.minimum??0))}),[pending,setPending]=useState(false);
  const label=property?.label||name;
  const offline=resource.availability!=='online';
  const run=async(args:Json)=>{setPending(true);try{await act({kind:'component',id:component.id},action,args)}finally{setPending(false)}};
  const pair=property&&name?onOff(schema,choices):undefined,[requested,setRequested]=useState<string|undefined>();
  const observed=name?observations[`${component.id}/${name}`]:undefined,known=observed?.quality==='known'&&observed.value!==null?String(observed.value):undefined;
  // The switch shows what the device reported; a change waits for the device to report it.
  useEffect(()=>{if(requested!==undefined&&requested===known)setRequested(undefined);},[known,requested]);
  if(pair&&name){
    const flip=async(next:string)=>{setRequested(next);setPending(true);try{if(!await act({kind:'component',id:component.id},action,{[name]:schema.type==='boolean'?next==='true':next}))setRequested(undefined);}finally{setPending(false)}};
    const shown=requested??known,waiting=requested!==undefined&&requested!==known;
    return <div class="capability-switch"><label class="switch"><input type="checkbox" role="switch" aria-label={t('{label} for {name}',{label,name:resource.name})} checked={shown===pair.on} disabled={pending||offline} onChange={e=>void flip(e.currentTarget.checked?pair.on:pair.off)}/><span aria-hidden="true"/>{label}</label>
      {waiting?<small role="status">{t('Waiting for the device to confirm.')}</small>:known===undefined&&<small>{t('Unknown')}</small>}</div>;
  }
  if(!name)return <button aria-label={t('{command} for {name}',{command:command.summary,name:resource.name})} title={command.summary} disabled={pending||offline} onClick={()=>run({})}>{pending?t('Sending…'):command.summary.replace(/^(\w+) the .*/,'$1')}</button>;
  return <form class="capability-command" aria-label={t('{command} for {name}',{command:command.summary,name:resource.name})} onSubmit={e=>{e.preventDefault();run({[name]:schema.type==='boolean'?value==='true':choices||schema.type==='string'?value:Number(value)})}}>
    <label>{label}{choices
      ?<select aria-label={t('{label} for {name}',{label,name:resource.name})} value={value} onChange={e=>setValue(e.currentTarget.value)}>{choices.map((v:string)=><option value={v}>{schema.type==='boolean'?(v==='true'?t('On'):t('Off')):v.replaceAll('_',' ')}</option>)}</select>
      :schema.type==='string'
        ?<input aria-label={t('{label} for {name}',{label,name:resource.name})} type="text" maxLength={schema.maxLength} placeholder={schema.description} required value={value} onInput={e=>setValue(e.currentTarget.value)}/>
        :<input aria-label={t('{label} for {name}',{label,name:resource.name})} type="number" min={schema.minimum} max={schema.maximum} step={schema.type==='integer'?'1':'any'} required value={value} onInput={e=>setValue(e.currentTarget.value)}/>}</label>
    {/* A setting is set; a command with one argument (clear a PIN for a user) names its effect. */}
    {property
      ?<button aria-label={t('Set {label} for {name}',{label:label.toLowerCase(),name:resource.name})} disabled={pending||offline}>{pending?t('Setting…'):t('Set')}</button>
      :<button aria-label={t('{command} for {name}',{command:command.summary,name:resource.name})} disabled={pending||offline}>{pending?t('Sending…'):command.summary}</button>}
    {!choices&&schema.minimum!==undefined&&<small>{schema.minimum}–{schema.maximum}{property?.unit?` ${property.unit}`:''}</small>}
  </form>
}
// Several fields sent together as one command (a siren warning), prefilled with defaults.
function CompositeCommand({action,command,component,resource,act}:{action:string;command:Json;component:Json;resource:Json;act:(target:Json,action:string,args:Json)=>Promise<boolean>}){
  // The order the device documents, not the schema's key order.
  const fields=((command.fields as string[]|undefined)??Object.keys(command.arguments.properties)).map(name=>[name,command.arguments.properties[name]]) as [string,Json][];
  const [values,setValues]=useState<Json>(()=>Object.fromEntries(fields.map(([name,schema])=>[name,command.defaults?.[name]??(schema.type==='boolean'?false:schema.type==='string'?(schema.enum?.[0]??''):schema.minimum??0)]))),[pending,setPending]=useState(false);
  const offline=resource.availability!=='online';
  const set=(name:string,value:unknown)=>setValues(v=>({...v,[name]:value}));
  return <form class="capability-command composite" aria-label={t('{command} for {name}',{command:command.summary,name:resource.name})} onSubmit={async e=>{e.preventDefault();setPending(true);try{await act({kind:'component',id:component.id},action,values)}finally{setPending(false);setValues(v=>Object.fromEntries(Object.entries(v).map(([k,x])=>[k,command.arguments.properties[k]?.writeOnly?'':x])))}}}>
    <h3>{command.summary}</h3>
    {fields.map(([name,schema])=>{const label=name.replaceAll('_',' ');const aria=t('{label} for {name}',{label,name:resource.name});return <label key={name}>{label}{schema.type==='boolean'
      ?<select aria-label={aria} value={String(values[name])} onChange={e=>set(name,e.currentTarget.value==='true')}><option value="true">{t('On')}</option><option value="false">{t('Off')}</option></select>
      :schema.type==='string'&&!schema.enum
        // Credentials (PIN codes) are typed hidden, never prefilled, and cleared after sending.
        ?<input aria-label={aria} type="password" inputMode="numeric" autoComplete="off" pattern={schema.format==='digits'?'[0-9]*':undefined} minLength={schema.minLength} maxLength={schema.maxLength} required value={values[name]} onInput={e=>set(name,e.currentTarget.value)}/>
      :schema.enum
        ?<select aria-label={aria} value={values[name]} onChange={e=>set(name,e.currentTarget.value)}>{schema.enum.map((v:string)=><option value={v}>{v.replaceAll('_',' ')}</option>)}</select>
        :<input aria-label={aria} type="number" min={schema.minimum} max={schema.maximum} step="1" required value={values[name]} onInput={e=>set(name,Number(e.currentTarget.value))}/>}</label>})}
    <button class="primary" aria-label={command.summary} disabled={pending||offline}>{pending?t('Sending…'):t('Send')}</button>
  </form>
}
export function CapabilityCommands({component,resource,observations,act}:{component:Json;resource:Json;observations:Json;act:(target:Json,action:string,args:Json)=>Promise<boolean>}){
  const capabilities=component.capabilities.filter((c:Json)=>!dedicated(c.id)&&Object.keys(c.commands||{}).length>0);
  if(!capabilities.length)return null;
  return <div class="capability-commands">{capabilities.map((c:Json)=>{
    const entries=Object.entries(c.commands as Json);
    const plain=entries.filter(([,command])=>!Object.keys(command.arguments?.properties||{}).length);
    // A command with several optional arguments (Tuya datapoints) gets one control per argument.
    const composite=entries.filter(([,command])=>command.composite);
    const valued=entries.filter(([,command])=>!command.composite&&Object.keys(command.arguments?.properties||{}).length).flatMap(([action,command])=>{
      const names=Object.keys(command.arguments.properties);
      return names.length===1?[[action,command]]:names.map(name=>[action,{...command,summary:t('Set {property}',{property:name.replaceAll('_',' ')}),arguments:{...command.arguments,properties:{[name]:command.arguments.properties[name]}}}]);
    }) as [string,Json][];
    return <fieldset class="capability" aria-label={t('{capability} controls for {name}',{capability:c.label||c.id,name:resource.name})}><legend>{c.label||c.id}</legend>
      {plain.length>0&&<div class="actions">{plain.map(([action,command])=><Command key={action} action={action} command={command} component={component} resource={resource} observations={observations} act={act}/>)}</div>}
      {composite.map(([action,command])=><CompositeCommand key={action} action={action} command={command} component={component} resource={resource} act={act}/>)}
      {valued.map(([action,command])=>{const name=Object.keys(command.arguments.properties)[0];return <Command key={`${action}:${name}`} action={action} command={command} property={c.properties?.[name]} component={component} resource={resource} observations={observations} act={act}/>})}
    </fieldset>
  })}</div>
}
