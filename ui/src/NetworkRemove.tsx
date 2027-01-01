import {useState} from 'preact/hooks';
import {command,type Json} from './api';
import {ConfirmDialog} from './ConfirmDialog';
import {t} from './i18n';
// Removal choices on the network card; the removal itself is asked in the standard dialog.
export default function NetworkRemove({network,canManage,canConfigure,operations,act,close}:{network:Json;canManage:boolean;canConfigure:boolean;operations:Json[];act:(target:Json,action:string,args:Json,revision?:string)=>Promise<boolean>;close:()=>void}) {
  const [keep,setKeep]=useState(true),[asking,setAsking]=useState(false),[receipt,setReceipt]=useState<Json|null>(null),[busy,setBusy]=useState(false),[error,setError]=useState('');
  const current=receipt&&(operations.find(o=>o.operation_id===receipt.operation_id)||receipt);
  const active=busy||['queued','running'].includes(current?.status);
  const stopped=network.state==='stopped';
  async function remove(){
    setAsking(false);setBusy(true);setError('');
    try{setReceipt(await command({kind:'network',id:network.id},'network.remove',{keep_backups:keep},network.revision,60000))}
    catch(e){setError((e as Error).message)}finally{setBusy(false)}
  }
  return <div class="confirmation erase-question" role="group" aria-label={t('Remove {network}',{network:network.name})}>
    <h3>{t('Remove {network}',{network:network.name})}</h3>
    {!stopped?<><p>{t('Stop {network} before removing it.',{network:network.name})}</p><div class="actions"><button disabled={!canManage||Boolean(network.lifecycle_operation)} onClick={()=>act({kind:'network',id:network.id},'network.stop',{},network.revision)}>{t('Stop network')}</button><button onClick={close}>{t('Keep network')}</button></div></>:<>
      <p>{network.coordinator_identity?t('Removing does not change the coordinator radio. It may still hold this Zigbee network, so its devices stay paired to it. To reuse the radio, assign it to another network and use Create network, which asks before erasing.'):t('No coordinator radio is changed.')}</p>
      <label><input type="checkbox" checked={keep} disabled={active} onChange={e=>setKeep(e.currentTarget.checked)}/> {t('Keep encrypted backup downloads until they expire')}</label>
      <p class="field-help">{t('An encrypted backup can be restored into a new network later. If you might want this network back, export one from Backups first.')}</p>
      {current&&<p role="status">{current.status==='succeeded'?t('Network removed.'):t('Removal {status}',{status:current.status})}</p>}
      {current?.error&&<p role="alert">{current.error.message}</p>}
      <div class="actions"><button class="primary danger" disabled={!canConfigure||active} onClick={()=>setAsking(true)}>{t('Remove network')}</button><button disabled={active} onClick={close}>{t('Keep network')}</button></div>
    </>}
    {asking&&<ConfirmDialog title={t('Remove {network}?',{network:network.name})} description={t('This deletes {network} from zeesm: its devices, groups, bindings, scenes, settings, history and saved coordinator snapshots. This cannot be undone.',{network:network.name})} confirmLabel={t('Remove network')} onConfirm={()=>void remove()} onCancel={()=>setAsking(false)}/>}
    {error&&<p role="alert">{error}</p>}
  </div>;
}
