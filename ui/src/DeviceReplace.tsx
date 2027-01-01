import {useEffect,useRef,useState} from 'preact/hooks';
import {api,command,type Json} from './api';
import {ConfirmDialog} from './ConfirmDialog';
import {t} from './i18n';
import {statusLabel} from './labels';

// A replacement is reviewed, then confirmed in the standard dialog. The gateway then runs every
// step itself; this view only reads the operation's per-step outcomes.
export type Started={operation_id:string;old:string;oldName:string;newId:string;newName:string;removed:boolean;view:Json};

const admit=(id:string,revision:string,newId:string)=>command({kind:'resource',id},'device.replace',{resource_id:newId},revision,600000);
const exposureLabel=(value:string)=>({none:t('None'),mqtt:t('MQTT discovery'),zha:t('ZHA remote gateway')} as Record<string,string>)[value]??value;
function endpointLabel(value:Json){
  if(value.kind==='network')return t('Coordinator: {name}',{name:value.name||value.id});
  if(value.kind==='group')return t('Group: {name}',{name:value.name||value.id});
  return value.name||value.id;
}
const linkLabel=(binding:Json)=>`${endpointLabel(binding.source)} → ${endpointLabel(binding.destination)}`;

function Records({view}:{view:Json}){
  const {groups,bindings,scenes}=view.records;
  if(!groups.length&&!bindings.length&&!scenes.length)return <p>{t('This device is not in any groups, links or scenes.')}</p>;
  return <>
    {groups.length>0&&<><h4>{t('Groups')}</h4><ul>{groups.map((g:Json)=><li key={g.id}>{g.name}</li>)}</ul></>}
    {bindings.length>0&&<><h4>{t('Links')}</h4><ul>{bindings.map((b:Json)=><li key={b.id}>{linkLabel(b)}</li>)}</ul></>}
    {scenes.length>0&&<><h4>{t('Scenes')}</h4><ul>{scenes.map((s:Json)=><li key={s.id}>{s.name}</li>)}</ul></>}
  </>;
}

