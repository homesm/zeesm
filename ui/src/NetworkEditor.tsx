import {useEffect,useId,useRef,useState} from 'preact/hooks';
import {api,command,type Json} from './api';
import {settings,replace,radios} from './networkSettings';
import {t} from './i18n';
import {DEFAULT_LIMIT,limitOptions,limitText} from './NetworkReconnect';
import {BackupPolicy,takeoverConsentNeeded} from './NetworkFailover';
import {TRAFFIC_BYTES_PER_DEVICE} from './trafficCost';
import {ConfirmDialog,InlineQuestion,useReturnFocus} from './ConfirmDialog';
// Taking a radio from another network: stop it (its Stop saves a backup), back it up if it is already
// stopped, then unassign it in the same save. Erasing the radio stays with network creation.
type Takeover={radio:string;label:string;owner:string;phase:'ask'|'stopping'|'backup'|'failed';running:boolean;established:boolean;operation?:Json;backup?:boolean;error?:string};
export default function NetworkEditor({network,networks=[],operations,close}:{network?:Json;networks?:Json[];operations:Json[];close:()=>void}) {
  const [asking,setAsking]=useState(false);
  const id=useRef(network?.id||crypto.randomUUID()), loaded=useRef('');
  const [current,setCurrent]=useState<Json|null>(null),[draft,setDraft]=useState<Json|null>(null);
  const [review,setReview]=useState<Json|null>(null),[receipt,setReceipt]=useState<Json|null>(null),[busy,setBusy]=useState(false),[error,setError]=useState('');
  const [takeover,setTakeover]=useState<Takeover|null>(null),[released,setReleased]=useState<string[]>([]);
  const heading=useRef<HTMLHeadingElement>(null),picker=useRef<HTMLSelectElement>(null),question=useId();
  // The question takes focus while it is open; afterwards focus goes back to the radio choice.
  useReturnFocus(!!takeover,picker,heading);
  const operation=operations.find(o=>o.operation_id===receipt?.operation_id)||receipt;
  const moving=!!takeover&&['stopping','backup'].includes(takeover.phase);
  const locked=busy||moving||!!operation&&['queued','running'].includes(operation.status);
  function load(value:Json){setCurrent(value);setDraft(settings(value.configuration).networks.find((n:Json)=>n.id===id.current)||{id:id.current,name:'',mode:'attach',autostart:false});}
  useEffect(()=>{const c=new AbortController();heading.current?.focus();api('configuration',{signal:c.signal}).then(load).catch(e=>{if(!c.signal.aborted)setError(e.message)});return()=>c.abort()},[]);
  useEffect(()=>{if(operation?.status!=='succeeded'||loaded.current===operation.operation_id)return;loaded.current=operation.operation_id;setReview(null);const c=new AbortController();api('configuration',{signal:c.signal}).then(load).catch(e=>{if(!c.signal.aborted)setError(e.message)});return()=>c.abort()},[operation?.operation_id,operation?.status]);
  function update(value:Json){setDraft(d=>({...d,...value}));setReview(null);setReceipt(null);setError('')}
  // A network that gave up its radio is saved unassigned and without automatic start.
  function candidate(){const value=settings(current!.configuration);return {...value,networks:replace(value.networks,draft!).map((n:Json)=>n.id!==draft!.id&&released.includes(n.id)&&n.coordinator_id&&n.coordinator_id===draft!.coordinator_id?{...n,coordinator_id:null,autostart:false}:n)}}
  const live=(id:string)=>networks.find(n=>n.id===id);
  useEffect(()=>{if(takeover?.phase!=='ask'||takeover.backup!==undefined)return;const c=new AbortController(),owner=takeover.owner;
    api('actions?target_kind=network&target_id='+owner,{signal:c.signal}).then(v=>setTakeover(x=>x&&x.owner===owner?{...x,backup:!!v.items.find((a:Json)=>a.action==='network.backup')?.available}:x)).catch(()=>{if(!c.signal.aborted)setTakeover(x=>x&&{...x,backup:false})});
    return()=>c.abort()},[takeover?.owner,takeover?.phase]);
  function accept({radio,owner}:Takeover){setReleased(r=>[...r.filter(id=>id!==owner),owner]);update({coordinator_id:radio});setTakeover(null)}
  function failed(e:unknown){setTakeover(x=>x&&{...x,phase:'failed',operation:undefined,error:(e as Error).message})}
  async function backup(item:Takeover){
    const owner=item.owner,state=await api('networks/'+owner);
    if(!state.coordinator_identity)return accept(item);
    const actions=await api('actions?target_kind=network&target_id='+owner);
    if(!actions.items.find((a:Json)=>a.action==='network.backup')?.available)return accept(item);
    const r=await command({kind:'network',id:owner},'network.backup',{},state.revision,120000);
    setTakeover(x=>x&&{...x,phase:'backup',operation:r});
  }
  async function confirmTakeover(){
    const item=takeover!,owner=item.owner,state=live(owner);
    setTakeover(x=>x&&{...x,error:undefined});
    try{
      if(state&&state.state!=='stopped'){const r=await command({kind:'network',id:owner},'network.stop',{},state.revision,45000);setTakeover(x=>x&&{...x,phase:'stopping',operation:r});return}
      await backup(item);
    }catch(e){failed(e)}
  }
  // Follows the stop or backup through the shared operation stream.
  useEffect(()=>{
    const pending=takeover?.operation;if(!pending)return;
    const op=operations.find(o=>o.operation_id===pending.operation_id)||pending;
    if(['queued','running'].includes(op.status))return;
    const item=takeover!;setTakeover(x=>x&&{...x,operation:undefined});
    // A later backup that saved the checkpoint replaces a Stop's continued capture.
    if(op.status!=='succeeded'&&op.error?.code!=='checkpoint_replaced')return failed(new Error(op.error?.message||t('The operation ended with status {status}.',{status:op.status})));
    if(item.phase==='stopping'&&op.result?.checkpoint_refresh!=='saved'){
      // The stopped network's capture continues on its own; follow it instead of starting another.
      const follow=op.result?.checkpoint_follow_up;
      if(follow){setTakeover(x=>x&&{...x,phase:'backup',operation:{operation_id:follow,status:'queued'}});return}
      backup(item).catch(failed);return}
    accept(item);
  },[operations,takeover?.operation]);
  async function validate(e:Event){e.preventDefault();setBusy(true);setError('');try{setReview(await api('configuration/networks/review',{method:'POST',body:JSON.stringify({settings:candidate(),base_revision:current!.revision,base_fingerprint:current!.fingerprint})}))}catch(e){setError((e as Error).message)}finally{setBusy(false)}}
  async function save(){setAsking(false);setBusy(true);setError('');try{setReceipt(await command({kind:'service',id:'daemon'},'configuration.networks.set',{settings:candidate()},current!.revision))}catch(e){setError((e as Error).message)}finally{setBusy(false)}}
  const value=current?settings(current.configuration):null;
  const driver=value&&radios(value.coordinators).find(r=>r.radio.id===draft?.coordinator_id)?.radio.backend;
  const supportsPower=current?.network_options.drivers.find((d:Json)=>d.id===driver)?.transmit_power_management;
  const powerLocked=!!network&&(network.state!=='stopped'||!!network.lifecycle_operation);
  return <section class="panel coordinator-editor" aria-label={t('Network settings')}>
    <div class="editor-heading"><div><p class="eyebrow">{t('Network settings')}</p><h2 ref={heading} tabIndex={-1}>{network?t('Edit network'):t('Add network')}</h2></div><button disabled={locked} onClick={close}>{t('Close editor')}</button></div>
    <p>{t('The network keeps its devices and settings when stopped. Its assigned coordinator is a separate physical radio.')}</p>
    {error&&<p role="alert" class="error">{error}</p>}
    {!draft||!value?<p role="status">{t('Loading network settings.')}</p>:<form onSubmit={validate}><fieldset disabled={locked}><legend>{t('Network and assignment')}</legend>
      <div class="coordinator-fields"><label>{t('Network name')}<input required maxLength={512} value={draft.name} onInput={e=>update({name:e.currentTarget.value})}/></label>
      <label>{t('Assigned coordinator')}<select ref={picker} value={draft.coordinator_id||''} disabled={!!network?.on_backup} onChange={e=>{const id=e.currentTarget.value,choice=radios(value.coordinators).find(r=>r.radio.id===id),owner=value.networks.find((n:Json)=>n.id!==draft.id&&n.coordinator_id===id);
          if(choice&&owner&&!released.includes(owner.id)){e.currentTarget.value=draft.coordinator_id||'';const state=live(owner.id);setTakeover({radio:id,label:choice.label,owner:owner.id,phase:'ask',running:(state?.state||'stopped')!=='stopped',established:!!state?.coordinator_identity});return}
          update({coordinator_id:id||null,backup_coordinator_id:null,backup_takes_address:false,...(!id?{autostart:false}:{})})}}><option value="">{t('No coordinator — keep stopped')}</option>
        {radios(value.coordinators).map(({radio,label})=>{const backupOf=draft.backup_coordinator_id===radio.id?draft:value.networks.find((n:Json)=>n.id!==draft.id&&n.backup_coordinator_id===radio.id);if(backupOf)return <option key={radio.id} value={radio.id} disabled>{t('{coordinator} · backup for {network}',{coordinator:label,network:backupOf.name})}</option>;
          // A saved network keeps its radio; load that network to give the radio up.
          const keeper=networks.find(n=>n.saved&&n.id!==draft.id&&n.coordinator_id===radio.id);if(keeper)return <option key={radio.id} value={radio.id} disabled>{t('{coordinator} · kept by saved network {network}',{coordinator:label,network:keeper.name})}</option>;const owner=value.networks.find((n:Json)=>n.coordinator_id===radio.id),name=owner?.id===draft.id?draft.name||owner.name:owner?.name,running=!!owner&&(live(owner.id)?.state||'stopped')!=='stopped';
          // An established network keeps its radio, so it cannot take another network's radio.
          return <option key={radio.id} value={radio.id} disabled={!!owner&&owner.id!==draft.id&&!!network?.coordinator_identity}>{!owner?t('{coordinator} · not in use',{coordinator:label}):running?t('{coordinator} · used by {network} (running)',{coordinator:label,network:name}):t('{coordinator} · used by {network} (stopped)',{coordinator:label,network:name})}</option>})}
      </select></label></div>
      {(()=>{const owner=value.networks.find((n:Json)=>n.id!==draft.id&&released.includes(n.id)&&n.coordinator_id&&n.coordinator_id===draft.coordinator_id);return owner&&<p class="field-help" role="note">{t('When you save, {network} gives up this radio and stays stopped until it has a radio again.',{network:owner.name})}</p>})()}
      {takeover&&(()=>{// The question keeps the state it was asked in while the owner stops.
        const owner=value.networks.find((n:Json)=>n.id===takeover.owner),name=owner?.name||'',target=draft.name.trim()||t('this network'),{running,established}=takeover;
        return <InlineQuestion class="confirmation erase-question" label={t('Use a radio from another network?')} describedBy={question} busy={moving} onCancel={()=>setTakeover(null)}><h3>{t('This radio is used by {network}',{network:name})}</h3>
          <p id={question}>{running?t('{coordinator} is used by {network}, which is running. If you use it for {target}:',{coordinator:takeover.label,network:name,target}):t('{coordinator} is used by {network}, which is stopped. If you use it for {target}:',{coordinator:takeover.label,network:name,target})}</p>
          <ul>{running&&<li>{t('{network} is stopped first. Its backup is saved as it stops.',{network:name})}</li>}
            {!running&&established&&takeover.backup===true&&<li>{t('A fresh backup of {network} is saved first.',{network:name})}</li>}
            {!running&&established&&takeover.backup===false&&<li>{t('{network} cannot be backed up with this driver, so its network cannot be restored to a radio later.',{network:name})}</li>}
            <li>{t('{network} gives up this radio. It keeps its devices and settings, but it cannot start until it has a radio again.',{network:name})}</li>
            <li>{t('When you create {target} on this radio, the network stored on the radio is erased. You are asked again before anything is erased.',{target})}</li>
            <li>{t('The radio moves when you save these settings.')}</li></ul>
          {takeover.phase==='stopping'&&<p role="status">{t('Stopping {network} and saving its backup.',{network:name})}</p>}
          {takeover.phase==='backup'&&<p role="status">{t('Saving a backup of {network}.',{network:name})}</p>}
          {takeover.phase==='failed'&&<p role="alert">{t('The radio was not moved. {reason}',{reason:takeover.error||''})}</p>}
          <div class="actions"><button type="button" class="primary danger" disabled={moving||takeover.phase==='ask'&&takeover.backup===undefined} onClick={()=>void confirmTakeover()}>{takeover.phase==='failed'?t('Try again'):t('Use this radio for {target}',{target})}</button><button type="button" data-initial-focus disabled={moving} onClick={()=>setTakeover(null)}>{t('Keep it with {network}',{network:name})}</button></div></InlineQuestion>})()}
      <label>{t('Requested transmit power (dBm)')}<input type="number" min={-128} max={127} step={1} value={draft.transmit_power_dbm??''} disabled={powerLocked||!supportsPower} onInput={e=>update({transmit_power_dbm:e.currentTarget.value===''?null:Number(e.currentTarget.value)})} placeholder={t('Keep coordinator setting')} aria-describedby="power-setting-help"/></label>
      {!supportsPower&&draft.transmit_power_dbm!=null&&!powerLocked&&<button type="button" onClick={()=>update({transmit_power_dbm:null})}>{t('Clear requested power')}</button>}
      <p id="power-setting-help" class="field-help">{!supportsPower?t('Transmit-power management is unavailable for this driver.'):powerLocked?t('Stop this network before changing transmit power.'):t('Applied and read back at the next start. Firmware may round or limit the value; the network card shows the observed dBm. Leave empty to keep the coordinator setting.')}</p>
      <label>{t('Network log level')}<select value={draft.logging?.level||''} onChange={e=>{const level=e.currentTarget.value;update({logging:level?{level,...(['debug','trace'].includes(level)?{expires_at:draft.logging?.expires_at||new Date(Date.now()+3600000).toISOString()}:{})}:null})}}><option value="">{t('Daemon default')}</option>{['off','error','warn','info','debug','trace'].map(l=><option key={l} value={l}>{l}</option>)}</select></label>
      {['debug','trace'].includes(draft.logging?.level)&&<label>{t('Verbose logging until')}<input type="datetime-local" required value={draft.logging.expires_at?toLocal(draft.logging.expires_at):''} onInput={e=>update({logging:{...draft.logging,expires_at:e.currentTarget.value?new Date(e.currentTarget.value).toISOString():undefined}})} aria-describedby="logging-help"/></label>}
      <p id="logging-help" class="field-help">{t('Applies without restarting the network. Debug and trace are temporary, limited to 200 events per second, and never include frame payloads or keys; after the expiry this network returns to the daemon default.')}</p>
      <label class="check-label"><input type="checkbox" checked={draft.traffic_statistics===true} aria-describedby="traffic-help" onChange={e=>update({traffic_statistics:e.currentTarget.checked})}/>{t('Traffic statistics')}</label>
      <p id="traffic-help" class="field-help">{t('Counts the messages each device sends and the commands that fail, for Diagnostics → Traffic. Uses about {bytes} bytes of memory per device while on; switching it off frees that memory.',{bytes:TRAFFIC_BYTES_PER_DEVICE})}</p>
      <label class="check-label"><input type="checkbox" checked={draft.autostart!==false} disabled={!draft.coordinator_id} onChange={e=>update({autostart:e.currentTarget.checked})}/>{t('Start with daemon')}</label>
      <fieldset class="reconnect-policy"><legend>{t('When the coordinator stops responding')}</legend>
        <label class="check-label"><input type="checkbox" checked={draft.reconnect!==false} onChange={e=>update({reconnect:e.currentTarget.checked})}/>{t('Reconnect automatically')}</label>
        <label>{t('Keep trying for')}<select value={String(draft.reconnect_limit_seconds??DEFAULT_LIMIT)} disabled={draft.reconnect===false} onChange={e=>{const limit=Number(e.currentTarget.value);update(limit===0?{reconnect_limit_seconds:0,backup_coordinator_id:null,backup_takes_address:false}:{reconnect_limit_seconds:limit})}}>{limitOptions(draft.reconnect_limit_seconds??DEFAULT_LIMIT).map(s=><option key={s} value={s}>{limitText(s)}</option>)}</select></label>
        <p class="field-help">{t('Reconnecting opens the same coordinator again and resumes the saved network; it never forms, erases or resets it. The wait between attempts grows from 1 second to 1 minute. After the time above it switches to the backup radio if one is set, and otherwise keeps trying every 5 minutes. Stop always ends the attempts.')}</p>
        <BackupPolicy value={value} draft={draft} update={update}/>
      </fieldset>
      <label class="recovery-policy">{t('Blank coordinator recovery')}<select value={draft.recovery||'restore_blank'} onChange={e=>update({recovery:e.currentTarget.value})}><option value="restore_blank">{t('Restore automatically from a valid checkpoint')}</option><option value="manual">{t('Require manual recovery')}</option></select></label>
      <p class="field-help">{t('Automatic recovery requires a supported driver and a current security checkpoint. An occupied, mismatched coordinator is never overwritten.')}</p>
      <p class="field-help">{t('Stop the network before changing its radio. A network with devices can move to another Z-Stack, EmberZNet or ZigbeeHostStack radio: save, start the network, and review the move, which writes its last backup onto the new radio.')}</p>
      <button class="primary">{t('Validate settings')}</button>
    </fieldset></form>}
    {operation&&<p role="status">{t('Network settings {status}.',{status:operation.status})}{operation.error?.message&&' '+operation.error.message}</p>}
    {review&&<section aria-label={t('Network validation result')}><h3>{review.valid?t('Settings ready to save'):t('Settings need changes')}</h3>{review.errors.length>0&&<ul>{review.errors.map((e:Json,i:number)=><li key={i}>{e.message}</li>)}</ul>}{review.valid&&current?.apply_available&&<button disabled={locked} class="primary" onClick={()=>takeoverConsentNeeded(settings(current!.configuration),draft!)?setAsking(true):void save()}>{t('Save network')}</button>}</section>}
    {/* Permanently giving a backup radio this network's address is asked first. */}
    {asking&&<ConfirmDialog title={t('Give the backup radio this network\'s address?')} description={t('When zeesm switches to the backup radio, that radio takes this network\'s address. On older Silicon Labs firmware the address can be written only once, so it then stays on the backup radio permanently.')} confirmLabel={t('Save network')} onConfirm={()=>void save()} onCancel={()=>setAsking(false)}/>}
  </section>
}
function toLocal(value:string){const d=new Date(value);return new Date(d.getTime()-d.getTimezoneOffset()*60000).toISOString().slice(0,16)}
