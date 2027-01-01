import {useEffect,useState} from 'preact/hooks';
import {command,type Json} from './api';
import {ConfirmDialog} from './ConfirmDialog';
import {radios} from './networkSettings';
import {t,formatDate} from './i18n';

// Backup-coordinator failover: the "then" choice of the network editor's reconnection
// section, and the network card's notice and Move back button while it runs on its backup.
const SILICON_LABS=['ezsp','ember'];
/** Radios that can stand in for this network's main radio: free, unused and of its type. */
export function backupChoices(value:Json,draft:Json):{id:string;label:string}[] {
  const all=radios(value.coordinators);
  const main=all.find(r=>r.radio.id===draft.coordinator_id)?.radio;
  if(!main||!SILICON_LABS.includes(main.backend))return [];
  return all.filter(({radio})=>radio.id!==main.id&&radio.backend===main.backend
    &&!value.networks.some((n:Json)=>n.coordinator_id===radio.id||n.id!==draft.id&&n.backup_coordinator_id===radio.id))
    .map(({radio,label})=>({id:radio.id,label}));
}
/** Whether saving asks first: permanently giving a radio the address needs consent for that radio. */
export function takeoverConsentNeeded(value:Json,draft:Json):boolean {
  if(!draft?.backup_takes_address)return false;
  const saved=value.networks.find((n:Json)=>n.id===draft.id);
  return !(saved?.backup_takes_address&&saved.backup_coordinator_id===draft.backup_coordinator_id);
}
export function BackupPolicy({value,draft,update}:{value:Json;draft:Json;update:(v:Json)=>void}) {
  const choices=backupChoices(value,draft);
  const main=radios(value.coordinators).find(r=>r.radio.id===draft.coordinator_id)?.radio;
  const keepTrying=draft.reconnect!==false&&(draft.reconnect_limit_seconds??600)===0;
  const supported=!!main&&SILICON_LABS.includes(main.backend);
  const chosen=!!draft.backup_coordinator_id;
  const reason=!main?t('Assign a coordinator first.')
    :!supported?t('A backup radio is available for networks on Silicon Labs (EmberZNet) coordinators.')
    :keepTrying?t('Choose how long to keep trying to use a backup radio.')
    :choices.length===0?t('Add another Silicon Labs coordinator of the same type that no network uses to choose it as the backup radio.')
    :'';
  function then(backup:boolean){update(backup?{backup_coordinator_id:choices[0]?.id??null,backup_takes_address:false}:{backup_coordinator_id:null,backup_takes_address:false})}
  return <>
    <label>{t('Then')}<select value={chosen?'backup':'stop'} disabled={!chosen&&!!reason} onChange={e=>then(e.currentTarget.value==='backup')} aria-describedby="backup-help">
      <option value="stop">{t('Stop trying and wait for Start')}</option>
      <option value="backup">{t('Switch to a backup radio')}</option>
    </select></label>
    {/* Consent to take the address belongs to one radio: choosing another radio clears it. */}
    {chosen&&<label>{t('Backup radio')}<select value={draft.backup_coordinator_id} onChange={e=>update({backup_coordinator_id:e.currentTarget.value,backup_takes_address:false})}>
      {choices.map(c=><option key={c.id} value={c.id}>{c.label}</option>)}
      {!choices.some(c=>c.id===draft.backup_coordinator_id)&&<option value={draft.backup_coordinator_id}>{t('Unavailable radio')}</option>}
    </select></label>}
    {chosen&&<label class="check-label"><input type="checkbox" checked={!!draft.backup_takes_address} onChange={e=>update({backup_takes_address:e.currentTarget.checked})}/>{t('Give the backup radio this network\'s address')}</label>}
    <p id="backup-help" class="field-help">{!chosen?reason||t('A backup radio takes over the network when this coordinator stops responding for the time above.')
      :draft.backup_takes_address?t('After the wait, zeesm moves the network to the backup radio from its latest snapshot, and devices reconnect by themselves. The backup radio takes this network\'s address, and moving back gives it its own address again. On older Silicon Labs firmware the address can be written only once and stays permanently.')
      :t('After the wait, zeesm moves the network to the backup radio from its latest snapshot. The backup radio keeps its own address, so some devices, mainly ones that report straight to the coordinator, may need pairing again.')}</p>
    {chosen&&takeoverConsentNeeded(value,draft)&&<p class="field-help">{t('Saving asks for confirmation, because on older firmware this cannot be undone on the backup radio.')}</p>}
    {chosen&&<p class="field-help">{t('If the main radio is only cut off, for example its cable or Wi-Fi, it may keep running the network until zeesm reaches it again; zeesm then stops it at once. Moving back is up to you.')}</p>}
    {chosen&&<p class="field-help">{t('If the latest snapshot cannot fully restore some Zigbee 4.0 devices, zeesm does not switch by itself. A switch then needs a request through the API or MCP that accepts those devices, and they may need pairing again.')}</p>}
  </>;
}
/** Card notice while the network runs on its backup radio, with Move back after the standard question. */
export function BackupNotice({network,canMove,act}:{network:Json;canMove:boolean;act:(target:Json,action:string,args:Json,revision?:string)=>Promise<boolean>}) {
  const run=network.on_backup;
  const [asking,setAsking]=useState(false),[stopping,setStopping]=useState(false),[busy,setBusy]=useState(false),[error,setError]=useState('');
  async function submit(){
    setBusy(true);setError('');
    try{await command({kind:'network',id:network.id},'network.move_back',{},network.revision,120000)}
    catch(e){setError((e as Error).message)}finally{setBusy(false)}
  }
  // Moving back saves the final state at Stop, then restores it onto the main radio.
  useEffect(()=>{if(stopping&&network.state==='stopped'&&!network.lifecycle_operation){setStopping(false);void submit()}},[stopping,network.state,network.lifecycle_operation,network.revision]);
  if(!run)return null;
  const backup=network.coordinator_name||t('Unknown radio');
  const ready=['released','stopped'].includes(run.main_radio);
  const mainText:Record<string,string>={
    unreachable:t('The main radio has not answered since. As soon as it does, zeesm stops its copy of the network.'),
    stopped:t('The main radio answers again. zeesm stopped its older copy of the network; moving back replaces it.'),
    released:t('The main radio answers again and no longer runs the network. You can move the network back.'),
    other_network:t('The main radio now holds a different Zigbee network, so moving back is unavailable.'),
  };
  async function moveBack(){
    setAsking(false);
    if(network.state==='stopped'){void submit();return}
    setError('');
    if(await act({kind:'network',id:network.id},'network.stop',{},network.revision))setStopping(true);
  }
  const working=busy||stopping||!!network.lifecycle_operation;
  return <section class="backup-notice" role="status" aria-label={t('Backup radio')}>
    <p><strong>{t('Running on its backup radio {backup}',{backup})}</strong>{' '}{t('since {time}, because the main radio stopped responding.',{time:formatDate(run.since,'datetime')})}</p>
    <p>{mainText[run.main_radio]}</p>
    {run.address==='changed'&&<p>{t('The backup radio uses its own address. If some devices stop reporting, pair them again.')}</p>}
    {run.address==='taken_over'&&<p>{t('The backup radio took over this network\'s address, so devices reconnect by themselves.')}</p>}
    {canMove&&<div class="actions"><button disabled={!ready||working} onClick={()=>setAsking(true)}>{t('Move back to the main radio')}</button></div>}
    {canMove&&asking&&<ConfirmDialog title={t('Move {network} back to the main radio?',{network:network.name})} description={t('zeesm stops the network briefly, saves its current state, replaces the older copy on the main radio with it, starts the network there and erases the backup radio so it is ready again. This cannot be undone.')} confirmLabel={t('Move back')} onConfirm={()=>void moveBack()} onCancel={()=>setAsking(false)}>
      {run.address==='changed'&&<p>{t('Devices then use the main radio\'s address again; some may need pairing again.')}</p>}
    </ConfirmDialog>}
    {error&&<p role="alert">{error}</p>}
  </section>;
}
export function progressText(stage:string):string {
  const text:Record<string,string>={switching_to_backup:t('Switching to the backup radio'),moving_back:t('Moving back to the main radio'),capturing_checkpoint:t('Capturing the recovery checkpoint'),saving_checkpoint:t('Saving the recovery checkpoint')};
  return text[stage]||stage.replaceAll('_',' ');
}
