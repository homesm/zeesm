import {useEffect,useState} from 'preact/hooks';
import {api,command,type Json} from './api';
import {settings,replace} from './networkSettings';
import {t,tn,formatDate} from './i18n';
import {networkStateLabel,networkStateTone,type Tone} from './labels';

// Automatic reconnection after a lost coordinator link: card badge and notice, the card
// switch next to the network actions, and the give-up choices for the network editor.
export const DEFAULT_LIMIT=600;
const LIMITS=[60,300,600,1800,3600,21600,86400,0];
export function limitOptions(current?:number):number[] {
  return current==null||LIMITS.includes(current)?LIMITS:[...LIMITS.slice(0,-1).filter(s=>s<current),current,...LIMITS.slice(0,-1).filter(s=>s>current),0];
}
export function limitText(seconds:number):string {
  if(seconds===0)return t('Keep trying');
  if(seconds%3600===0)return tn(seconds/3600,'{count} hour','{count} hours');
  if(seconds%60===0)return tn(seconds/60,'{count} minute','{count} minutes');
  return tn(seconds,'{count} second','{count} seconds');
}
export function policyText(network:Json):string {
  if(network.reconnect===false)return t('Off');
  const limit=network.reconnect_limit_seconds??DEFAULT_LIMIT;
  return limit===0?t('On, keeps trying'):t('On, slows down after {duration}',{duration:limitText(limit)});
}
export function badge(network:Json):string {
  const status=network.reconnect_status;
  if(status?.status==='reconnecting')return t('Reconnecting (attempt {attempt})',{attempt:status.attempt});
  if(status?.status==='retrying_slowly')return t('Retrying every 5 minutes (attempt {attempt})',{attempt:status.attempt});
  if(status?.status==='gave_up')return t('Connection lost, gave up');
  return networkStateLabel(network.state);
}
// Fast reconnection attempts are amber; slow retries and a give-up mean the coordinator stayed away.
export function badgeTone(network:Json):Tone {
  const status=network.reconnect_status?.status;
  if(status==='reconnecting')return 'warning';
  if(status==='retrying_slowly'||status==='gave_up')return 'danger';
  return networkStateTone(network.state);
}
export function ReconnectNotice({network}:{network:Json}) {
  const status=network.reconnect_status;
  if(status?.status==='reconnecting')return <p role="status" aria-label={t('Reconnection')}>
    {t('Coordinator connection lost at {time}. Next attempt at {next}.',{time:formatDate(status.since,'time'),next:status.next_attempt_at?formatDate(status.next_attempt_at,'time'):'—'})}
    {' '}{status.give_up_at?t('From {time} it tries every 5 minutes, or switches to the backup radio if one is set.',{time:formatDate(status.give_up_at,'time')}):t('Keeps trying until the coordinator returns or the network is stopped.')}
  </p>;
  if(status?.status==='retrying_slowly')return <p role="status" aria-label={t('Reconnection')}>{t('Coordinator connection lost at {time}. It did not return in time, so attempts continue every 5 minutes. Next attempt at {next}. Stop the network to end the attempts.',{time:formatDate(status.since,'time'),next:status.next_attempt_at?formatDate(status.next_attempt_at,'time'):'—'})}</p>;
  if(status?.status==='gave_up')return <p role="alert" aria-label={t('Reconnection')}>{tn(status.attempt,'Connection lost. Gave up after {count} reconnection attempt. Devices and settings are kept; start the network to try again.','Connection lost. Gave up after {count} reconnection attempts. Devices and settings are kept; start the network to try again.')}</p>;
  return null;
}
/** Card switch: saves only this network's reconnection setting, applied without a restart. */
export function ReconnectSwitch({network,operations,disabled}:{network:Json;operations:Json[];disabled:boolean}) {
  const on=network.reconnect!==false;
  const [requested,setRequested]=useState<boolean|null>(null),[receipt,setReceipt]=useState<Json|null>(null),[error,setError]=useState('');
  const operation=receipt&&(operations.find(o=>o.operation_id===receipt.operation_id)||receipt);
  useEffect(()=>{if(requested===on){setRequested(null);setReceipt(null)}},[on,requested]);
  useEffect(()=>{if(operation&&['failed','cancelled','expired'].includes(operation.status)){setRequested(null);setReceipt(null);setError(operation.error?.message||t('The setting was not saved.'))}},[operation?.status]);
  async function toggle(value:boolean){
    setRequested(value);setError('');
    try{
      const current=await api('configuration'),value_=settings(current.configuration);
      const draft=value_.networks.find((n:Json)=>n.id===network.id);
      if(!draft)throw Error(t('This network is not in the saved configuration.'));
      setReceipt(await command({kind:'service',id:'daemon'},'configuration.networks.set',{settings:{...value_,networks:replace(value_.networks,{...draft,reconnect:value})}},current.revision));
    }catch(e){setRequested(null);setError((e as Error).message)}
  }
  return <>
    <label class="check-label reconnect-switch" title={policyText(network)}><input type="checkbox" role="switch" checked={requested??on} disabled={disabled||requested!==null} onChange={e=>toggle(e.currentTarget.checked)}/>{t('Reconnect to the coordinator if the connection drops')}</label>
    {error&&<p role="alert" class="error">{error}</p>}
  </>;
}
