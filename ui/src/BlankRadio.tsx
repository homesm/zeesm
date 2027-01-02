import {useEffect,useState} from 'preact/hooks';
import {command,type Json} from './api';
import {ConfirmDialog} from './ConfirmDialog';
import {t,tn} from './i18n';

// Start found the network's radio blank, holding an older copy of the network from before it
// moved away, or holding another Zigbee network: restore the last backup, overwrite the other
// network with it, or start a fresh network on this record, in place on the network card. The
// gateway reports which choices it can carry out.
function unavailable(reason:string):string{
  const text:Record<string,string>={
    checkpoint_missing:t('No recovery checkpoint of this network was saved on this gateway.'),
    checkpoint_stale:t('The last recovery checkpoint is out of date: the network ran after it was saved.'),
    restore_incompatible:t('The last recovery checkpoint belongs to another radio.'),
    firmware_changed:t('The last recovery checkpoint was taken with other radio firmware, which this radio cannot take.'),
    native_security_unsupported:t('The last recovery checkpoint holds security settings this radio cannot take.'),
    coordinator_inspection_failed:t('The radio could not be checked.'),
    security_restore_unavailable:t('This radio driver cannot restore a backup.'),
    formation_unavailable:t('This radio driver cannot create networks.'),
    erase_unavailable:t('This radio driver cannot erase the network the radio holds.'),
    migration_unsupported:t('A backup cannot be written onto this radio type. Z-Stack, EmberZNet, ZigbeeHostStack, deCONZ and ESPZB radios take one.'),
    coordinator_not_blank:t('A fresh network needs a radio without a network.'),
  };
  return text[reason]||reason;
}
// Refusals a restore returns until the user accepts what they name, on the Backups screen.
const REVIEWS=['firmware_changed','radio_changed','radio_type_changed','checkpoint_incomplete'];
/** One coordinator identity as another reports it: addresses compare without regard to case. */
export function sameIdentity(a:Json|null|undefined,b:Json|null|undefined):boolean{
  return !!a&&!!b&&Number(a.pan_id)===Number(b.pan_id)&&String(a.coordinator_ieee).toLowerCase()===String(b.coordinator_ieee).toLowerCase()&&String(a.extended_pan_id).toLowerCase()===String(b.extended_pan_id).toLowerCase();
}
export const panId=(pan:number)=>'0x'+Number(pan).toString(16).padStart(4,'0');
export default function BlankRadio({network,networks,operations,canManage,canBackup,act,openBackups,onOverwrite}:{network:Json;networks:Json[];operations:Json[];canManage:boolean;canBackup:boolean;act:(target:Json,action:string,args:Json,revision?:string)=>Promise<boolean>;openBackups:()=>void;onOverwrite:(receipt:Json)=>void}){
  // The radio may hold an older copy of the network, from before it moved away, which the
  // restore replaces, or another Zigbee network, which the restore erases once asked to.
  const choices=network.blank_radio,checkpoint=choices.checkpoint,archive=choices.archive,fresh=choices.create_new,outdated=!!choices.outdated_copy;
  const other:Json|null=choices.other_network??null;
  // A network of this gateway gives the radio up on the Backups screen, keeping its own backup.
  const holder:Json|undefined=other?networks.find(n=>n.id!==network.id&&sameIdentity(n.coordinator_identity,other)):undefined;
  const [asking,setAsking]=useState<'restore'|'fresh'|'overwrite'|null>(null),[busy,setBusy]=useState(false),[error,setError]=useState('');
  // The overwrite this card sent, as the operation stream reports it once it has.
  const [sent,setSent]=useState<Json|null>(null);
  const overwriting:Json|null=sent?operations.find(o=>o.operation_id===sent.operation_id)??sent:null;
  const status=String(overwriting?.status||''),reviewed=status==='failed'&&REVIEWS.includes(overwriting?.error?.code);
  useEffect(()=>{if(reviewed)openBackups()},[reviewed]);
  // A restore that needs a decision first (other firmware, devices it cannot restore completely,
  // a host-stack network moving to another radio) is reviewed on the Backups screen.
  function restore(){if(checkpoint.available&&!checkpoint.confirmation)setAsking('restore');else openBackups()}
  async function startFresh(){setAsking(null);setBusy(true);setError('');
    try{await command({kind:'network',id:network.id},'network.create',{channel:network.channel,replace_network:true},network.revision,120000)}
    catch(e){setError((e as Error).message)}finally{setBusy(false)}}
  // The request names the network exactly as the radio reported it, so a radio swapped since is
  // refused instead of erased.
  async function overwrite(){setAsking(null);setBusy(true);setError('');setSent(null);
    try{const receipt=await command({kind:'network',id:network.id},'network.recover',{erase_other_network:{coordinator_ieee:other!.coordinator_ieee,extended_pan_id:other!.extended_pan_id,pan_id:other!.pan_id}},network.revision,120000);setSent(receipt);onOverwrite(receipt)}
    catch(e){setError((e as Error).message)}finally{setBusy(false)}}
  const confirmation=checkpoint.confirmation&&<p class="field-help">{checkpoint.confirmation==='firmware_changed'?t('The last backup was taken with other radio firmware; review the change before it is restored.'):['radio_changed','radio_type_changed'].includes(checkpoint.confirmation)?t('The last backup was taken on another radio; review moving the network to this radio before it is restored.'):t('Some Zigbee 4.0 devices cannot be restored completely; review them before the rest is restored.')}</p>;
  const details=<details><summary>{t('Technical details')}</summary><p>{network.error}</p></details>;
  if(other){
    const running=['queued','running'].includes(status),failed=!!overwriting&&!running&&status!=='succeeded'&&!reviewed;
    return <section class="blank-radio" role="group" aria-label={t('Radio with another Zigbee network')}>
      <p>{t('The radio holds a different Zigbee network than the one saved for {network}, so zeesm did not start it and changed nothing on the radio.',{network:network.name})}</p>
      <dl aria-label={t('Network on the radio')}>
        {holder&&<><dt>{t('Network')}</dt><dd>{holder.name}</dd></>}
        <dt>{t('PAN ID')}</dt><dd>{panId(other.pan_id)}</dd>
        <dt>{t('Extended PAN')}</dt><dd>{other.extended_pan_id}</dd>
        <dt>{t('Radio address')}</dt><dd>{other.coordinator_ieee}</dd>
      </dl>
      <p class="field-help">{holder?t('{other} is a network of this gateway. Under Backups, {network} can take this radio from it, and {other} keeps its last backup.',{other:holder.name,network:network.name}):t('If the wrong radio is connected, connect the right one or assign it in the network settings. To run {network} on this radio instead, overwrite the radio: zeesm erases the network it holds and writes the last backup of {network} onto it.',{network:network.name})}</p>
      {!checkpoint.available&&<p class="field-help">{unavailable(checkpoint.reason)}</p>}
      {!holder&&confirmation}
      <div class="actions">
        {holder?<button class="primary" disabled={!canManage||!canBackup} onClick={openBackups}>{t('Review in Backups')}</button>
          :checkpoint.available&&<button class="primary" disabled={!canManage||!canBackup||busy||running} onClick={()=>setAsking('overwrite')}>{t('Overwrite the radio')}</button>}
      </div>
      {asking==='overwrite'&&<ConfirmDialog title={t('Overwrite the radio with {network}?',{network:network.name})} description={t('zeesm erases the Zigbee network the radio holds now (PAN ID {pan}, extended PAN ID {extended}) and writes the last backup of {network} onto the radio, then starts {network}. No backup of the erased network is kept, and its devices lose their coordinator. The devices of {network} stay paired.',{pan:panId(other.pan_id),extended:other.extended_pan_id,network:network.name})} confirmLabel={t('Overwrite the radio')} onConfirm={()=>void overwrite()} onCancel={()=>setAsking(null)}/>}
      {(busy||running)&&<p role="status">{t('Overwriting the radio…')}{overwriting?.progress?' · '+String(overwriting.progress.stage).replaceAll('_',' '):''}</p>}
      {status==='succeeded'&&<p role="status">{t('The radio holds {network} now. Starting it…',{network:network.name})}</p>}
      {failed&&<p role="alert">{overwriting?.error?.message||status}</p>}
      {error&&<p role="alert">{error}</p>}
      {details}
    </section>;
  }
  const canRestore=checkpoint.available||archive.available;
  return <section class="blank-radio" role="group" aria-label={outdated?t('Radio with an older copy of the network'):t('Radio without a network')}>
    <p>{outdated?t('This radio holds an older copy of this network, from before the network moved to another radio, so zeesm does not start it. Move the network here from its last backup, which replaces the older copy.'):t('This radio has no network. Restore the last backup, or start a fresh network here.')}</p>
    {!checkpoint.available&&<p class="field-help">{unavailable(checkpoint.reason)}{archive.available?' '+t('You can restore an exported backup file instead.'):''}</p>}
    {confirmation}
    {!fresh.available&&<p class="field-help">{unavailable(fresh.reason)}</p>}
    <div class="actions">
      {canRestore&&<button class="primary" disabled={!canBackup||busy} onClick={checkpoint.available?restore:openBackups}>{checkpoint.available?t('Restore the last backup'):t('Restore a backup file')}</button>}
      {fresh.available&&<button disabled={!canManage||busy} onClick={()=>setAsking('fresh')}>{t('Start a fresh network')}</button>}
    </div>
    {asking==='restore'&&<ConfirmDialog title={t('Restore the last backup of {network}?',{network:network.name})} description={outdated?t('zeesm erases the older copy of this network on the radio and writes its last recovery checkpoint there. Devices stay paired, and the network stays stopped until you start it.'):t('zeesm writes the last recovery checkpoint of this network onto the radio. Devices stay paired, and the network stays stopped until you start it.')} confirmLabel={t('Restore the last backup')} onConfirm={()=>{setAsking(null);void act({kind:'network',id:network.id},'network.recover',{},network.revision)}} onCancel={()=>setAsking(null)}/>}
    {asking==='fresh'&&<ConfirmDialog title={t('Start a fresh network?')} description={`${choices.devices>0?tn(choices.devices,'A fresh network gets new security keys. Your {count} device will need to pair again; it keeps its name and settings when you pair it.','A fresh network gets new security keys. Your {count} devices will need to pair again; they keep their names and settings when you pair them.'):t('A fresh network gets new security keys.')} ${t('Bindings and scenes are removed and groups lose their members. Backups of the old network are kept.')}`} confirmLabel={t('Start a fresh network')} onConfirm={()=>void startFresh()} onCancel={()=>setAsking(null)}/>}
    {busy&&<p role="status">{t('Starting a fresh network…')}</p>}
    {error&&<p role="alert">{error}</p>}
    {details}
  </section>;
}
