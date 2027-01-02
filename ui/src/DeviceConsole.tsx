import {useEffect,useRef,useState} from 'preact/hooks';
import OperationEvidence from './OperationEvidence';
import {api,type Json} from './api';
import {t,tn} from './i18n';

// Advanced console for a device's standard clusters. It uses only the typed generic
// actions (zcl.read, zcl.write, zcl.command) and the cluster description that action
// discovery returns for one component, so no raw frames and no cluster tables in the UI.
type Schema={type:string;minimum?:number;maximum?:number;minLength?:number;maxLength?:number;format?:string};
type Attribute={name:string;id:number;data_type:string;access?:string;schema?:Schema};
type Argument={name:string;data_type:string;schema:Schema};
type Command={name:string;id:number;arguments:Argument[]};
type Action={action:string;available:boolean;unavailable_reason?:string|null;zcl?:{cluster:string;cluster_id:number;attributes?:Attribute[];commands?:Command[]}};
type Reading={value?:unknown;status?:number;missing?:boolean};
type Review={kind:'write';attribute:Attribute;value:unknown}|{kind:'command';command:Command;values:Record<string,unknown>};
type Sent={review:Review;operation?:Json;error?:string};

const READ_LIMIT=32; // zcl.read names at most 32 attributes per request.
const hex=(value:number,digits=4)=>`0x${value.toString(16).padStart(digits,'0')}`;
const words=(name:string)=>name.replaceAll('_',' ');
const generic=(component:Json):Json|undefined=>component.capabilities.find((c:Json)=>typeof c.id==='string'&&c.id.startsWith('zeesm.zcl.'));
const partLabel=(component:Json)=>t('{part} (endpoint {endpoint})',{part:words(String(component.key).replace(/^ep\d+\./,'')),endpoint:component.endpoint});
const safe=(value?:number)=>value===undefined?undefined:Math.min(Number.MAX_SAFE_INTEGER,Math.max(Number.MIN_SAFE_INTEGER,value));
const outcome=(status:string)=>({succeeded:t('Done'),failed:t('Failed'),unknown:t('Outcome unknown'),expired:t('Expired'),cancelled:t('Cancelled')} as Record<string,string>)[status]||status;
// Status codes as the Zigbee Cluster Library specification defines them.
function explain(status:number){
  return ({0x01:t('The device reported a failure.'),0x7e:t('The device did not allow this request.'),0x80:t('The device could not understand the request.'),0x81:t('The device does not support this command.'),0x85:t('The device rejected one of the values.'),0x86:t('The device does not have this setting.'),0x87:t('The device rejected the value.'),0x88:t('The device does not allow changing this setting.'),0x8d:t('The device expected a different kind of value.')} as Record<number,string>)[status]||t('The device answered with an error.');
}
// Refusals name the device's status as "status 0x86"; it is shown as text only.
function refusal(message:string){const match=/status 0x([0-9a-f]{2})\b/i.exec(message);return match?parseInt(match[1],16):null}
function shown(value:unknown){
  if(value===null||value===undefined)return t('No value');
  if(typeof value==='boolean')return value?t('Yes'):t('No');
  if(typeof value==='object')return typeof (value as Json).hex==='string'?`0x${(value as Json).hex}`:JSON.stringify(value);
  return String(value);
}
function hint(schema:Schema){
  if(schema.type==='boolean')return t('Yes or no');
  if(schema.type==='string')return schema.format==='hex64'?t('IEEE address, such as 0x00124b0000000001'):t('Text, up to {length} characters',{length:schema.maxLength??254});
  if(schema.type==='integer')return t('Whole number from {minimum} to {maximum}',{minimum:safe(schema.minimum)??0,maximum:safe(schema.maximum)??0});
  return t('Number');
}
function initial(schema:Schema,current?:unknown){
  if(current!==undefined&&current!==null&&typeof current!=='object')return String(current);
  return schema.type==='boolean'?'false':schema.type==='string'?'':'0';
}
function parse(schema:Schema,text:string):{value?:unknown;error?:string}{
  if(schema.type==='boolean')return {value:text==='true'};
  if(schema.type==='string')return {value:text};
  const number=Number(text);
  if(!text.trim()||!Number.isFinite(number))return {error:t('Enter a number.')};
  if(schema.type==='integer'&&!Number.isSafeInteger(number))return {error:t('Enter a whole number.')};
  if((schema.minimum!==undefined&&number<schema.minimum)||(schema.maximum!==undefined&&number>schema.maximum))return {error:hint(schema)};
  return {value:number};
}
// Submit one operation and follow only it until it finishes; nothing polls otherwise.
async function perform(component:string,action:string,args:Json,timeout:number,signal:AbortSignal):Promise<Json>{
  const accepted=await api('operations',{method:'POST',signal,body:JSON.stringify({request_id:crypto.randomUUID(),admit_before:new Date(Date.now()+30000).toISOString(),target:{kind:'component',id:component},action,arguments:args,timeout_ms:timeout})});
  const deadline=Date.now()+timeout+5000;
  while(!signal.aborted&&Date.now()<deadline){
    const operation=await api(`operations/${accepted.operation_id}`,{signal});
    if(!['queued','running'].includes(operation.status))return operation;
    await new Promise(resolve=>setTimeout(resolve,200));
  }
  throw Error(t('The operation is still pending. Check Operations for its final outcome.'));
}
function ValueInput({schema,value,label,onChange}:{schema:Schema;value:string;label:string;onChange:(value:string)=>void}){
  if(schema.type==='boolean')return <select aria-label={label} value={value} onChange={e=>onChange(e.currentTarget.value)}><option value="true">{t('Yes')}</option><option value="false">{t('No')}</option></select>;
  if(schema.type==='string')return schema.format==='hex64'
    ?<input aria-label={label} type="text" required pattern="0x[0-9a-fA-F]{16}" maxLength={18} placeholder="0x0000000000000000" value={value} onInput={e=>onChange(e.currentTarget.value)}/>
    :<input aria-label={label} type="text" maxLength={schema.maxLength} value={value} onInput={e=>onChange(e.currentTarget.value)}/>;
  return <input aria-label={label} type="number" required min={safe(schema.minimum)} max={safe(schema.maximum)} step={schema.type==='integer'?'1':'any'} value={value} onInput={e=>onChange(e.currentTarget.value)}/>;
}
function Outcome({sent,busy,readBack}:{sent:Sent;busy:boolean;readBack:(name:string)=>void}){
  const {review,operation,error}=sent;
  if(error)return <p role="alert">{error}</p>;
  if(!operation)return <p role="status">{t('Sending to the device…')}</p>;
  const what=review.kind==='write'?t('Change to {setting}',{setting:words(review.attribute.name)}):t('Command {command}',{command:words(review.command.name)});
  const ok=operation.status==='succeeded',status=operation.status==='failed'?refusal(operation.error?.message||''):null;
  const reply=operation.result?.response_command;
  return <div role="status" class={ok?'console-outcome':'console-outcome error'} aria-label={t('Device answer')}>
    <p><strong>{t('{status}: {message}',{status:what,message:outcome(operation.status)})}</strong></p>
    {ok?(review.kind==='write'?<p>{t('The device accepted the new value.')} <button disabled={busy} onClick={()=>readBack(review.attribute.name)}>{t('Read it back')}</button></p>:<p>{t('The device accepted the command.')}</p>)
      :status!==null?<p>{explain(status)} <small>{t('Device status {status}',{status:hex(status,2)})}</small></p>
      :<p>{operation.error?.message||t('See Operations for details.')}</p>}
    {ok&&review.kind==='command'&&typeof reply==='number'&&reply!==0x0b&&<p>{t('The device replied with response {command}.',{command:hex(reply,2)})} <code>{String(operation.result.response||'')}</code></p>}
    <OperationEvidence items={operation.evidence||[]}/>
  </div>;
}
function ClusterConsole({component,resource,observations}:{component:Json;resource:Json;observations:Json}){
  const capability=generic(component)||{};
  const [actions,setActions]=useState<Action[]|null>(null),[loadError,setLoadError]=useState('');
  const [chosen,setChosen]=useState<string[]>([]),[readings,setReadings]=useState<Record<string,Reading>>({}),[readOutcome,setReadOutcome]=useState<Json|null>(null);
  const [writeName,setWriteName]=useState(''),[writeText,setWriteText]=useState<string|null>(null);
  const [commandName,setCommandName]=useState(''),[commandTexts,setCommandTexts]=useState<Record<string,string>>({});
  const [review,setReview]=useState<Review|null>(null),[sent,setSent]=useState<Sent|null>(null),[busy,setBusy]=useState(''),[error,setError]=useState('');
  const alive=useRef(true),controller=useRef<AbortController>(new AbortController());
  useEffect(()=>{
    alive.current=true;const abort=controller.current;
    api(`actions?target_kind=component&target_id=${encodeURIComponent(component.id)}`,{signal:abort.signal}).then(value=>{if(alive.current)setActions(value.items)}).catch(e=>{if(alive.current&&!abort.signal.aborted)setLoadError((e as Error).message)});
    return()=>{alive.current=false;abort.abort()};
  },[]);
  const find=(name:string)=>actions?.find(a=>a.action===name);
  const reader=find('zcl.read'),writer=find('zcl.write'),sender=find('zcl.command');
  const attributes=reader?.zcl?.attributes||[],writable=(writer?.zcl?.attributes||[]).filter(a=>a.schema),commands=sender?.zcl?.commands||[];
  const blocked=[reader,writer,sender].some(a=>a&&!a.available);
  const offersChanges=!!capability.commands?.['zcl.write']||!!capability.commands?.['zcl.command'];
  const known=(name:string)=>{const observation=observations[`${component.id}/${name}`];return readings[name]?.value??(observation?.quality==='known'?observation.value:undefined)};
  const attribute=writable.find(a=>a.name===writeName)||writable[0];
  const writeValue=attribute?.schema?writeText??initial(attribute.schema,known(attribute.name)):'';
  const command=commands.find(c=>c.name===commandName)||commands[0];
  const argumentValue=(argument:Argument)=>commandTexts[argument.name]??initial(argument.schema);
  async function read(names:string[]|null){
    setBusy('read');setError('');setReadOutcome(null);
    try{
      const operation=await perform(component.id,'zcl.read',names?{attributes:names}:{},60000,controller.current.signal);
      if(!alive.current)return;
      setReadOutcome(operation);
      if(operation.status!=='succeeded')return;
      const result=operation.result||{},byId=new Map(attributes.map(a=>[a.id,a.name] as [number,string]));
      const statuses=new Map<number,number>((result.attribute_statuses||[]).map((s:Json)=>[s.attribute,s.status]));
      const next:Record<string,Reading>={};
      for(const [name,value] of Object.entries(result.values||{}))next[name]={value};
      for(const id of result.unsupported_attributes||[]){const name=byId.get(id);if(name)next[name]={status:statuses.get(id),missing:true}}
      setReadings(old=>({...old,...next}));
    }catch(e){if(alive.current&&!controller.current.signal.aborted)setError((e as Error).message)}
    finally{if(alive.current)setBusy('')}
  }
  function reviewWrite(event:Event){
    event.preventDefault();if(!attribute?.schema)return;
    const parsed=parse(attribute.schema,writeValue);
    if(parsed.error!==undefined){setError(parsed.error);return}
    setError('');setSent(null);setReview({kind:'write',attribute,value:parsed.value});
  }
  function reviewCommand(event:Event){
    event.preventDefault();if(!command)return;
    const values:Record<string,unknown>={};
    for(const argument of command.arguments){
      const parsed=parse(argument.schema,argumentValue(argument));
      if(parsed.error!==undefined){setError(t('{name}: {value}',{name:words(argument.name),value:parsed.error}));return}
      values[argument.name]=parsed.value;
    }
    setError('');setSent(null);setReview({kind:'command',command,values});
  }
  async function send(){
    if(!review)return;
    const current=review;setReview(null);setBusy('send');setError('');setSent({review:current});
    try{
      const operation=current.kind==='write'
        ?await perform(component.id,'zcl.write',{attribute:current.attribute.name,value:current.value},30000,controller.current.signal)
        :await perform(component.id,'zcl.command',{command:current.command.name,arguments:current.values},30000,controller.current.signal);
      if(alive.current)setSent({review:current,operation});
    }catch(e){if(alive.current&&!controller.current.signal.aborted)setSent({review:current,error:(e as Error).message})}
    finally{if(alive.current)setBusy('')}
  }
  const toggle=(name:string,on:boolean)=>setChosen(old=>on?(old.includes(name)||old.length>=READ_LIMIT?old:[...old,name]):old.filter(n=>n!==name));
  if(loadError)return <p role="alert">{loadError}</p>;
  if(!actions)return <p role="status">{t('Loading device settings…')}</p>;
  const description=reader?.zcl||writer?.zcl||sender?.zcl;
  const values=readOutcome?.status==='succeeded'?Object.keys(readOutcome.result?.values||{}).length:0,missing=readOutcome?.status==='succeeded'?(readOutcome.result?.unsupported_attributes||[]).length:0;
  return <div class="console-cluster">
    {description&&<p class="muted">{t('Standard cluster {cluster} ({id})',{cluster:description.cluster,id:hex(description.cluster_id)})}</p>}
    {blocked&&<p role="status">{t('The Zigbee network is not ready, so the device cannot be reached right now.')}</p>}
    {resource.availability!=='online'&&<p>{t('The device seems to be offline. Wake it, for example by pressing a button, or requests may fail.')}</p>}
    {reader&&<section aria-label={t('Read settings')}>
      <h3>{t('Read settings')}</h3>
      <div class="table-scroll" tabIndex={0} role="region" aria-label={t('Settings of {part}',{part:partLabel(component)})}><table><caption>{t('Settings this part of the device declares')}</caption>
        <thead><tr><th scope="col">{t('Select')}</th><th scope="col">{t('Setting')}</th><th scope="col">{t('Type')}</th><th scope="col">{t('Access')}</th><th scope="col">{t('Last read')}</th></tr></thead>
        <tbody>{attributes.map(a=>{const reading=readings[a.name];return <tr key={a.name}>
          <td><input type="checkbox" aria-label={t('Select {setting}',{setting:words(a.name)})} checked={chosen.includes(a.name)} disabled={!chosen.includes(a.name)&&chosen.length>=READ_LIMIT} onChange={e=>toggle(a.name,e.currentTarget.checked)}/></td>
          <th scope="row">{words(a.name)}<small>{hex(a.id)}</small></th><td>{a.data_type}</td><td>{a.access==='read_write'?t('Read and change'):t('Read only')}</td>
          <td>{!reading?<span class="muted">{t('Not read yet')}</span>:reading.missing?<>{reading.status!==undefined?explain(reading.status):t('The device did not return this setting.')}{reading.status!==undefined&&<small>{t('Device status {status}',{status:hex(reading.status,2)})}</small>}</>:shown(reading.value)}</td>
        </tr>})}</tbody></table></div>
      <div class="actions"><button disabled={!!busy||blocked||!chosen.length} onClick={()=>void read(chosen)}>{chosen.length?tn(chosen.length,'Read {count} selected setting','Read {count} selected settings'):t('Read selected settings')}</button><button disabled={!!busy||blocked} onClick={()=>void read(null)}>{t('Read all settings')}</button></div>
      <small>{t('Select up to {limit} settings at a time.',{limit:READ_LIMIT})}</small>
      {busy==='read'&&<p role="status">{t('Reading from the device…')}</p>}
      {readOutcome&&<div role="status" class={readOutcome.status==='succeeded'?'console-outcome':'console-outcome error'} aria-label={t('Read outcome')}>
        <p>{readOutcome.status==='succeeded'?[tn(values,'Read {count} value.','Read {count} values.'),missing?tn(missing,'{count} setting is not supported by the device.','{count} settings are not supported by the device.'):''].join(' ').trim():t('{status}: {message}',{status:outcome(readOutcome.status),message:readOutcome.error?.message||t('See Operations for details.')})}</p>
        <OperationEvidence items={readOutcome.evidence||[]}/>
      </div>}
    </section>}
    {!writer&&!sender&&offersChanges&&<p role="note">{t('Changing settings and sending commands needs control permission. You can still read values.')}</p>}
    {writer&&attribute&&attribute.schema&&<form class="console-form" aria-label={t('Change a setting')} onSubmit={reviewWrite}>
      <h3>{t('Change a setting')}</h3>
      <label>{t('Setting')}<select aria-label={t('Setting')} value={attribute.name} onChange={e=>{setWriteName(e.currentTarget.value);setWriteText(null);setReview(null)}}>{writable.map(a=><option key={a.name} value={a.name}>{words(a.name)}</option>)}</select></label>
      <label>{t('New value')}<ValueInput schema={attribute.schema} label={t('New value')} value={writeValue} onChange={setWriteText}/></label>
      <small>{hint(attribute.schema)} · {attribute.data_type}</small>
      {known(attribute.name)!==undefined&&<small>{t('{name}: {value}',{name:t('Last known value'),value:shown(known(attribute.name))})}</small>}
      <button disabled={!!busy||blocked}>{t('Review change')}</button>
    </form>}
    {sender&&command&&<form class="console-form" aria-label={t('Send a command')} onSubmit={reviewCommand}>
      <h3>{t('Send a command')}</h3>
      <label>{t('Command')}<select aria-label={t('Command')} value={command.name} onChange={e=>{setCommandName(e.currentTarget.value);setCommandTexts({});setReview(null)}}>{commands.map(c=><option key={c.name} value={c.name}>{words(c.name)}</option>)}</select></label>
      {command.arguments.map(argument=><label key={argument.name}>{words(argument.name)}<ValueInput schema={argument.schema} label={words(argument.name)} value={argumentValue(argument)} onChange={value=>setCommandTexts(old=>({...old,[argument.name]:value}))}/><small>{hint(argument.schema)} · {argument.data_type}</small></label>)}
      {!command.arguments.length&&<small>{t('This command takes no values.')}</small>}
      <button disabled={!!busy||blocked}>{t('Review command')}</button>
    </form>}
    {error&&<p role="alert">{error}</p>}
    {review&&<div class="console-review" role="region" aria-label={t('Review before sending')}>
      <h3>{review.kind==='write'?t('Send this change to {name}?',{name:resource.name}):t('Send this command to {name}?',{name:resource.name})}</h3>
      <dl><dt>{t('Part of the device')}</dt><dd>{partLabel(component)}</dd>
        {review.kind==='write'
          ?<><dt>{t('Setting')}</dt><dd>{words(review.attribute.name)}</dd><dt>{t('New value')}</dt><dd>{shown(review.value)}</dd>{known(review.attribute.name)!==undefined&&<><dt>{t('Last known value')}</dt><dd>{shown(known(review.attribute.name))}</dd></>}</>
          :<><dt>{t('Command')}</dt><dd>{words(review.command.name)}</dd>{review.command.arguments.map(a=><><dt>{words(a.name)}</dt><dd>{shown(review.values[a.name])}</dd></>)}</>}
      </dl>
      <p class="warning">{t('The device may start behaving differently as soon as it receives this.')}</p>
      <div class="actions"><button class="primary" onClick={()=>void send()}>{t('Send to device')}</button><button onClick={()=>setReview(null)}>{t('Cancel')}</button></div>
    </div>}
    <div aria-live="polite">{sent&&<Outcome sent={sent} busy={!!busy} readBack={name=>void read([name])}/>}</div>
  </div>;
}
export default function DeviceConsole({resource,observations}:{resource:Json;observations:Json}){
  const parts:Json[]=resource.components.filter((c:Json)=>generic(c)),others:Json[]=resource.components.filter((c:Json)=>!generic(c));
  const [selected,setSelected]=useState('');
  const component=parts.find(c=>c.id===selected)||parts[0];
  return <div class="console-body">
    {!parts.length&&<p>{t('This device has no extra standard settings to offer here. Its features use the controls on Overview.')}</p>}
    {others.length>0&&<p>{t('Handled by their own controls on Overview, not in this console: {parts}.',{parts:others.map(partLabel).join(', ')})}</p>}
    {component&&<>
      <label class="console-part">{t('Part of the device')}<select aria-label={t('Part of the device')} value={component.id} onChange={e=>setSelected(e.currentTarget.value)}>{parts.map(c=><option key={c.id} value={c.id}>{partLabel(c)}</option>)}</select></label>
      <ClusterConsole key={component.id} component={component} resource={resource} observations={observations}/>
    </>}
  </div>;
}
