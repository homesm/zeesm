import {useState} from 'preact/hooks';
import {command,type Json} from './api';
import {ConfirmDialog} from './ConfirmDialog';
import {t,tn} from './i18n';

// A new network key for a running network whose coordinator can change it (the host stack):
// the gateway draws the key, hands it to every device and switches; the key itself is never shown.
export default function NetworkKey({network,operations,close}:{network:Json;operations:Json[];close:()=>void}){
  const [broadcast,setBroadcast]=useState(false),[asking,setAsking]=useState(false),[receipt,setReceipt]=useState<Json|null>(null),[busy,setBusy]=useState(false),[error,setError]=useState('');
  const operation=receipt&&(operations.find(o=>o.operation_id===receipt.operation_id)||receipt);
  const pending=busy||!!operation&&['queued','running'].includes(operation.status);
  async function rotate(){
    setAsking(false);setBusy(true);setError('');
    try{setReceipt(await command({kind:'network',id:network.id},'network.key.rotate',{broadcast},network.revision,120000))}
    catch(e){setError((e as Error).message)}finally{setBusy(false)}
  }
  const result=operation?.status==='succeeded'?operation.result:null;
  return <section class="confirmation" aria-label={t('Network key')}>
    <h3>{t('Change the network key')}</h3>
    <p>{t('Every device gets a new network key, then the network switches to it. A device that misses the new key, for example a battery device that sleeps for more than an hour, loses the network until it joins again.')}</p>
    <label class="check-label"><input type="checkbox" checked={broadcast} disabled={pending} onChange={e=>setBroadcast(e.currentTarget.checked)}/>{t('Send the new key once to all devices together, protected by the current network key')}</label>
    <p class="field-help">{t('Without this, each device gets the key protected by its own link key, which is safer and takes longer on a large network.')}</p>
    <div class="actions"><button class="primary danger" disabled={pending||network.state!=='ready'} onClick={()=>setAsking(true)}>{t('Change network key')}</button><button disabled={pending} onClick={close}>{t('Close')}</button></div>
    {network.state!=='ready'&&<p class="field-help">{t('Start the network to change its key.')}</p>}
    {pending&&<p role="status">{t('Changing the network key…')}</p>}
    {result&&<p role="status">{tn(result.devices,'The network switched to key {sequence}. {count} device was sent the new key.','The network switched to key {sequence}. {count} devices were sent the new key.',{sequence:String(result.key_sequence)})}</p>}
    {operation&&!pending&&!result&&<p role="alert">{operation.status==='unknown'?t('The new key was recorded but the switch was not confirmed before the deadline. The gateway finishes it by itself, also after a restart.'):operation.error?.message||t('The key was not changed ({status}).',{status:operation.status})}</p>}
    {error&&<p role="alert">{error}</p>}
    {asking&&<ConfirmDialog title={t('Change the network key of {network}?',{network:network.name})} description={t('Every device gets a new network key, then the network switches to it. A device that misses the new key, for example a battery device that sleeps for more than an hour, loses the network until it joins again.')} confirmLabel={t('Change network key')} onConfirm={()=>void rotate()} onCancel={()=>setAsking(false)}/>}
  </section>;
}
