import {useEffect,useRef,useState} from 'preact/hooks';
import {api,ApiError,collection,type Json} from './api';
import {sha256Digest} from './plainHttp';
import {formatDate,t,tn} from './i18n';
import {fileVersion as hex,folderNotes,imageSize,localInput,nightWindow,reasonText,releaseNotes,softwareBuild} from './firmwareText';

const stages=():Record<string,string>=>({downloading_image:t('Downloading the update'),validating_image:t('Checking the image file'),waiting_for_device:t('Waiting for the device to request the image'),transferring:t('Sending the image'),confirming_version:t('Waiting for the device to restart with the new version'),complete:t('Firmware updated'),not_applied:t('Firmware not updated')});
const terminal=(op:Json|null)=>!!op&&!['queued','running'].includes(op.status);
const envelope=(body:Json)=>JSON.stringify({request_id:crypto.randomUUID(),admit_before:new Date(Date.now()+30000).toISOString(),...body});

export function FirmwareUpdate({resource,revision,canManage}:{resource:string;revision:string;canManage:boolean}){
  const [file,setFile]=useState<File|null>(null),[downgrade,setDowngrade]=useState(false);
  const [operation,setOperation]=useState<Json|null>(null),[check,setCheck]=useState<Json|null>(null);
  const [busy,setBusy]=useState(false),[cancelling,setCancelling]=useState(false),[error,setError]=useState('');
  // The device's scheduled update, if any, and the window being chosen for a new one.
  const [schedule,setSchedule]=useState<Json|null>(null),[planning,setPlanning]=useState(false),[from,setFrom]=useState(''),[until,setUntil]=useState('');
  const alive=useRef(true),controller=useRef(new AbortController());
  useEffect(()=>{alive.current=true;const c=controller.current;
    // Show an update or a check that is still running after navigating away and back.
    collection('operations',c.signal).then(items=>{if(!alive.current)return;
      const latest=items.find(o=>o.action==='device.ota.update'&&o.target.id===resource);if(latest){setOperation(latest);if(!terminal(latest))void follow(latest.operation_id,setOperation)}
      const checked=items.find(o=>o.action==='device.ota.check'&&o.target.id===resource);if(checked){setCheck(checked);if(!terminal(checked))void follow(checked.operation_id,setCheck)}}).catch(()=>{});
    // No schedule is an empty answer, not an error.
    api(`ota-schedules/${resource}`,{signal:c.signal}).then(s=>{if(alive.current)setSchedule(s)}).catch(e=>{if(!alive.current||c.signal.aborted)return;if(e instanceof ApiError&&e.status===404)setSchedule(null);else setError((e as Error).message)});
    return()=>{alive.current=false;c.abort()}},[resource]);
  async function follow(id:string,show:(op:Json)=>void){
    while(alive.current){
      const op=await api(`operations/${id}`,{signal:controller.current.signal});
      if(!alive.current)return;show(op);
      if(terminal(op))return;
      await new Promise(r=>setTimeout(r,1000));
    }
  }
  async function settled(id:string){
    for(;;){
      const op=await api(`operations/${id}`,{signal:controller.current.signal});
      if(terminal(op))return op;
      await new Promise(r=>setTimeout(r,500));
    }
  }
  function plan(){const [start,end]=nightWindow();setFrom(localInput(start));setUntil(localInput(end));setPlanning(true)}
  // A schedule installs the checked update in the chosen window; nothing runs before it.
  async function saveSchedule(event:Event){
    event.preventDefault();if(!check)return;setBusy(true);setError('');
    const signal=controller.current.signal;
    try{
      const start=new Date(from),end=new Date(until);
      if(!(start<end))throw Error(t('The window must end after it starts.'));
      const accepted=await api('operations',{method:'POST',signal,body:envelope({target:{kind:'resource',id:resource},action:'device.ota.schedule',arguments:{check_id:check.operation_id,start:start.toISOString(),end:end.toISOString()},expected_revision:revision,timeout_ms:30000})});
      const done=await settled(accepted.operation_id);
      if(done.status!=='succeeded')throw Error(done.error?.message||t('The schedule was not saved.'));
      if(alive.current){setSchedule(done.result.schedule);setPlanning(false)}
      // A window that is already open starts the update at once; show it as it runs.
      if(start.getTime()<=Date.now())void watchScheduled(done.created_at);
    }catch(e){if(alive.current&&!signal.aborted)setError((e as Error).message)}
    finally{if(alive.current)setBusy(false)}
  }
  async function watchScheduled(after:string){
    const signal=controller.current.signal;
    try{
      for(let i=0;i<30&&alive.current;i++){
        const started=(await collection('operations',signal)).find(o=>o.action==='device.ota.update'&&o.target.id===resource&&o.created_at>=after);
        if(started){if(!alive.current)return;setSchedule(null);setOperation(started);if(!terminal(started))await follow(started.operation_id,setOperation);return}
        await new Promise(r=>setTimeout(r,1000));
      }
    }catch(e){if(alive.current&&!signal.aborted)setError((e as Error).message)}
  }
  async function unschedule(){
    setBusy(true);setError('');
    const signal=controller.current.signal;
    try{
      const accepted=await api('operations',{method:'POST',signal,body:envelope({target:{kind:'resource',id:resource},action:'device.ota.unschedule',arguments:{},expected_revision:revision,timeout_ms:30000})});
      const done=await settled(accepted.operation_id);
      if(done.status!=='succeeded')throw Error(done.error?.message||t('The schedule was not removed.'));
      if(alive.current)setSchedule(null);
    }catch(e){if(alive.current&&!signal.aborted)setError((e as Error).message)}
    finally{if(alive.current)setBusy(false)}
  }
  // Nothing is downloaded or installed until the person asks: Check, then Install.
  async function checkForUpdates(){
    setBusy(true);setError('');
    const signal=controller.current.signal;
    try{
      const accepted=await api('operations',{method:'POST',signal,body:envelope({target:{kind:'resource',id:resource},action:'device.ota.check',arguments:{},timeout_ms:120000})});
      setCheck({operation_id:accepted.operation_id,status:'running'});
      await follow(accepted.operation_id,setCheck);
    }catch(e){if(alive.current&&!signal.aborted)setError((e as Error).message)}
    finally{if(alive.current)setBusy(false)}
  }
  async function install(){
    if(!check)return;setBusy(true);setError('');
    const signal=controller.current.signal;
    try{
      const accepted=await api('operations',{method:'POST',signal,body:envelope({target:{kind:'resource',id:resource},action:'device.ota.update',arguments:{check_id:check.operation_id},expected_revision:revision,timeout_ms:4*60*60*1000})});
      await follow(accepted.operation_id,setOperation);
      // An install replaces the device's schedule; ask the gateway what is left.
      if(alive.current)setSchedule(await api(`ota-schedules/${resource}`,{signal}).catch(e=>{if(e instanceof ApiError&&e.status===404)return null;throw e}));
    }catch(e){if(alive.current&&!signal.aborted)setError((e as Error).message)}
    finally{if(alive.current)setBusy(false)}
  }
  async function start(event:Event){
    event.preventDefault();if(!file)return;setBusy(true);setError('');
    const signal=controller.current.signal;
    try{
      if(file.size<62||file.size>32*1024*1024)throw Error(t('Choose a Zigbee OTA image between 62 bytes and 32 MiB.'));
      const digest=await sha256Digest(await file.arrayBuffer());
      const sha256=Array.from(new Uint8Array(digest),b=>b.toString(16).padStart(2,'0')).join('');
      const staged=await api('artifacts',{method:'POST',signal,body:file,headers:{'Content-Type':'application/octet-stream','X-Zeesm-Artifact-Kind':'ota','X-Zeesm-Artifact-Length':String(file.size),'X-Zeesm-Artifact-Sha256':sha256}});
      const accepted=await api('operations',{method:'POST',signal,body:envelope({target:{kind:'resource',id:resource},action:'device.ota.update',arguments:{artifact_id:staged.artifact_id,...(downgrade?{allow_downgrade:true}:{})},expected_revision:revision,timeout_ms:4*60*60*1000})});
      await follow(accepted.operation_id,setOperation);
    }catch(e){if(alive.current&&!signal.aborted)setError((e as Error).message)}
    finally{if(alive.current)setBusy(false)}
  }
  async function cancel(){
    if(!operation)return;setCancelling(true);setError('');
    try{const receipt=await api(`operations/${operation.operation_id}/cancel`,{method:'POST',body:JSON.stringify({request_id:crypto.randomUUID(),admit_before:new Date(Date.now()+30000).toISOString()})});
      const outcome=await api(`operations/${receipt.operation_id}`);if(alive.current&&outcome.result?.cancelled===false)setError(t('The device has already accepted the image; the update can no longer be cancelled.'))}
    catch(e){if(alive.current)setError((e as Error).message)}finally{if(alive.current)setCancelling(false)}
  }
  const running=!!operation&&!terminal(operation),image=operation?.result?.image,progress=operation?.progress;
  // Why a sleepy device has not asked yet: when it was last heard and the update last offered.
  const contact=operation?.result?.device_contact,waiting=running&&['waiting_for_device','confirming_version'].includes(progress?.stage);
  const cancellable=running&&canManage&&progress?.stage!=='confirming_version';
  const checking=!!check&&!terminal(check),found=check?.status==='succeeded'?check.result:null,notes=releaseNotes(found?.image?.release_notes_url),build=softwareBuild(found?.current);
  const scheduled=operation?.result?.scheduled;
  // An update started after the check supersedes its result; check again for a fresh answer.
  const superseded=!!operation&&!!check?.created_at&&operation.created_at>=check.created_at;
  return <section aria-label={t('Firmware update')}><h2>{t('Firmware update')}</h2>
    <p>{t('Check whether the update source offers newer firmware for this device. Nothing is installed until you choose Install update.')}</p>
    <div class="actions"><button class="primary" disabled={!canManage||busy||running||checking} onClick={()=>void checkForUpdates()}>{checking?t('Checking for updates…'):t('Check for updates')}</button></div>
    {!canManage&&<p role="status">{t('Network management permission is required.')}</p>}
    <div aria-live="polite">
      {check&&!checking&&!superseded&&<article aria-label={t('Firmware check result')}>
        {found?.status==='up_to_date'&&<><p>{t('Up to date (version {version})',{version:build||hex(found.current?.file_version)})}</p>
          {build&&<p class="muted">{t('File version {version}',{version:hex(found.current?.file_version)})}</p>}</>}
        {found?.status==='update_available'&&<>
          {build?<><p>{t('Update available ({size}). Installed version: {version}.',{size:imageSize(found.image?.size),version:build})}</p>
            <p class="muted">{t('File version {from} → {to}',{from:hex(found.current?.file_version),to:hex(found.image?.file_version)})}</p></>
          :<p>{t('Update available: {from} → {to} ({size})',{from:hex(found.current?.file_version),to:hex(found.image?.file_version),size:imageSize(found.image?.size)})}</p>}
          {(found.image?.vendor||found.image?.directory)&&<p class="muted">{t('Source: {source}',{source:found.image.vendor||found.image.directory})}</p>}
          {notes&&<p><a href={notes} target="_blank" rel="noopener noreferrer">{t('Release notes')}</a></p>}
          <div class="actions"><button class="primary" disabled={!canManage||busy||running} onClick={()=>void install()}>{t('Install update')}</button>
            <button disabled={!canManage||busy||running||planning} onClick={plan}>{t('Schedule update')}</button></div>
          {planning&&<form class="management-form" aria-label={t('Schedule the update')} onSubmit={e=>void saveSchedule(e)}>
            <p>{t('The update starts in this window and must finish before it ends. The device restarts with the new firmware, so choose a time when it is not needed.')}</p>
            <label>{t('From')} <input type="datetime-local" required value={from} disabled={busy} onInput={e=>setFrom(e.currentTarget.value)}/></label>
            <label>{t('Until')} <input type="datetime-local" required value={until} disabled={busy} onInput={e=>setUntil(e.currentTarget.value)}/></label>
            <p class="muted">{t('Between 5 minutes and 4 hours, starting within 30 days.')}</p>
            <div class="actions"><button class="primary" disabled={!canManage||busy}>{t('Save schedule')}</button><button type="button" disabled={busy} onClick={()=>setPlanning(false)}>{t('Cancel')}</button></div>
          </form>}
        </>}
        {found?.status==='unknown'&&<p>{t('Couldn’t check: {reason}',{reason:reasonText(found.reason)})}</p>}
        {folderNotes(found?.sources).map(note=><p class="muted" key={note}>{note}</p>)}
        {!found&&<p>{t('Couldn’t check: {reason}',{reason:check.error?.message||t('The check did not finish.')})}</p>}
      </article>}
    </div>
    {schedule&&<article aria-label={t('Scheduled update')}>
      <p role="status">{t('Update scheduled from {start} until {end}.',{start:formatDate(schedule.start),end:formatDate(schedule.end)})}</p>
      <p class="muted">{t('File version {from} → {to}',{from:hex(schedule.from_file_version),to:hex(schedule.image?.file_version)})}{(schedule.image?.vendor||schedule.image?.directory)?` · ${t('Source: {source}',{source:schedule.image.vendor||schedule.image.directory})}`:''}</p>
      <button disabled={!canManage||busy} onClick={()=>void unschedule()}>{t('Remove schedule')}</button>
    </article>}
    <details><summary>{t('Install from a file (advanced)')}</summary>
      <p>{t('Offer a Zigbee OTA image to this device. The device downloads it in the background while normal control continues; the update counts as applied only after the device reports the new version.')}</p>
      <form onSubmit={e=>void start(e)}>
        <label>{t('OTA image file')} <input type="file" accept=".ota,.zigbee,.bin,application/octet-stream" disabled={busy||running} onChange={e=>setFile((e.currentTarget as HTMLInputElement).files?.[0]??null)}/></label>
        <label><input type="checkbox" checked={downgrade} disabled={busy||running} onChange={e=>setDowngrade((e.currentTarget as HTMLInputElement).checked)}/> {t('Allow installing an older version')}</label>
        <button class="primary" disabled={!canManage||!file||busy||running}>{running?t('Update in progress…'):t('Update firmware')}</button>
      </form>
    </details>
    <div aria-live="polite">
      {operation&&<article aria-label={t('Firmware update operation')}>
        <p role="status">{stages()[progress?.stage]||t('Update {status}',{status:operation.status})}{running&&progress&&<> <progress aria-label={t('Firmware update progress')} value={progress.completed} max={progress.total}/> {Math.floor(progress.completed/10)}%</>}</p>
        {waiting&&progress?.stage==='waiting_for_device'&&<p class="muted">{t('Battery devices sleep most of the time. The update is offered again right after each message the device sends, so it starts when the device next wakes up.')}</p>}
        {waiting&&contact&&<p class="muted" aria-label={t('Device contact')}>{contact.last_heard_at?t('Last heard from the device: {time}.',{time:formatDate(contact.last_heard_at)}):t('Not heard from the device since the update started.')}{contact.notify_sent_at&&<> {t('Update last offered: {time}.',{time:formatDate(contact.notify_sent_at)})}</>}</p>}
        {waiting&&contact?.fast_poll_requested&&<p class="muted">{t('At its check-in the device was asked to stay awake for the update.')}</p>}
        {image&&<dl><dt>{t('Image')}</dt><dd>{image.header_string||t('Unnamed image')}</dd><dt>{t('Manufacturer / image type')}</dt><dd>0x{image.manufacturer_code.toString(16).padStart(4,'0')} / 0x{image.image_type.toString(16).padStart(4,'0')}</dd><dt>{t('Version offered')}</dt><dd>{hex(image.file_version)}</dd><dt>{t('Size')}</dt><dd>{tn(image.size,'{count} byte','{count} bytes')}</dd></dl>}
        {scheduled&&running&&<p class="muted">{t('Started by its schedule; it must finish by {end}.',{end:formatDate(scheduled.end)})}</p>}
        {cancellable&&<button disabled={cancelling} onClick={()=>void cancel()}>{t('Cancel update')}</button>}
        {operation.status==='cancelled'&&<p>{t('Update cancelled. The device keeps its current firmware.')}</p>}
        {operation.status==='succeeded'&&<p>{t('Device now reports version {version} (was {previous}). The device details are being refreshed.',{version:hex(operation.result.file_version),previous:hex(operation.result.previous_file_version)})}</p>}
        {operation.error&&<p role="alert">{operation.error.message}</p>}
      </article>}
      {error&&<p role="alert">{error}</p>}
    </div>
  </section>;
}
