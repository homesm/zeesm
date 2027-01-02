import {useEffect,useState} from 'preact/hooks';
import {api,collection,command,type Json} from './api';
import ArchiveRestore from './ArchiveRestore';
import CoordinatorImport,{LeftOut} from './CoordinatorImport';
import HomeAssistantIdentities from './HomeAssistantIdentities';
import {ConfirmDialog} from './ConfirmDialog';
import {unresolvedRestore} from './NetworkProblem';
import {panId,sameIdentity} from './BlankRadio';
import {t,tn,formatDate,formatNumber} from './i18n';
// Recovery choices that write to the radio; each is asked in the standard dialog first.
type Question='recover'|'firmware'|'radio'|'incomplete'|'move'|'replace'|'overwrite';
export default function NetworkBackup({network,networks,operations,canManage,act,close}:{network:Json;networks:Json[];operations:Json[];canManage:boolean;act:(target:Json,action:string,args:Json,revision?:string)=>Promise<boolean>;close:()=>void}) {
  const [recipients,setRecipients]=useState(''),[error,setError]=useState(''),[busy,setBusy]=useState(false),[format,setFormat]=useState<'zeesm'|'open_coordinator_backup'>('zeesm');
  const [receipt,setReceipt]=useState<Json|null>(null),[saved,setSaved]=useState<Json[]>([]),[available,setAvailable]=useState<Json|null>(null),[recoveryAvailable,setRecoveryAvailable]=useState<Json|null>(null),[snapshotAvailable,setSnapshotAvailable]=useState<Json|null>(null),[restoreAvailable,setRestoreAvailable]=useState(false),[importAvailable,setImportAvailable]=useState(false),[identitiesAvailable,setIdentitiesAvailable]=useState(false);
  useEffect(()=>{const c=new AbortController();setAvailable(null);setRecoveryAvailable(null);setSnapshotAvailable(null);
    api('actions?target_kind=network&target_id='+network.id,{signal:c.signal}).then(v=>{setSnapshotAvailable(v.items.find((a:Json)=>a.action==='network.backup')||{});setAvailable(v.items.find((a:Json)=>a.action==='network.backup.export')||{});setRecoveryAvailable(v.items.find((a:Json)=>a.action==='network.recover')||{});setRestoreAvailable(shown=>shown||v.items.some((a:Json)=>a.action==='backup.restore'));setImportAvailable(shown=>shown||v.items.some((a:Json)=>a.action==='backup.import_coordinator'));setIdentitiesAvailable(v.items.some((a:Json)=>a.action==='backup.import_identities'))}).catch(e=>{if(!c.signal.aborted)setError(e.message)});
    return()=>c.abort();
  },[network.id,network.state,network.revision]);
  useEffect(()=>{const c=new AbortController();collection('operations',c.signal).then(items=>setSaved(items.filter(o=>['network.backup','network.backup.export','network.recover'].includes(o.action)&&o.target.id===network.id))).catch(e=>{if(!c.signal.aborted)setError(e.message)});return()=>c.abort()},[network.id]);
  const merged=new Map(saved.map(o=>[o.operation_id,o]));if(receipt)merged.set(receipt.operation_id,receipt);
  for(const o of operations)if(['network.backup','network.backup.export','network.recover'].includes(o.action)&&o.target.id===network.id)merged.set(o.operation_id,o);
  const history=[...merged.values()].sort((a,b)=>String(b.updated_at||'').localeCompare(String(a.updated_at||''))).slice(0,20);
  const snapshots=history.filter(o=>o.action==='network.backup');
  const exports=history.filter(o=>o.action==='network.backup.export'),recoveries=history.filter(o=>o.action==='network.recover');
  const active=history.some(o=>['queued','running'].includes(o.status));
  async function start(event:Event){event.preventDefault();setBusy(true);setError('');
    try {const keys=recipients.trim()?recipients.trim().split(/\s+/):[];
      if(keys.length>8||keys.some(key=>!/^age1[0-9a-z]+$/.test(key)))throw Error(t('Enter up to eight age X25519 public recipients, one per line.'));
      const receipt=await command({kind:'network',id:network.id},'network.backup.export',{...(keys.length?{recipients:keys}:{}),...(format==='zeesm'?{}:{format})},network.revision,120000);
      setReceipt({...receipt,action:'network.backup.export'});
    }catch(e){setError((e as Error).message)}finally{setBusy(false)}
  }
  async function snapshot(){setBusy(true);setError('');try{const receipt=await command({kind:'network',id:network.id},'network.backup',{},network.revision,120000);setReceipt({...receipt,action:'network.backup'})}catch(e){setError((e as Error).message)}finally{setBusy(false)}}
  const [asking,setAsking]=useState<Question|null>(null);
  async function recover(){setAsking(null);setBusy(true);setError('');try{const receipt=await command({kind:'network',id:network.id},'network.recover',{},network.revision,120000);setReceipt({...receipt,action:'network.recover'})}catch(e){setError((e as Error).message)}finally{setBusy(false)}}
  // Zigbee 4.0 devices the snapshot cannot restore completely: the rest is restored only after
  // the user accepts exactly those devices.
  // A snapshot taken with other EmberZNet firmware than the radio now runs is written onto the
  // new firmware only after the user accepts both versions.
  const [firmwareAccepted,setFirmwareAccepted]=useState<{from:string;to:string}|null>(null);
  // Another stopped network of this gateway whose copy the radio holds, once the user agreed to
  // erase it: every later request of this restore names it.
  const [replacing,setReplacing]=useState<string|null>(null);
  // A Zigbee network the radio holds that no network of this gateway owns, once the user agreed
  // to erase it here or on the network card: every later request of this restore names it, as a
  // review of the restore does too.
  const [erasing,setErasing]=useState<Json|null>(null);
  async function restoreAccepting(accept:Json){setAsking(null);setBusy(true);setError('');
    try{const r=await command({kind:'network',id:network.id},'network.recover',{...(replacing?{replace_network:replacing}:{}),...(erase?{erase_other_network:named(erase)}:{}),...accept},network.revision,120000);setReceipt({...r,action:'network.recover'})}
    catch(e){setError((e as Error).message)}finally{setBusy(false)}}
  const restoreRest=(devices:string[])=>restoreAccepting({accept_incomplete_devices:devices,...(firmwareAccepted?{accept_firmware_change:firmwareAccepted}:{})});
  function restoreOnto(change:{from:string;to:string}){setFirmwareAccepted(change);void restoreAccepting({accept_firmware_change:change});}
  const latest=recoveries[0],incomplete:string[]=latest?.status==='failed'&&latest.error?.code==='checkpoint_incomplete'?latest.error.incomplete_devices||[]:[];
  const firmware:{from:string;to:string;restorable:boolean;from_label?:string;to_label?:string}|null=latest?.status==='failed'&&latest.error?.code==='firmware_changed'?latest.error.firmware_change??null:null;
  // A host-stack network keeps its coordinator address on another radio co-processor once the
  // user moves it there.
  // A network moving onto a radio of another type, or onto a radio with another address that
  // takes the network's address: one review of what the move writes and what it leaves behind.
  const move:Json|null=latest?.status==='failed'&&['radio_type_changed','radio_changed'].includes(latest.error?.code)?latest.error.radio_move??null:null;
  const radio:{coordinator_ieee:string;radio:string}|null=!move&&latest?.status==='failed'&&latest.error?.code==='radio_changed'?latest.error.radio_change??null:null;
  // The radio holds another network: a stopped network of this gateway that no longer uses it
  // can give it up, keeping its own checkpoint.
  const held:Json|null=latest?.status==='failed'&&latest.error?.code==='coordinator_not_blank'?latest.error.radio_holds??null:null;
  const holder:Json|undefined=held?networks.find(n=>n.id!==network.id&&n.state==='stopped'&&n.coordinator_identity?.coordinator_ieee===held.coordinator_ieee&&n.coordinator_identity?.extended_pan_id===held.extended_pan_id&&n.coordinator_identity?.pan_id===held.pan_id):undefined;
  // A network no network of this gateway owns can be overwritten with this network's backup.
  // The radio's network is foreign only when no network of this gateway holds it, this one
  // included: a copy of this very network is refused as occupied, not offered for overwriting.
  const foreign:Json|null=held&&!latest.error.held_by&&!networks.some(n=>sameIdentity(n.coordinator_identity,held))?held:null;
  const erase:Json|null=erasing??(latest?.status==='failed'?latest.error?.other_network??null:null);
  const named=(identity:Json)=>({coordinator_ieee:identity.coordinator_ieee,extended_pan_id:identity.extended_pan_id,pan_id:identity.pan_id});
  const networkName=(id:string)=>networks.find(n=>n.id===id)?.name||id;
  // A recovery checks an unfinished restore, and a review it returns (the radio holds nothing of
  // the restore) is accepted here; other work on the network waits.
  const waiting=!!network.lifecycle_operation&&!recoveries.some(o=>o.operation_id===network.lifecycle_operation&&unresolvedRestore(o));
  const reviewed=['checkpoint_incomplete','firmware_changed','radio_changed','radio_type_changed',...(holder||foreign?['coordinator_not_blank']:[])];
  const moveArguments=(m:Json)=>({...(m.from_driver!==m.to_driver&&!(['ezsp','ember'].includes(m.from_driver)&&['ezsp','ember'].includes(m.to_driver))?{accept_firmware_change:{from:m.from,to:m.to}}:{}),...(m.address_written?{adopt_radio:m.radio}:{})});
  const reason=available?.unavailable_reason;
  return <section class="panel network-backup" aria-label={t('Network backups')}>
    <div class="editor-heading"><div><p class="eyebrow">{network.name}</p><h2>{t('Backups and recovery')}</h2></div><button onClick={close}>{t('Back to networks')}</button></div>
    <p>{t('Save a small coordinator snapshot on this gateway. Encrypted downloads also include devices, groups, bindings and scenes.')}</p>
    <dl><dt>{t('Network')}</dt><dd>{network.name}</dd><dt>{t('Status')}</dt><dd>{network.state}</dd><dt>{t('Assigned coordinator')}</dt><dd>{network.coordinator_id?network.coordinator_name||t('{name} radio',{name:network.name}):t('Unassigned')}</dd><dt>{t('Coordinator IEEE')}</dt><dd>{network.coordinator_identity?.coordinator_ieee||t('Unknown')}</dd></dl>
    <section aria-label={t('Local coordinator snapshots')}>
      <h3>{t('Local coordinator snapshot')}</h3>
      <p>{t('Save coordinator security state alongside the gateway database. A running network stays connected; no encryption key is needed.')}</p>
      <button class="primary" disabled={!snapshotAvailable?.available||busy||active||!!network.lifecycle_operation} onClick={snapshot}>{t('Save coordinator snapshot')}</button>
      {snapshotAvailable?.unavailable_reason==='security_export_unavailable'&&<p role="status">{t('Coordinator snapshots are not available for this driver.')}</p>}
      {!snapshots.length&&<p class="empty">{t('No snapshot operations in the loaded history.')}</p>}
      {snapshots.map(op=><article class="confirmation" key={op.operation_id} aria-label={t('Coordinator snapshot')}>
        <p role="status">{t('Snapshot {status}',{status:op.status})}{op.progress?' · '+String(op.progress.stage).replaceAll('_',' '):''}</p>
        {op.progress&&['queued','running'].includes(op.status)&&<progress aria-label={t('Snapshot progress')} max={op.progress.total} value={op.progress.completed}/>}
        {op.error&&<p role="alert">{op.error.message}</p>}
        {op.result?.retained&&<><p>{t('Saved locally at {time}.',{time:formatDate(op.result.captured_at)})}</p><p class="field-help">{op.result.restorable?t('Captured from a stopped source. Recovery rechecks current eligibility before use.'):t('Saved as backup evidence. Safe restoration is not established for this capture.')}</p></>}
        {op.result?.key_table&&<p class="field-help">{t('Zigbee 4.0 key table: {used} of {size} in use.',{used:op.result.key_table.used,size:op.result.key_table.size})}</p>}
        {op.result?.incomplete_devices?.length>0&&<p class="field-help">{tn(op.result.incomplete_devices.length,'A restore from this snapshot cannot bring back {count} Zigbee 4.0 device completely.','A restore from this snapshot cannot bring back {count} Zigbee 4.0 devices completely.')}</p>}
      </article>)}
    </section>
    {reason==='security_export_unavailable'?<p role="status">{t('Security-state export is not available for this coordinator driver.')}</p>:reason==='identity_required'?<p role="status">{t('Start this network once to verify its coordinator identity before exporting.')}</p>:network.state!=='stopped'&&<div class="confirmation"><p>{snapshotAvailable?.unavailable_reason==='network_stop_required'?t('Encrypted full exports and coordinator snapshots of this radio type require a stopped network; stopping it saves a snapshot.'):t('Encrypted full exports require a stopped network. Local coordinator snapshots can be saved while it runs.')}</p><button disabled={!canManage||!!network.lifecycle_operation||!!active} onClick={()=>act({kind:'network',id:network.id},'network.stop',{},network.revision)}>{t('Stop network for backup')}</button></div>}
    {network.lifecycle_operation&&network.progress&&<p role="status">{t('Network operation: {stage}',{stage:String(network.progress.stage).replaceAll('_',' ')})}</p>}
    <h3>{t('Encrypted export')}</h3>
    <form class="management-form" onSubmit={start}>
      <label>{t('Public encryption recipients')}<textarea rows={3} maxLength={1032} value={recipients} disabled={busy||active} onInput={e=>setRecipients(e.currentTarget.value)} placeholder={t('age1… (one public recipient per line)')} aria-describedby="backup-recipient-help" spellcheck={false}/></label>
      <p id="backup-recipient-help" class="field-help">{t('Use age X25519 public recipients. Leave blank to use the gateway\'s configured recipients. Never paste a private key here.')}</p>
      <fieldset class="export-format"><legend>{t('What to export')}</legend>
        <label class="check"><input type="radio" name="export-format" checked={format==='zeesm'} disabled={busy||active} onChange={()=>setFormat('zeesm')}/>{t('Everything: devices, groups, bindings, scenes and the coordinator')}</label>
        <label class="check"><input type="radio" name="export-format" checked={format==='open_coordinator_backup'} disabled={busy||active} onChange={()=>setFormat('open_coordinator_backup')}/>{t('Only the coordinator, as a coordinator backup for Zigbee2MQTT or ZHA')}</label>
        {format==='open_coordinator_backup'&&<p class="field-help">{t('Decrypt the file with age, then import it in Zigbee2MQTT or ZHA. Stop this network for good before the other application runs it.')}</p>}
      </fieldset>
      <div class="actions"><button class="primary" disabled={!available?.available||busy||active||!!network.lifecycle_operation}>{busy?t('Submitting export…'):t('Export encrypted backup')}</button></div>
    </form>
    {error&&<p role="alert" class="error">{error}</p>}
    <h3>{t('Recent exports')}</h3>
    {!exports.length&&<p class="empty">{t('No exports in the loaded operation history.')}</p>}
    {exports.map(op=>{const artifact=op.result?.artifact;const expired=artifact&&Date.parse(artifact.expires_at)<=Date.now();return <article class="confirmation" key={op.operation_id} aria-label={t('Backup export')}>
      <p role="status">{t('Export {status}',{status:op.status})}{op.progress?' · '+String(op.progress.stage).replaceAll('_',' '):''}</p>
      {op.progress&&['queued','running'].includes(op.status)&&<progress aria-label={t('Backup progress')} max={op.progress.total} value={op.progress.completed}/>}
      {op.error&&<p role="alert">{op.error.message}</p>}
      {artifact&&<><p>{t('{size} KiB · Available until {time}',{size:formatNumber(artifact.length/1024,{minimumFractionDigits:1,maximumFractionDigits:1}),time:formatDate(artifact.expires_at)})}</p>{expired?<p>{t('Download expired. Create a new export.')}</p>:<a class="backup-download" href={'/api/v1/artifacts/'+artifact.artifact_id} download={op.result?.format==='open_coordinator_backup'?network.name+'-coordinator_backup.json.age':network.name+'.zeesm.age'}>{t('Download encrypted backup')}</a>}</>}
    </article>})}
    <section aria-label={t('Coordinator recovery')} class="confirmation">
      <h3>{t('Recover coordinator')}</h3>
      <p>{t('Restore a blank assigned radio from this gateway\'s latest valid recovery checkpoint, or verify an interrupted restore. Your network and device identities stay the same.')}</p>
      <p class="field-help">{t('The network must be stopped. A checkpoint becomes stale when the radio starts transmitting again. Recovery checks the radio and checkpoint before writing; an occupied radio is only read back to resolve its existing restore.')}</p>
      {recoveryAvailable?.unavailable_reason==='security_restore_unavailable'&&<p role="status">{t('Security-state recovery is not available for this coordinator driver.')}</p>}
      {recoveryAvailable?.unavailable_reason==='coordinator_unassigned'&&<p role="status">{t('Assign the owning coordinator before recovery.')}</p>}
      {!canManage&&<p role="status">{t('Network management permission is required for recovery.')}</p>}
      <button class="primary" disabled={!canManage||!recoveryAvailable?.available||busy||active||waiting} onClick={()=>setAsking('recover')}>{t('Recover coordinator')}</button>
      {!recoveries.length&&<p class="empty">{t('No recovery operations in the loaded history.')}</p>}
      {recoveries.map(op=><article key={op.operation_id} aria-label={t('Coordinator recovery operation')}>
        <p role="status">{t('Recovery {status}',{status:op.status})}{op.progress&&!reviewed.includes(op.error?.code)?' · '+String(op.progress.stage).replaceAll('_',' '):''}</p>
        {op.progress&&['queued','running'].includes(op.status)&&<progress aria-label={t('Recovery progress')} max={op.progress.total} value={op.progress.completed}/>}
        {op.error&&!reviewed.includes(op.error.code)&&<p role="alert">{op.error.message}</p>}
        {op.status==='succeeded'&&op.result?.firmware_change&&<p>{t('Restored onto firmware {to}; the snapshot came from {from}.',{from:op.result.firmware_change.from_label||op.result.firmware_change.from,to:op.result.firmware_change.to_label||op.result.firmware_change.to})}</p>}
        {op.status==='succeeded'&&op.result?.radio_adopted&&<p>{t('The network moved to the radio {radio}.',{radio:op.result.radio_adopted})}</p>}
        {op.status==='succeeded'&&op.result?.radio_move&&<><p>{t('The network moved onto the {driver} radio with its keys, counters and devices.',{driver:driverName(op.result.radio_move.to_driver)})}</p><LeftOut left={op.result.radio_move.left_out}/></>}
        {op.status==='succeeded'&&op.result?.outdated_copy_erased&&<p>{t('The older copy of the network on this radio was erased first.')}</p>}
        {op.status==='succeeded'&&op.result?.other_network_erased&&<p>{t('The other Zigbee network on this radio (PAN ID {pan}) was erased first.',{pan:panId(op.result.other_network_erased.pan_id)})}</p>}
        {op.status==='succeeded'&&op.result?.address_written&&<p>{t('The radio took the network\'s coordinator address.')}</p>}
        {op.status==='succeeded'&&op.result?.replaced_network&&<p>{t('The copy of {other} on this radio was erased first. Recover {other} on its new radio next.',{other:networkName(op.result.replaced_network)})}</p>}
        {op.status==='succeeded'&&op.result?.alternate_network_key_dropped&&<p>{t('A network key update that was never switched on was left out; every device keeps the current key.')}</p>}
        {op.status==='unknown'&&<p>{t('The network remains stopped. Resolve the reported problem, then run recovery again to verify the saved restore.')}</p>}
        {op.status==='succeeded'&&(op.result?.incomplete_devices?.length>0
          ?<><p>{t('Everything else was restored and verified. The network is ready to start.')}</p><p>{t('These Zigbee 4.0 devices were not restored completely and may need pairing again:')}</p><ul>{op.result.incomplete_devices.map((d:string)=><li key={d}><code>{d}</code></li>)}</ul></>
          :<p>{t('Coordinator security state verified. The network is ready to start.')}</p>)}
      </article>)}
      {erase&&(firmware||radio||move||incomplete.length>0)&&<p class="field-help">{t('Accepting this also erases the other Zigbee network the radio holds (PAN ID {pan}); no backup of it is kept.',{pan:panId(erase.pan_id)})}</p>}
      {foreign&&<div class="confirmation" role="group" aria-label={t('Radio with another Zigbee network')}>
        <h4>{t('This radio holds another Zigbee network')}</h4>
        <p>{t('PAN ID {pan}, extended PAN ID {extended}, radio address {address}. No network of this gateway uses it.',{pan:panId(foreign.pan_id),extended:foreign.extended_pan_id,address:foreign.coordinator_ieee})}</p>
        <p>{t('Overwriting erases that network and writes the last backup of {network} onto the radio. No backup of the erased network is kept, and its devices lose their coordinator. Nothing was written yet.',{network:network.name})}</p>
        <div class="actions"><button class="primary" disabled={!canManage||busy||active||!!network.lifecycle_operation} onClick={()=>setAsking('overwrite')}>{t('Overwrite the radio')}</button></div>
      </div>}
      {firmware&&<div class="confirmation" role="group" aria-label={t('Other firmware')}>
        <h4>{t('The radio runs other firmware than this snapshot')}</h4>
        <p>{t('The snapshot was taken with {from}. The radio now runs {to}.',{from:firmware.from_label||firmware.from,to:firmware.to_label||firmware.to})}</p>
        {firmware.restorable?<>
          <p>{t('Restoring writes the network key, frame counters, devices with their own link keys and children onto the new firmware. Settings the old firmware kept for itself are not carried over. Nothing was written yet.')}</p>
          <div class="actions"><button class="primary" disabled={!canManage||busy||active||waiting} onClick={()=>setAsking('firmware')}>{t('Restore onto the new firmware')}</button></div>
        </>:<p>{t('This radio type takes a snapshot only from the firmware it was taken with. Install {from} on the radio again, then recover.',{from:firmware.from_label||firmware.from})}</p>}
      </div>}
      {radio&&<div class="confirmation" role="group" aria-label={t('Another radio')}>
        <h4>{t('Another radio is attached')}</h4>
        <p>{t('This network uses the coordinator address {coordinator}. The radio attached now is {radio}.',{coordinator:radio.coordinator_ieee,radio:radio.radio})}</p>
        <p>{t('The gateway itself holds this network, so it can move it to this radio with its keys, devices and coordinator address; devices stay paired. Nothing was changed yet.')}</p>
        <div class="actions"><button class="primary" disabled={!canManage||busy||active||waiting} onClick={()=>setAsking('radio')}>{t('Move the network to this radio')}</button></div>
      </div>}
      {holder&&<div class="confirmation" role="group" aria-label={t('Radio of another network')}>
        <h4>{t('This radio holds {other}',{other:holder.name})}</h4>
        <p>{t('{other} is stopped and no longer uses this radio. Its copy here can be erased: {other} keeps its devices and its last backup, and goes onto its new radio by its own recovery.',{other:holder.name})}</p>
        <p>{t('A copy of {network} on the radio it used before is erased too, so no two radios hold the same network. Nothing was written yet.',{network:network.name})}</p>
        <div class="actions"><button class="primary" disabled={!canManage||busy||active||!!network.lifecycle_operation} onClick={()=>setAsking('replace')}>{t('Take this radio from {other}',{other:holder.name})}</button></div>
      </div>}
      {move&&<div class="confirmation" role="group" aria-label={t('Move to this radio')}>
        <h4>{t('Move the network to this radio')}</h4>
        <p>{t('The last backup was taken with {from} ({from_firmware}). The radio attached now runs {to} ({to_firmware}).',{from:driverName(move.from_driver),to:driverName(move.to_driver),from_firmware:move.from_label||move.from,to_firmware:move.to_label||move.to})}</p>
        <p>{move.address_written?t('The radio takes the network\'s coordinator address {address}, so devices keep their trust center.',{address:move.coordinator_ieee}):t('The network keeps its coordinator address {address}.',{address:move.coordinator_ieee})}</p>
        {move.replaces_outdated_copy&&<p>{t('The radio holds an older copy of this network from before it moved away. That copy is erased first, because its frame counters are behind the ones the network used since.')}</p>}
        <p>{t('The network key, frame counters and devices with their own link keys are written onto the radio and read back. Nothing was written yet.')}</p>
        <LeftOut left={move.left_out}/>
        <div class="actions"><button class="primary" disabled={!canManage||busy||active||waiting} onClick={()=>setAsking('move')}>{t('Move the network to this radio')}</button></div>
      </div>}
      {incomplete.length>0&&<div class="confirmation" role="group" aria-label={t('Incomplete restore')}>
        <h4>{t('Some Zigbee 4.0 devices cannot be restored completely')}</h4>
        <p>{t('The radio cannot take back their authentication token or frame counter synchronization, so these devices may need pairing again. Nothing was written yet.')}</p>
        <ul>{incomplete.map(d=><li key={d}><code>{d}</code></li>)}</ul>
        <div class="actions"><button class="primary" disabled={!canManage||busy||active||waiting} onClick={()=>setAsking('incomplete')}>{t('Restore everything else')}</button></div>
      </div>}
      {recoveries.some(op=>op.status==='succeeded')&&network.state==='stopped'&&!network.lifecycle_operation&&<button disabled={!canManage||busy||active} onClick={()=>act({kind:'network',id:network.id},'network.start',{},network.revision)}>{t('Start recovered network')}</button>}
      {asking==='recover'&&<ConfirmDialog title={t('Recover the coordinator of {network}?',{network:network.name})} description={t('Restore a blank assigned radio from this gateway\'s latest valid recovery checkpoint, or verify an interrupted restore. Your network and device identities stay the same.')} confirmLabel={t('Recover coordinator')} onConfirm={()=>void recover()} onCancel={()=>setAsking(null)}/>}
      {asking==='firmware'&&firmware&&<ConfirmDialog title={t('Restore onto the new firmware?')} description={t('Restoring writes the network key, frame counters, devices with their own link keys and children onto the new firmware. Settings the old firmware kept for itself are not carried over. Nothing was written yet.')} confirmLabel={t('Restore onto the new firmware')} onConfirm={()=>restoreOnto({from:firmware.from,to:firmware.to})} onCancel={()=>setAsking(null)}/>}
      {asking==='radio'&&radio&&<ConfirmDialog title={t('Move the network to this radio?')} description={t('The gateway itself holds this network, so it can move it to this radio with its keys, devices and coordinator address; devices stay paired. Nothing was changed yet.')} confirmLabel={t('Move the network to this radio')} onConfirm={()=>void restoreAccepting({adopt_radio:radio.radio})} onCancel={()=>setAsking(null)}/>}
      {asking==='move'&&move&&<ConfirmDialog title={t('Move {network} to this radio?',{network:network.name})} description={t('The network key, frame counters and devices with their own link keys are written onto the radio and read back. Nothing was written yet.')} confirmLabel={t('Move the network to this radio')} onConfirm={()=>void restoreAccepting(moveArguments(move))} onCancel={()=>setAsking(null)}>{move.replaces_outdated_copy&&<p>{t('The radio holds an older copy of this network from before it moved away. That copy is erased first, because its frame counters are behind the ones the network used since.')}</p>}<LeftOut left={move.left_out}/></ConfirmDialog>}
      {asking==='replace'&&holder&&<ConfirmDialog title={t('Erase {other} from this radio?',{other:holder.name})} description={t('{other} keeps its devices and its last backup and goes onto its new radio by its own recovery. A copy of {network} on the radio it used before is erased too. Nothing was written yet.',{other:holder.name,network:network.name})} confirmLabel={t('Take this radio from {other}',{other:holder.name})} onConfirm={()=>{setReplacing(holder.id);setAsking(null);setBusy(true);setError('');void command({kind:'network',id:network.id},'network.recover',{replace_network:holder.id},network.revision,120000).then(r=>setReceipt({...r,action:'network.recover'}),e=>setError((e as Error).message)).finally(()=>setBusy(false))}} onCancel={()=>setAsking(null)}/>}
      {asking==='overwrite'&&foreign&&<ConfirmDialog title={t('Overwrite the radio with {network}?',{network:network.name})} description={t('zeesm erases the Zigbee network the radio holds now (PAN ID {pan}, extended PAN ID {extended}) and writes the last backup of {network} onto the radio. No backup of the erased network is kept, and its devices lose their coordinator. The devices of {network} stay paired, and the network stays stopped until you start it.',{pan:panId(foreign.pan_id),extended:foreign.extended_pan_id,network:network.name})} confirmLabel={t('Overwrite the radio')} onConfirm={()=>{setErasing(named(foreign));void restoreAccepting({erase_other_network:named(foreign)})}} onCancel={()=>setAsking(null)}/>}
      {asking==='incomplete'&&incomplete.length>0&&<ConfirmDialog title={t('Restore everything else?')} description={t('The radio cannot take back their authentication token or frame counter synchronization, so these devices may need pairing again. Nothing was written yet.')} confirmLabel={t('Restore everything else')} onConfirm={()=>void restoreRest(incomplete)} onCancel={()=>setAsking(null)}><ul>{incomplete.map(d=><li key={d}><code>{d}</code></li>)}</ul></ConfirmDialog>}
    </section>
    {canManage&&importAvailable&&<CoordinatorImport network={network} canManage={canManage} act={act}/>}
    {canManage&&identitiesAvailable&&<HomeAssistantIdentities network={network} canManage={canManage}/>}
    {canManage&&restoreAvailable&&<ArchiveRestore network={network}/>}
    <p class="field-help">{t('Exports exclude API credentials, browser sessions, TLS private keys and broker credentials. Export does not restore a radio or change its assignment.')}</p>
  </section>;
}
// Radio types as people know them.
function driverName(backend:string):string{
  return ({znp:'Z-Stack',ezsp:'EmberZNet',ember:'EmberZNet',zhs:'ZigbeeHostStack',deconz:'deCONZ',xbee:'XBee',espzb:'ESP32'} as Record<string,string>)[backend]||backend;
}
