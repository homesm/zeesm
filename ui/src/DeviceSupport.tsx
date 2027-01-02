import {useEffect,useRef,useState} from 'preact/hooks';
import {api,command,type Json} from './api';
import {ConfirmDialog} from './ConfirmDialog';
import {t,tn,formatNumber} from './i18n';
import {deviceTables,modelProfile} from './supportState';

// Adding support for a device: record what it does while the user performs suggested steps,
// download the support file, and turn the recording into a local profile that applies at once.
// It follows the recording only while it runs, at most until it ends; nothing polls otherwise.
type Recording={state:string;ends_at?:string;started_at?:string;steps:Json[];records:Json[];discovery:Json[];next:number|null;more:boolean;usage?:{records:number;bytes:number};limits?:{records:number;bytes:number}};
type Validation={valid:boolean;errors:{message:string;path?:string|null}[];profile:Json|null;devices:{resource_id:string;name:string;effect:string}[]};
const RECORDS=1024; // the gateway keeps at most this many records.
const POLL_MS=2000;
const hex=(value:number,digits=4)=>`0x${Number(value).toString(16).padStart(digits,'0')}`;
const durations=[5,10,20,30];
// Suggestions chosen from what the device's interview lists.
function suggestions(endpoints:Json[]):{key:string;label:string}[]{
  const inputs=new Set(endpoints.flatMap(e=>e.input_clusters||[])),outputs=new Set(endpoints.flatMap(e=>e.output_clusters||[]));
  const out:{key:string;label:string}[]=[];
  if([6,8,0x0300,5].some(c=>outputs.has(c))){
    out.push({key:'press_once',label:t('Press a button once')},{key:'press_twice',label:t('Press it twice quickly')},{key:'hold',label:t('Hold it, then release')});
  }
  if([0x0500,0x0406,0x0402,0x0405,0x0400].some(c=>inputs.has(c)))out.push({key:'trigger_sensor',label:t('Trigger the sensor: open the contact, move in front of it or change what it measures')});
  if(inputs.has(6))out.push({key:'switch_locally',label:t('Switch it with its own button')});
  if(inputs.has(0xef00)||[...inputs].some(c=>c>=0xfc00))out.push({key:'change_setting',label:t('Change one setting on the device itself, then note which one')});
  out.push({key:'wait_report',label:t('Wait for a regular report (about a minute)')});
  return out;
}
function recordText(record:Json):string{
  switch(record.kind){
    case 'reading':{
      const what=record.cluster===0xef00?t('datapoint {dp}',{dp:record.attribute}):t('attribute {attribute} of cluster {cluster}',{attribute:hex(record.attribute),cluster:hex(record.cluster)});
      const meaning=record.redacted?t('withheld'):record.interpreted?.length?t('understood as {properties}',{properties:record.interpreted.join(', ')}):t('not understood yet');
      return t('Reading: {what} = {value} — {meaning}',{what,value:record.redacted?'…':JSON.stringify(record.value),meaning});
    }
    case 'command':return t('Command {command} on cluster {cluster} — {meaning}',{command:hex(record.command,2),cluster:hex(record.cluster),meaning:record.interpreted?t('became {event}',{event:record.interpreted}):t('not understood yet')});
    case 'frame':{
      const values={cluster:hex(record.cluster),length:record.length,bytes:record.redacted?t('(withheld)'):record.payload_hex};
      return record.direction==='in'?t('Received frame on cluster {cluster}: {length} bytes {bytes}',values):t('Sent frame on cluster {cluster}: {length} bytes {bytes}',values);
    }
    case 'operation':return t('Gateway action {action}: {status}',{action:record.action,status:record.status});
    default:return String(record.kind);
  }
}
async function follow(id:string,timeout:number):Promise<Json>{
  const deadline=Date.now()+timeout+5000;
  while(Date.now()<deadline){
    const operation=await api(`operations/${id}`);
    if(!['queued','running'].includes(operation.status))return operation;
    await new Promise(resolve=>setTimeout(resolve,500));
  }
  throw Error(t('The operation is still pending. Check Operations for its final outcome.'));
}
export default function DeviceSupport({resource,scopes}:{resource:Json;scopes:string[]}){
  const canRecord=scopes.includes('diagnostics'),canDiscover=canRecord&&scopes.includes('control'),canInstall=scopes.includes('profiles.manage');
  const [recording,setRecording]=useState<Recording|null>(null),[endpoints,setEndpoints]=useState<Json[]>([]),[error,setError]=useState(''),[busy,setBusy]=useState('');
  const [minutes,setMinutes]=useState(10),[custom,setCustom]=useState(''),[note,setNote]=useState('');
  const [draft,setDraft]=useState<string|null>(null),[notes,setNotes]=useState<string[]>([]),[validation,setValidation]=useState<Validation|null>(null),[confirming,setConfirming]=useState(false),[installed,setInstalled]=useState('');
  const alive=useRef(true),records=useRef<Json[]>([]),cursor=useRef<number|null>(null);
  const target={kind:'resource',id:resource.id};
  // Read the recording from the start, or the records after the last one held; a page holds
  // at most 256 records, so a full recording takes at most four more requests.
  async function load(after:number|null){
    let page:Recording=await api(`resources/${resource.id}/support${after!==null?`?after=${after}`:''}`);
    const held=after===null?[]:records.current,known=new Set(held.map(r=>r.seq));
    const fresh=[...page.records];
    for(let pages=0;page.more&&page.next!==null&&pages<RECORDS/256;pages++){
      page=await api(`resources/${resource.id}/support?after=${page.next}`);
      fresh.push(...page.records);
    }
    if(!alive.current)return page;
    records.current=[...held,...fresh.filter(r=>!known.has(r.seq))].slice(-RECORDS);
    cursor.current=page.next??cursor.current;
    setRecording({...page,records:records.current});
    return page;
  }
  useEffect(()=>{
    alive.current=true;
    if(canRecord){
      load(null).catch(e=>setError((e as Error).message));
      api(`resources/${resource.id}/interview`).then(i=>{if(alive.current)setEndpoints(i.endpoints||[])}).catch(()=>{});
    }
    return()=>{alive.current=false};
  },[resource.id]);
  // Follow a running recording until it ends; the gateway ends it at ends_at at the latest.
  useEffect(()=>{
    if(recording?.state!=='recording')return;
    const until=Date.parse(recording.ends_at||'')+15000;
    const timer=setInterval(()=>{
      if(Date.now()>until){clearInterval(timer);load(null).catch(e=>setError((e as Error).message));return}
      load(cursor.current).then(page=>{if(page.state!=='recording')clearInterval(timer)}).catch(e=>{clearInterval(timer);setError((e as Error).message)});
    },POLL_MS);
    return()=>clearInterval(timer);
  },[recording?.state,recording?.started_at]);
  async function act(label:string,action:string,args:Json,timeout=30000){
    setBusy(label);setError('');
    try{
      const accepted=await command(target,action,args,undefined,timeout);
      const operation=['queued','running'].includes(accepted.status)?await follow(accepted.operation_id,timeout):accepted;
      if(operation.status!=='succeeded')throw Error(operation.error?.message||t('The action ended as {status}.',{status:operation.status}));
      await load(null);
      return operation;
    }catch(e){if(alive.current)setError((e as Error).message);return null}
    finally{if(alive.current)setBusy('')}
  }
  async function createDraft(){
    setBusy('draft');setError('');setValidation(null);setInstalled('');
    try{const value=await api(`resources/${resource.id}/support/draft`);setDraft(value.source);setNotes(value.notes||[])}
    catch(e){setError((e as Error).message)}finally{setBusy('')}
  }
  async function check(){
    if(draft===null)return;
    setBusy('check');setError('');
    try{setValidation(await api('local-profiles/validate',{method:'POST',body:JSON.stringify({source:draft})}))}
    catch(e){setError((e as Error).message)}finally{setBusy('')}
  }
  async function install(){
    setConfirming(false);
    if(draft===null||!validation?.valid)return;
    setBusy('install');setError('');
    try{
      const local=await api('local-profiles');
      const accepted=await command({kind:'service',id:'daemon'},'profile.local.install',{source:draft},local.revision);
      if(accepted.status!=='succeeded')throw Error(accepted.error?.message||t('The profile was not installed.'));
      const id=validation.profile?.id;
      // A catalog profile keeps this device; the local profile applies only when assigned.
      if(validation.devices.find(d=>d.resource_id===resource.id)?.effect==='assignable'){
        const current=await api(`resources/${resource.id}`);
        await command(target,'profile.assign',{profile_id:id},current.revision);
      }
      setInstalled(t('Profile {id} is installed and in use for this device.',{id}));
    }catch(e){setError((e as Error).message)}finally{setBusy('')}
  }
  const state=recording?.state||'none',active=state==='recording';
  const steps=recording?.steps||[];
  const own=validation?.devices.find(d=>d.resource_id===resource.id);
  const profile=String(resource.profile_id||'');
  const interpretation=profile.startsWith('local.')?t('This device uses a local profile installed on this gateway ({profile}).',{profile})
    :deviceTables(resource)?t('The gateway’s device tables describe this device in part. Record it if some of its functions are missing.')
    :!modelProfile(profile)?t('No profile describes this device. Its standard functions work through generic controls; what the device does beyond them is not understood yet.')
    :t('This device is interpreted by profile {profile}. Record it if some of its functions are missing.',{profile});
  const grouped=[{index:null as number|null,key:t('Before any step')},...steps.map((s:Json)=>({index:s.index as number|null,key:s.note?`${s.key} — ${s.note}`:s.key}))];
  return <div class="device-support">
    <p>{interpretation}</p>
    {!canRecord&&<p class="muted">{t('Recording a device needs diagnostics permission.')}</p>}
    {error&&<p role="alert">{error}</p>}
    {canRecord&&<section aria-label={t('Recording')}><h3>{t('1. Record what the device does')}</h3>
      {!active&&<div class="actions"><label>{t('Duration')}<select value={minutes} onChange={e=>setMinutes(Number(e.currentTarget.value))}>{durations.map(m=><option value={m}>{tn(m,'{count} minute','{count} minutes')}</option>)}</select></label>
        <button class="primary" disabled={!!busy} onClick={()=>{records.current=[];void act('start','device.support.start',{duration_s:minutes*60})}}>{busy==='start'?t('Starting…'):state==='none'?t('Start recording'):t('Start a new recording')}</button></div>}
      {active&&<>
        <p role="status">{t('Recording until {time}. Perform each step below, one at a time, and mark it before you start it.',{time:new Date(recording!.ends_at!).toLocaleTimeString()})}</p>
        <div class="actions support-steps" role="group" aria-label={t('Suggested steps')}>{suggestions(endpoints).map(s=><button key={s.key} disabled={!!busy||steps.length>=32} onClick={()=>void act('step','device.support.step',{key:s.key})}>{s.label}</button>)}</div>
        <form class="actions" onSubmit={e=>{e.preventDefault();if(custom.trim())void act('step','device.support.step',{key:'custom',note:custom.trim().slice(0,256)}).then(()=>setCustom(''))}}>
          <label>{t('Your own step')}<input type="text" maxLength={256} value={custom} placeholder={t('For example: turned the dial to 25 °C')} onInput={e=>setCustom(e.currentTarget.value)}/></label>
          <button disabled={!!busy||!custom.trim()}>{t('Mark step')}</button></form>
        <div class="actions">
          <button disabled={!!busy||!canDiscover} title={canDiscover?undefined:t('Discovery needs control permission.')} onClick={()=>void act('discover','device.support.discover',{},120000)}>{busy==='discover'?t('Asking the device…'):t('Ask the device what it supports')}</button>
          <button disabled={!!busy} onClick={()=>void act('stop','device.support.stop',{})}>{t('Stop recording')}</button></div>
        <p class="muted">{t('A device on batteries answers only while awake: press its button just before asking it.')}</p>
      </>}
      {recording&&state!=='none'&&<>
        {state==='full'&&<p role="status">{t('The recording is full and has stopped. Download it, or start a new one with fewer steps.')}</p>}
        {state==='stopped'&&<p role="status">{t('The recording has ended.')}</p>}
        <p class="muted">{t('{records} of {limit} records kept.',{records:formatNumber(recording.usage?.records??0),limit:formatNumber(recording.limits?.records??RECORDS)})}</p>
        {recording.discovery.length>0&&<details><summary>{tn(recording.discovery.length,'Discovery: {count} cluster','Discovery: {count} clusters')}</summary><ul class="support-records">{recording.discovery.map((d:Json)=><li key={`${d.endpoint}:${d.cluster}`}>{t('Cluster {cluster} on endpoint {endpoint}: {status}, {attributes} attributes',{cluster:hex(d.cluster),endpoint:d.endpoint,status:d.status,attributes:(d.attributes||[]).length})}</li>)}</ul></details>}
        <div class="support-records" aria-label={t('Recorded traffic')}>{grouped.map(group=>{
          const items=recording.records.filter((r:Json)=>r.step===group.index);
          if(!items.length&&group.index===null)return null;
          return <details key={String(group.index)} open={group.index===steps.length-1||(group.index===null&&!steps.length)}><summary>{group.key} · {tn(items.length,'{count} record','{count} records')}</summary>
            <ol>{items.map((r:Json)=><li key={r.seq} class={(r.kind==='reading'||r.kind==='command')&&!r.redacted&&!(r.kind==='reading'?r.interpreted?.length:r.interpreted)?'unknown':''}><span class="muted">{formatNumber(r.at_ms/1000,{maximumFractionDigits:1})} s</span> {recordText(r)}</li>)}</ol></details>;
        })}</div>
        {!active&&<button disabled={!!busy} onClick={()=>void act('clear','device.support.clear',{})}>{t('Discard recording')}</button>}
      </>}
    </section>}
    {canRecord&&<section aria-label={t('Support file')}><h3>{t('2. Share the support file')}</h3>
      <p>{t('The file holds the device description, the recording and a draft profile. It leaves out network keys, addresses and lock codes, so you can attach it to a support request.')}</p>
      <div class="actions"><a class="download-link" href={`/api/v1/resources/${resource.id}/support/bundle`} download>{t('Download support file')}</a>
        <button disabled aria-describedby="support-send-note">{t('Send to the zeesm project')}</button></div>
      <p id="support-send-note" class="muted">{t('Sending directly is not available yet. Download the file and attach it instead.')}</p>
    </section>}
    {canRecord&&<section aria-label={t('Profile')}><h3>{t('3. Make it work with a local profile')}</h3>
      <p>{t('A draft profile keeps what already works and adds every value the device reported that was not understood. Rename the placeholders after the steps that changed them.')}</p>
      <button disabled={!!busy} onClick={()=>void createDraft()}>{busy==='draft'?t('Creating…'):draft===null?t('Create a profile from this recording'):t('Create the draft again')}</button>
      {draft!==null&&<>
        {notes.length>0&&<ul class="support-notes">{notes.map(n=><li>{n}</li>)}</ul>}
        <label class="profile-source">{t('Profile source (TOML)')}<textarea rows={18} spellcheck={false} maxLength={65536} value={draft} onInput={e=>{setDraft(e.currentTarget.value);setValidation(null)}}/></label>
        <div class="actions"><button disabled={!!busy} onClick={()=>void check()}>{busy==='check'?t('Checking…'):t('Check profile')}</button>
          <button class="primary" disabled={!!busy||!canInstall||!validation?.valid||!own} title={canInstall?undefined:t('Installing profiles needs profile management permission.')} onClick={()=>setConfirming(true)}>{busy==='install'?t('Installing…'):t('Install and use for this device')}</button></div>
        {validation&&(validation.valid
          ?<div role="status"><p>{t('The profile is valid.')}</p>{validation.devices.length>0?<ul>{validation.devices.map(d=><li key={d.resource_id}>{d.name}: {d.effect==='automatic'?t('used automatically'):d.effect==='assigned'?t('already assigned'):t('can be assigned (a catalog profile matches it)')}</li>)}</ul>:<p>{t('It applies to no device on this gateway yet.')}</p>}
            {!own&&<p role="alert">{t('This profile does not apply to this device. Check its manufacturer and model.')}</p>}</div>
          :<ul role="alert">{validation.errors.map(e=><li>{e.message}</li>)}</ul>)}
        {installed&&<p role="status">{installed}</p>}
      </>}
    </section>}
    {confirming&&<ConfirmDialog title={t('Install this profile?')} description={t('The gateway interprets {name} with this profile from now on, on every interface. Values it reported before are cleared until it reports again. You can remove the profile under Supported devices → Profiles.',{name:resource.name})}
      confirmLabel={t('Install and use')} onConfirm={()=>void install()} onCancel={()=>setConfirming(false)}/>}
  </div>;
}