export default function DeviceReplace({resource,removed,canManage,onStarted,onCancel}:{resource:Json;removed:boolean;canManage:boolean;onStarted:(started:Started)=>void;onCancel:()=>void}){
  const [view,setView]=useState<Json|null>(null),[choice,setChoice]=useState(''),[reviewing,setReviewing]=useState(false),[asking,setAsking]=useState(false),[busy,setBusy]=useState(false),[error,setError]=useState('');
  const alive=useRef(true);
  useEffect(()=>{alive.current=true;void load();return()=>{alive.current=false}},[resource.id]);
  async function load(){
    setBusy(true);setError('');
    try{const value=await api(`resources/${resource.id}/replacements`);if(!alive.current)return;setView(value);setReviewing(false);setChoice(value.journal?.replacement_id||(value.candidates.length===1?value.candidates[0].id:''))}
    catch(e){if(alive.current)setError((e as Error).message)}finally{if(alive.current)setBusy(false)}
  }
  const candidate=view?.candidates.find((c:Json)=>c.id===choice);
  async function start(){
    setAsking(false);
    if(!view||!candidate)return;
    setBusy(true);setError('');
    try{
      const receipt=await admit(resource.id,view.revision,candidate.id);
      if(!alive.current)return;
      onStarted({operation_id:receipt.operation_id,old:resource.id,oldName:view.settings.name,newId:candidate.id,newName:candidate.name,removed,view});
    }catch(e){if(alive.current)setError((e as Error).message)}finally{if(alive.current)setBusy(false)}
  }
  if(!view)return <div class="device-replace">{busy&&<p>{t('Looking for matching devices…')}</p>}{error&&<p role="alert">{error}</p>}<div class="actions">{error&&<button onClick={()=>void load()}>{t('Search again')}</button>}<button onClick={onCancel}>{t('Cancel')}</button></div></div>;
  const unfinished=view.journal&&view.candidates.find((c:Json)=>c.id===view.journal.replacement_id);
  if(!reviewing)return <div class="device-replace" role="group" aria-label={t('Choose the new device')}>
    <h3>{t('Choose the new device')}</h3>
    {unfinished&&<p class="notice">{t('A replacement with {name} did not finish. Continue to finish it; steps already done are kept.',{name:unfinished.name})}</p>}
    {view.candidates.length?<ul role="list" class="found-list replace-candidates">{view.candidates.map((c:Json)=><li key={c.id} class={choice===c.id?'picked':''}><label class="check"><input type="radio" name={`replace-${resource.id}`} checked={choice===c.id} onChange={()=>setChoice(c.id)}/><span class="replace-choice"><strong>{c.name}</strong><span>{c.same_network?t('{model} · {state}',{model:c.model,state:statusLabel(c.availability)}):t('{model} · on {network}',{model:c.model,network:c.network_name||c.network_id})}</span><span class="muted">{c.ieee}</span></span></label></li>)}</ul>
      :<p>{t('No matching device found. Pair a new device of the same model, then search again.')}</p>}
    <p class="field-help">{t('Only devices of the same manufacturer and model with the same features are offered.')}</p>
    <div class="actions"><button class="primary" disabled={!candidate||busy||!canManage} onClick={()=>setReviewing(true)}>{t('Review replacement')}</button><button disabled={busy} onClick={()=>void load()}>{t('Search again')}</button><button disabled={busy} onClick={onCancel}>{t('Cancel')}</button></div>
    {error&&<p role="alert">{error}</p>}
  </div>;
  const settings=view.settings;
  return <div class="device-replace confirmation" role="region" aria-label={t('Review the replacement')}>
    <h3>{t('Review the replacement')}</h3>
    <ul class="replace-review">
      <li>{t('{device} will be named “{name}”.',{device:candidate.name,name:settings.name})}</li>
      <li>{removed?t('The removed record will be listed as “{name}”.',{name:settings.replaced_name}):t('This device will be renamed “{name}” and moved to Removed devices.',{name:settings.replaced_name})}</li>
      <li>{t('Home Assistant setting: {setting}',{setting:exposureLabel(settings.ha_exposure)})}</li>
    </ul>
    {candidate.same_network?<>
      <p>{t('{device} takes over these:',{device:candidate.name})}</p>
      <Records view={view}/>
      {removed&&<p class="field-help">{t('Scenes run by the gateway lost this device when it was removed, so they are not restored.')}</p>}
    </>:<>
      <p>{t('{device} is on another network ({network}), so only the name and settings move. These stay on {old_network} without this device:',{device:candidate.name,network:candidate.network_name||candidate.network_id,old_network:view.network_name||view.network_id})}</p>
      <Records view={view}/>
    </>}
    {view.records.too_many&&<p role="alert">{t('This device is in more than 64 groups, links and scenes. Remove some of them first.')}</p>}
    <div class="actions"><button class="primary" disabled={busy||!canManage||view.records.too_many} onClick={()=>setAsking(true)}>{t('Replace device')}</button><button disabled={busy} onClick={()=>setReviewing(false)}>{t('Back to the list')}</button></div>
    {asking&&<ConfirmDialog title={t('Replace {old} with {device}?',{old:settings.name,device:candidate.name})} description={removed?t('{device} takes over as reviewed. This cannot be undone.',{device:candidate.name}):t('{device} takes over as reviewed, and {old} is renamed and moved to Removed devices. This cannot be undone.',{device:candidate.name,old:settings.name})} confirmLabel={t('Replace device')} onConfirm={()=>void start()} onCancel={()=>setAsking(false)}/>}
    {busy&&<p role="status">{t('Starting the replacement…')}</p>}
    {error&&<p role="alert">{error}</p>}
  </div>;
}

const statusText=(status:string)=>({done:t('Done'),running:t('In progress'),failed:t('Did not finish'),unknown:t('Not confirmed'),skipped:t('Not needed'),left_for_cleanup:t('Left as it is')} as Record<string,string>)[status]??status;

