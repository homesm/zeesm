import {useEffect,useRef,useState} from 'preact/hooks';
import {api,command,type Json} from './api';
import {t} from './i18n';
import {limitOptions,limitText} from './NetworkReconnect';

// The network's own settings for an administrator of this network (`network.manage` on it):
// the options that name no host path, file or endpoint, read from the network's settings record
// and changed with `network.settings.set`. Gateway administrators edit the whole entry instead.
type Draft={name:string;autostart:boolean;recovery:string;reconnect:boolean;reconnect_limit_seconds:number;transmit_power_dbm:string;level:string;expires_at:string;traffic_statistics:boolean};
const fromRecord=(o:Json):Draft=>({name:o.name.value,autostart:o.autostart.value,recovery:o.recovery.value,reconnect:o.reconnect.value,reconnect_limit_seconds:o.reconnect_limit_seconds.value,
  transmit_power_dbm:o.transmit_power_dbm.value==null?'':String(o.transmit_power_dbm.value),level:o.logging.value?.level??'',expires_at:o.logging.value?.expires_at??'',traffic_statistics:o.traffic_statistics.value});
function toLocal(value:string){const d=new Date(value);return new Date(d.getTime()-d.getTimezoneOffset()*60000).toISOString().slice(0,16)}
export default function NetworkOptions({network,operations,close}:{network:Json;operations:Json[];close:()=>void}){
  const [record,setRecord]=useState<Json|null>(null),[draft,setDraft]=useState<Draft|null>(null),[receipt,setReceipt]=useState<Json|null>(null),[busy,setBusy]=useState(false),[error,setError]=useState('');
  const heading=useRef<HTMLHeadingElement>(null),loaded=useRef('');
  const operation=receipt&&(operations.find(o=>o.operation_id===receipt.operation_id)||receipt);
  const pending=busy||!!operation&&['queued','running'].includes(operation.status);
  function load(signal?:AbortSignal){return api(`networks/${network.id}/settings`,{signal}).then(value=>{setRecord(value);setDraft(fromRecord(value.options))})}
  useEffect(()=>{heading.current?.focus();const c=new AbortController();load(c.signal).catch(e=>{if(!c.signal.aborted)setError(e.message)});return()=>c.abort()},[network.id]);
  // A saved change is read back from the gateway, so the form shows what now applies.
  useEffect(()=>{if(operation?.status!=='succeeded'||loaded.current===operation.operation_id)return;loaded.current=operation.operation_id;const c=new AbortController();load(c.signal).catch(e=>{if(!c.signal.aborted)setError(e.message)});return()=>c.abort()},[operation?.operation_id,operation?.status]);
  const update=(value:Partial<Draft>)=>{setDraft(d=>d&&{...d,...value});setReceipt(null);setError('')};
  // Only what changed is sent; a setting left out stays as it is.
  function changes(before:Draft,after:Draft):Json{
    const out:Json={};
    if(after.name.trim()!==before.name)out.name=after.name.trim();
    for(const key of ['autostart','recovery','reconnect','reconnect_limit_seconds','traffic_statistics'] as const)if(after[key]!==before[key])out[key]=after[key];
    if(after.transmit_power_dbm!==before.transmit_power_dbm)out.transmit_power_dbm=after.transmit_power_dbm===''?null:Number(after.transmit_power_dbm);
    if(after.level!==before.level||after.expires_at!==before.expires_at)out.logging=after.level?{level:after.level,...(['debug','trace'].includes(after.level)?{expires_at:after.expires_at}:{})}:null;
    return out;
  }
  async function save(event:Event){
    event.preventDefault();if(!record||!draft)return;
    const args=changes(fromRecord(record.options),draft);
    if(!Object.keys(args).length){setError(t('Nothing changed.'));return}
    setBusy(true);setError('');
    try{setReceipt(await command({kind:'network',id:network.id},'network.settings.set',args,record.revision))}
    catch(e){setError((e as Error).message)}finally{setBusy(false)}
  }
  const power=record?.options.transmit_power_dbm,stopped=network.state==='stopped'&&!network.lifecycle_operation;
  return <section class="panel coordinator-editor" aria-label={t('Network settings')}>
    <div class="editor-heading"><div><p class="eyebrow">{network.name}</p><h2 ref={heading} tabIndex={-1}>{t('Network settings')}</h2></div><button disabled={pending} onClick={close}>{t('Close settings')}</button></div>
    <p>{t('These settings belong to this network. The radio and its connection are set by a gateway administrator.')}</p>
    {error&&<p role="alert" class="error">{error}</p>}
    {!draft||!record?<p role="status">{t('Loading network settings.')}</p>:<form onSubmit={save}><fieldset disabled={pending}><legend>{t('This network')}</legend>
      <label>{t('Network name')}<input required maxLength={512} value={draft.name} onInput={e=>update({name:e.currentTarget.value})}/></label>
      <label class="check-label"><input type="checkbox" checked={draft.autostart} onChange={e=>update({autostart:e.currentTarget.checked})}/>{t('Start with daemon')}</label>
      <fieldset class="reconnect-policy"><legend>{t('When the coordinator stops responding')}</legend>
        <label class="check-label"><input type="checkbox" checked={draft.reconnect} onChange={e=>update({reconnect:e.currentTarget.checked})}/>{t('Reconnect automatically')}</label>
        <label>{t('Keep trying for')}<select value={String(draft.reconnect_limit_seconds)} disabled={!draft.reconnect} onChange={e=>update({reconnect_limit_seconds:Number(e.currentTarget.value)})}>{limitOptions(draft.reconnect_limit_seconds).map(s=><option key={s} value={s}>{limitText(s)}</option>)}</select></label>
      </fieldset>
      <label class="recovery-policy">{t('Blank coordinator recovery')}<select value={draft.recovery} onChange={e=>update({recovery:e.currentTarget.value})}><option value="restore_blank">{t('Restore automatically from a valid checkpoint')}</option><option value="manual">{t('Require manual recovery')}</option></select></label>
      <label>{t('Requested transmit power (dBm)')}<input type="number" min={power.minimum} max={power.maximum} step={1} value={draft.transmit_power_dbm} disabled={!power.available||!stopped} placeholder={t('Keep coordinator setting')} aria-describedby="scoped-power-help" onInput={e=>update({transmit_power_dbm:e.currentTarget.value})}/></label>
      <p id="scoped-power-help" class="field-help">{!power.available?t('Transmit-power management is unavailable for this driver.'):!stopped?t('Stop this network before changing transmit power.'):t('Applied and read back at the next start. Firmware may round or limit the value; the network card shows the observed dBm. Leave empty to keep the coordinator setting.')}</p>
      <label>{t('Network log level')}<select value={draft.level} onChange={e=>{const level=e.currentTarget.value;update({level,expires_at:['debug','trace'].includes(level)?draft.expires_at||new Date(Date.now()+3600000).toISOString():''})}}><option value="">{t('Daemon default')}</option>{record.options.logging.values.map((l:string)=><option key={l} value={l}>{l}</option>)}</select></label>
      {['debug','trace'].includes(draft.level)&&<label>{t('Verbose logging until')}<input type="datetime-local" required value={draft.expires_at?toLocal(draft.expires_at):''} onInput={e=>update({expires_at:e.currentTarget.value?new Date(e.currentTarget.value).toISOString():''})} aria-describedby="scoped-logging-help"/></label>}
      <p id="scoped-logging-help" class="field-help">{t('Applies without restarting the network. Debug and trace are temporary, limited to 200 events per second, and never include frame payloads or keys; after the expiry this network returns to the daemon default.')}</p>
      <label class="check-label"><input type="checkbox" checked={draft.traffic_statistics} aria-describedby="scoped-traffic-help" onChange={e=>update({traffic_statistics:e.currentTarget.checked})}/>{t('Traffic statistics')}</label>
      <p id="scoped-traffic-help" class="field-help">{t('Counts the messages each device sends and the commands that fail, for Diagnostics → Traffic. Uses about {bytes} bytes of memory per device while on; switching it off frees that memory.',{bytes:record.options.traffic_statistics.bytes_per_device})}</p>
      <div class="actions"><button class="primary">{t('Save settings')}</button></div>
    </fieldset></form>}
    {operation&&<p role="status">{operation.status==='succeeded'?t('Network settings saved.'):t('Network settings {status}.',{status:operation.status})}{operation.error?.message&&' '+operation.error.message}</p>}
  </section>;
}
