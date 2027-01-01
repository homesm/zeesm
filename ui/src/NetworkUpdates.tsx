import {useEffect,useRef,useState} from 'preact/hooks';
import {api,type Json} from './api';
import {formatDate,t,tn} from './i18n';
import {fileVersion,folderNotes,imageSize,reasonText,softwareBuild} from './firmwareText';

const terminal=(op:Json|null)=>!!op&&!['queued','running'].includes(op.status);

/** Check every device of one network against the update source; installing stays per device. */
export default function NetworkUpdates({network,canManage}:{network:Json;canManage:boolean}){
  const [check,setCheck]=useState<Json|null>(null),[busy,setBusy]=useState(false),[error,setError]=useState('');
  // Updates scheduled for this network's devices; at most one page is shown.
  const [schedules,setSchedules]=useState<Json[]>([]);
  const alive=useRef(true),controller=useRef(new AbortController()),started=useRef(false);
  // Opening the panel is the person's request to check; nothing else starts a check.
  useEffect(()=>{alive.current=true;const c=controller.current;if(!started.current){started.current=true;void run()}
    api('ota-schedules?limit=250',{signal:c.signal}).then(page=>{if(alive.current)setSchedules(page.items.filter((s:Json)=>s.network_id===network.id))}).catch(e=>{if(alive.current&&!c.signal.aborted)setError((e as Error).message)});
    return()=>{alive.current=false;c.abort()}},[]);
  async function run(){
    setBusy(true);setError('');
    const signal=controller.current.signal;
    try{
      const accepted=await api('operations',{method:'POST',signal,body:JSON.stringify({request_id:crypto.randomUUID(),admit_before:new Date(Date.now()+30000).toISOString(),target:{kind:'network',id:network.id},action:'network.ota.check',arguments:{},timeout_ms:30*60*1000})});
      while(alive.current){
        const op=await api(`operations/${accepted.operation_id}`,{signal});
        if(!alive.current)return;setCheck(op);
        if(terminal(op))break;
        await new Promise(r=>setTimeout(r,1000));
      }
    }catch(e){if(alive.current&&!signal.aborted)setError((e as Error).message)}
    finally{if(alive.current)setBusy(false)}
  }
  const result=check?.status==='succeeded'?check.result:null,progress=check?.progress;
  return <section aria-label={t('Firmware updates')}><h3>{t('Firmware updates')}</h3>
    <p>{t('Check every device on this network against the update source. Nothing is installed automatically.')}</p>
    <button disabled={!canManage||busy} onClick={()=>void run()}>{busy?t('Checking devices…'):t('Check again')}</button>
    <div aria-live="polite">
      {busy&&progress&&<p role="status">{progress.stage==='reading_versions'?t('Reading firmware versions: {done} of {total} devices',{done:progress.completed,total:progress.total}):t('Looking up the update source…')}</p>}
      {result&&<article aria-label={t('Firmware check results')}>
        <p>{tn(result.update_available,'{count} device has an update available.','{count} devices have updates available.')}</p>
        {result.updates?.length>0&&<><ul>{result.updates.map((u:Json)=><li key={u.resource_id}>{softwareBuild(u)
          ?<>{t('{device}: update available ({size}), installed version {version}',{device:u.name||u.resource_id,size:imageSize(u.size),version:softwareBuild(u)})} <span class="muted">{t('File version {from} → {to}',{from:fileVersion(u.from),to:fileVersion(u.to)})}</span></>
          :t('{device}: {from} → {to} ({size})',{device:u.name||u.resource_id,from:fileVersion(u.from),to:fileVersion(u.to),size:imageSize(u.size)})}</li>)}</ul>
          <p>{t('Open the device in Devices to review and install its update.')}</p></>}
        <p>{tn(result.up_to_date,'{count} device is up to date.','{count} devices are up to date.')}</p>
        {Object.entries(result.unknown_reasons||{}).map(([code,count])=><p key={code}>{tn(Number(count),'{count} device couldn’t be checked: {reason}','{count} devices couldn’t be checked: {reason}',{reason:reasonText({code})})}</p>)}
        {folderNotes(result.sources).map(note=><p class="muted" key={note}>{note}</p>)}
      </article>}
      {schedules.length>0&&<article aria-label={t('Scheduled updates')}>
        <p>{tn(schedules.length,'{count} device has a scheduled update.','{count} devices have scheduled updates.')}</p>
        <ul>{schedules.map(s=><li key={s.resource_id}>{t('{device}: from {start} until {end}',{device:s.name||s.resource_id,start:formatDate(s.start),end:formatDate(s.end)})}</li>)}</ul>
      </article>}
      {check&&terminal(check)&&check.status!=='succeeded'&&<p role="alert">{t('Couldn’t check: {reason}',{reason:check.error?.message||t('The check did not finish.')})}</p>}
      {error&&<p role="alert">{error}</p>}
    </div>
  </section>;
}