export function ReplaceProgress({started,operations,onClose,onStarted}:{started:Started;operations:Json[];onClose:()=>void;onStarted:(started:Started)=>void}){
  const [fetched,setFetched]=useState<Json|null>(null),[asking,setAsking]=useState(false),[busy,setBusy]=useState(false),[error,setError]=useState('');
  const alive=useRef(true);
  // One read covers an outcome published before this view subscribed; later changes arrive on the event stream.
  useEffect(()=>{alive.current=true;setFetched(null);api(`operations/${started.operation_id}`).then(op=>{if(alive.current)setFetched(op)}).catch(()=>{});return()=>{alive.current=false}},[started.operation_id]);
  const live=operations.find(o=>o.operation_id===started.operation_id);
  const op=live&&(!fetched||live.updated_at>=fetched.updated_at)?live:fetched;
  const outcome:string=op?.status||'running',terminal=!['queued','running'].includes(outcome);
  const names:Record<string,string>={[started.old]:started.oldName,[started.newId]:started.newName};
  for(const b of started.view.records.bindings)for(const end of [b.source,b.destination])if(end.device_id&&end.name)names[end.device_id]??=end.name;
  const groups=new Map<string,string>(started.view.records.groups.map((g:Json)=>[g.id,g.name]));
  const links=new Map<string,string>(started.view.records.bindings.map((b:Json)=>[b.id,linkLabel(b)]));
  const scenes=new Map<string,string>(started.view.records.scenes.map((s:Json)=>[s.id,s.name]));
  function label(item:Json){
    switch(item.kind){
      case 'settings':return t('Name and settings');
      case 'group':return t('Join group {name}',{name:groups.get(item.id)||item.id});
      case 'group_cleanup':return t('Take the old device out of group {name}',{name:groups.get(item.id)||item.id});
      case 'binding':return t('Link {link}',{link:links.get(item.id)||item.id});
      case 'binding_cleanup':return t('Remove the old link {link}',{link:links.get(item.id)||item.id});
      case 'scene':return t('Scene {name}',{name:scenes.get(item.id)||item.id});
      case 'removal':return t('Move the old device to Removed devices');
      default:return item.item;
    }
  }
  // A step still marked running in a finished operation has no known outcome.
  const status=(item:Json)=>terminal&&item.status==='running'?'unknown':item.status;
  function hint(item:Json){
    const value=status(item),device=names[item.device_id]||t('the other device');
    if(item.kind==='settings'&&item.reason==='configuration_permission_required')return t('The Home Assistant setting did not move: changing it needs configuration permission.');
    if(value==='left_for_cleanup')return item.kind==='group_cleanup'?t('The old device did not answer, so it may still react to this group. Nothing else depends on it.'):t('The old link could not be removed, so it is listed under Bindings as orphaned. You can remove it there later.');
    if(!['failed','unknown'].includes(value))return '';
    if(item.reason==='group_full')return t('This group already has 32 devices. Take one out, then try again.');
    if(item.kind==='removal')return t('The old device could not be moved to Removed devices. Try again.');
    if(item.kind==='scene')return t('The scene values could not be stored on {device}. Try again, or store the scene again from Scenes.',{device});
    return item.wake?t('Press a button on {device} so it can be updated, then try again.',{device}):t('Check that {device} is powered and in range, then try again.',{device});
  }
  async function retry(){
    setAsking(false);setBusy(true);setError('');
    try{
      const view=await api(`resources/${started.old}/replacements`);
      const receipt=await admit(started.old,view.revision,started.newId);
      if(!alive.current)return;
      onStarted({...started,operation_id:receipt.operation_id,view});
    }catch(e){if(alive.current)setError((e as Error).message)}finally{if(alive.current)setBusy(false)}
  }
  const items:Json[]=op?.outcomes||[];
  return <section class="panel replace-progress" aria-label={t('Device replacement')}>
    <h2>{!terminal?t('Replacing {old} with {device}',{old:started.oldName,device:started.newName}):outcome==='succeeded'?t('Replacement finished'):t('Replacement needs attention')}</h2>
    {!terminal&&<p role="status">{t('The gateway is updating the devices. This can take a few minutes; you can keep using zeesm.')}{op?.progress&&<> <progress aria-label={t('Replacement progress')} value={op.progress.completed} max={op.progress.total}/></>}</p>}
    <ul role="list" class="replace-steps">{items.map(item=><li key={item.item} data-status={status(item)}><span>{label(item)}</span><span class="badge">{statusText(status(item))}</span>{hint(item)&&<p class="field-help">{hint(item)}</p>}</li>)}</ul>
    {terminal&&outcome==='succeeded'&&<p role="status">{started.removed?t('{device} has taken over from the removed {old}.',{device:started.newName,old:started.oldName}):t('{device} has taken over from {old}. The old device is listed under Removed devices.',{device:started.newName,old:started.oldName})}</p>}
    {terminal&&outcome==='succeeded'&&op?.result?.left_behind&&<><p>{t('These stay on {network} without the old device:',{network:started.view.network_name||started.view.network_id})}</p><Records view={started.view}/></>}
    {terminal&&outcome!=='succeeded'&&<p class="error" role="alert">{t('Some steps did not finish. Finished steps are kept and the old device was not removed.')}</p>}
    <div class="actions">{terminal&&outcome!=='succeeded'&&<button class="primary" disabled={busy} onClick={()=>setAsking(true)}>{t('Try again')}</button>}<button disabled={busy} onClick={onClose}>{t('Close')}</button></div>
    {asking&&<ConfirmDialog title={t('Try the replacement again?')} description={t('The gateway repeats only the steps that did not finish; finished steps are kept.')} confirmLabel={t('Try again')} onConfirm={()=>void retry()} onCancel={()=>setAsking(false)}/>}
    {error&&<p role="alert">{error}</p>}
  </section>;
}
