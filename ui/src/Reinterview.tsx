import {useEffect,useRef,useState} from 'preact/hooks';
import {t} from './i18n';

type Progress={stage:string;completed:number;total:number};
const stageLabel=(stage:string)=>({queued:t('Waiting for the radio'),node_descriptor:t('Reading the Zigbee version'),active_endpoints:t('Reading active endpoints'),simple_descriptors:t('Reading endpoint descriptions'),basic_identity:t('Reading manufacturer, model and firmware'),capability_attributes:t('Reading device capabilities'),complete:t('Device interview completed'),not_applied:t('Device definition was not changed')} as Record<string,string>)[stage];
// Failures where the device most likely slept through the interview.
const unanswered=['coordinator_error','device_not_ready','delivery_uncertain','deadline_elapsed'];

type Removed={kind:string;name?:string|null;source?:string|null;destination?:{kind:string;name?:string|null}};
const quoted=(name?:string|null)=>name?`“${name}”`:t('(unnamed)');
/** A record an interview removed because the part it used no longer exists. */
export function removedLabel(item:Removed){
  if(item.kind==='group')return t('group {name}',{name:quoted(item.name)});
  if(item.kind==='scene')return t('scene {name}',{name:quoted(item.name)});
  const to=item.destination?.kind==='coordinator'?t('the coordinator'):item.destination?.kind==='group'?t('group {name}',{name:quoted(item.destination.name)}):quoted(item.destination?.name);
  return t('binding from {source} to {destination}',{source:quoted(item.source),destination:to});
}
export const removedSummary=(items:Removed[])=>t('Removed because they used parts this device no longer has: {items}.',{items:items.map(removedLabel).join('; ')});

/** Plain explanation for a device whose interview did not finish, or '' when it did. */
export function interviewNotice(status:string){
  return status==='failed'?t('The device joined, but its interview did not finish, so it cannot be controlled yet. Re-interview it.')
    :status==='incomplete'?t('The interview did not read the manufacturer and model, so the device may be unidentified or missing features. Re-interview it.'):'';
}

export function Reinterview({resource,revision,api,onComplete,onStart,enabled,compact=false}:{resource:string;revision:string;api:(path:string,options?:RequestInit)=>Promise<any>;onComplete:()=>Promise<void>;onStart?:()=>void;enabled:boolean;compact?:boolean}) {
  const [busy,setBusy]=useState(false),[choosing,setChoosing]=useState(false),[progress,setProgress]=useState<Progress|null>(null),[error,setError]=useState(''),[result,setResult]=useState('');
  const alive=useRef(true),controller=useRef<AbortController|null>(null);
  useEffect(()=>{alive.current=true;return()=>{alive.current=false;controller.current?.abort()}},[]);
  async function run(keep:boolean){
    onStart?.();setChoosing(false);setBusy(true);setError('');setResult('');setProgress({stage:'queued',completed:0,total:1});
    const abort=new AbortController();controller.current=abort;
    try{
      const accepted=await api('operations',{method:'POST',signal:abort.signal,body:JSON.stringify({request_id:crypto.randomUUID(),admit_before:new Date(Date.now()+30000).toISOString(),target:{kind:'resource',id:resource},action:'device.interview',arguments:{keep},expected_revision:revision,timeout_ms:120000})});
      const deadline=Date.now()+125000;
      while(alive.current&&Date.now()<deadline){
        const operation=await api(`operations/${accepted.operation_id}`,{signal:abort.signal});
        if(!alive.current)return;
        if(operation.progress)setProgress(operation.progress);
        if(!['queued','running'].includes(operation.status)){
          if(operation.status!=='succeeded'){
            const detail=operation.error?.message||t('Interview {status}. Check Operations for details.',{status:operation.status});
            throw Error(operation.status==='expired'||unanswered.includes(operation.error?.code)?t('The device did not answer the interview. If it runs on batteries, press its button and try again. Details: {detail}',{detail}):detail);
          }
          const found=operation.result?.descriptor,removed:Removed[]=operation.result?.removed||[];
          const finished=found?.model?t('Interview finished. Identified as {manufacturer} {model}.',{manufacturer:found.manufacturer,model:found.model}):t('Interview finished.');
          // The device page lists removed records in its interview section; a card shows them here.
          setResult(removed.length&&compact?`${finished} ${removedSummary(removed)}`:finished);
          await onComplete();return;
        }
        await new Promise(resolve=>setTimeout(resolve,300));
      }
      if(alive.current)throw Error(t('The interview is still pending. Check Operations for its final outcome.'));
    }catch(e){if(alive.current)setError((e as Error).message)}
    finally{if(alive.current)setBusy(false)}
  }
  const status=<div aria-live="polite">{busy&&compact&&<p>{t('If it runs on batteries, press its button now and every few seconds.')}</p>}{busy&&progress&&<p role="status">{stageLabel(progress.stage)||t('Reading device information')} <progress aria-label={t('Device interview progress')} value={progress.completed} max={progress.total}/></p>}{!busy&&result&&!error&&<p role="status">{result}</p>}{error&&<p role="alert">{error}</p>}</div>;
  const button=choosing?<div class="actions" role="group" aria-label={t('Re-interview choice')}><button onClick={()=>void run(true)}>{t('Keep name, groups and settings')}</button><button onClick={()=>void run(false)}>{t('Start from scratch')}</button><button onClick={()=>setChoosing(false)}>{t('Cancel')}</button></div>
    :<button disabled={busy||!enabled} onClick={()=>{setError('');setResult('');setChoosing(true)}}>{busy?t('Interview in progress…'):t('Re-interview')}</button>;
  if(compact)return <div class="interview-retry compact">{enabled&&button}{status}</div>;
  return <div class="interview-retry"><p>{t('Reads the device again and sets it up as when it was first added. Choose whether to keep its name, groups and settings or start from scratch. Battery devices sleep: press the device button just before starting and again every few seconds until the interview finishes.')}</p>{button}{!enabled&&<p>{t('Network management permission is required.')}</p>}{status}</div>
}
