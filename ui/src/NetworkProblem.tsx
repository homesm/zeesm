import type {ComponentChildren} from 'preact';
import {useEffect,useState} from 'preact/hooks';
import {api,command,type Json} from './api';
import {ConfirmDialog} from './ConfirmDialog';
import {t} from './i18n';

type Act=(target:Json,action:string,args:Json,revision?:string)=>Promise<boolean>;
/** The operation a network waits on (`lifecycle_operation`): from the shared operation stream,
 * or read once when the page has not seen it, such as after a reload. */
export function useLifecycleOperation(network:Json,operations:Json[]):{operation:Json|null;error:string} {
  const id:string|undefined=network.lifecycle_operation||undefined;
  const known=id?operations.find(o=>o.operation_id===id):undefined;
  const [read,setRead]=useState<{id:string;operation:Json|null;error:string}|null>(null);
  useEffect(()=>{
    if(!id||known)return;
    const c=new AbortController();
    api('operations/'+id,{signal:c.signal}).then(operation=>setRead({id,operation,error:''}))
      .catch(e=>{if(!c.signal.aborted)setRead({id,operation:null,error:(e as Error).message})});
    return()=>c.abort();
  },[id,!!known]);
  if(!id)return {operation:null,error:''};
  if(known)return {operation:known,error:''};
  return read?.id===id?{operation:read.operation,error:read.error}:{operation:null,error:''};
}
/** A restore that wrote to the radio but could not confirm the result: the network stays stopped
 * until a recovery request reads the radio back. */
export const unresolvedRestore=(operation:Json|null)=>operation?.status==='unknown'&&operation.error?.code==='restore_unresolved';
// The gateway's own words stay available under Technical details.
function Details({network}:{network:Json}){
  return network.error?<details><summary>{t('Technical details')}</summary><p>{network.error}</p></details>:null;
}
/** What went wrong with a network's radio, in plain words, and the way back. The blank-radio
 * choices, a never-created network, a host-stack radio change and lost connections that are
 * still being retried have their own notices on the card. */
export default function NetworkProblem({network,operations,canManage,canBackup,checkRadio,edit,act}:{network:Json;operations:Json[];canManage:boolean;canBackup:boolean;checkRadio?:()=>void;edit?:()=>void;act:Act}){
  const {operation,error}=useLifecycleOperation(network,operations);
  const [asking,setAsking]=useState<'check'|'fresh'|'erase'|null>(null);
  // A fresh network asked for here: when the radio still holds another network, the owner is
  // asked once more before it is erased.
  const [fresh,setFresh]=useState<string|null>(null),[freshError,setFreshError]=useState('');
  const freshOperation=fresh?operations.find(o=>o.operation_id===fresh):undefined;
  const occupied=freshOperation?.status==='failed'&&freshOperation.error?.code==='coordinator_not_blank';
  useEffect(()=>{if(occupied)setAsking('erase')},[occupied]);
  async function startFresh(erase:boolean){
    setAsking(null);setFreshError('');
    try{const receipt=await command({kind:'network',id:network.id},'network.create',{channel:network.channel,replace_network:true,...(erase?{erase_existing:true}:{})},network.revision,120000);setFresh(receipt.operation_id)}
    catch(e){setFreshError((e as Error).message)}
  }
  const radio=checkRadio&&<button onClick={checkRadio}>{t('Check the radio')}</button>;
  const settings=edit&&<button onClick={edit}>{t('Edit network')}</button>;
  // An unfinished restore never leaves the owner stuck: the restore is checked again against the
  // radio as configured now, the settings stay editable, and a fresh network ends the restore.
  if(unresolvedRestore(operation))return <div role="alert" class="network-error" aria-label={t('Unfinished restore')}>
    <p>{t('A restore onto the radio did not finish, so zeesm cannot tell what the radio holds now. The network stays stopped until the restore is checked.')}</p>
    <p>{t('If the radio or its address changed, correct the radio settings first. You can also start a fresh network instead; the unfinished restore then ends.')}</p>
    <div class="actions">
      {canManage&&canBackup&&<button class="primary" onClick={()=>setAsking('check')}>{t('Check the restore')}</button>}
      {radio}{settings}
      {canManage&&<button onClick={()=>setAsking('fresh')}>{t('Start a fresh network')}</button>}
    </div>
    {!(canManage&&canBackup)&&<p>{t('Checking the restore needs network management and backup permissions.')}</p>}
    <Details network={network}/>
    {asking==='check'&&<ConfirmDialog title={t('Check the restore of {network}?',{network:network.name})} description={t('zeesm reads the radio back and finishes the restore it started, from the same backup. Devices stay paired, and the network stays stopped until you start it.')} confirmLabel={t('Check the restore')} onConfirm={()=>{setAsking(null);void act({kind:'network',id:network.id},'network.recover',{},network.revision)}} onCancel={()=>setAsking(null)}/>}
    {asking==='fresh'&&<ConfirmDialog title={t('Start a fresh network?')} description={`${t('A fresh network gets new security keys.')} ${t('Bindings and scenes are removed and groups lose their members. Backups of the old network are kept.')}`} confirmLabel={t('Start a fresh network')} onConfirm={()=>void startFresh(false)} onCancel={()=>setAsking(null)}/>}
    {asking==='erase'&&<ConfirmDialog title={t('Erase the coordinator?')} description={t('The other Zigbee network is erased from {coordinator}, and its devices will need to be paired again. This cannot be undone.',{coordinator:network.coordinator_name||network.name})} confirmLabel={t('Erase the coordinator and create the network')} onConfirm={()=>void startFresh(true)} onCancel={()=>{setAsking(null);setFresh(null)}}/>}
    {freshError&&<p role="alert">{freshError}</p>}
  </div>;
  if(error)return <p role="alert">{t('The unfinished operation of this network could not be read: {error}',{error})}</p>;
  // An unfinished creation is resumed from the card's Create button.
  if(operation?.error?.code==='creation_unresolved')return <div role="alert" class="network-error"><p>{t('Creating the network did not finish. Choose Resume creation: zeesm checks the radio and finishes with the same settings.')}</p><Details network={network}/></div>;
  if(!network.error||network.blank_radio)return null;
  const created=Boolean(network.coordinator_identity),code=String(network.diagnostic||'');
  if(code==='blank_radio'||code==='reconnect_stopped')return null;
  if(!created&&['coordinator_check_failed','no_saved_network','blank_radio'].includes(code))return null;
  if(network.backend==='zhs'&&code==='identity_mismatch'&&network.state==='stopped')return null;
  // A lost link that is still being retried is explained by the reconnection notice.
  if(network.reconnect_status&&['connection_failed','connection_lost','coordinator_check_failed'].includes(code))return null;
  const text:Record<string,{say:string;next?:string;actions?:ComponentChildren;settles?:boolean}>={
    connection_failed:{say:t('zeesm cannot reach the radio.'),next:t('Check that the coordinator is powered and connected, and that its address or serial port is right. Then start the network again.'),actions:radio},
    connection_lost:{say:t('zeesm cannot reach the radio.'),next:t('Check that the coordinator is powered and connected, and that its address or serial port is right. Then start the network again.'),actions:radio},
    coordinator_check_failed:{say:t('The radio answered, but zeesm could not read the Zigbee network on it.'),next:t('Check that it runs Zigbee coordinator firmware for its driver; the firmware check shows what it runs.'),actions:radio},
    no_saved_network:{say:t('The radio holds no network.'),next:t('Restore the last backup from Backups, or create the network again.')},
    identity_mismatch:{say:t('The radio holds a different Zigbee network than the one saved for {network}, so zeesm does not use it and changes nothing on it.',{network:network.name}),next:t('If the wrong radio is connected, connect the right one or assign it in the network settings. If you replaced the radio, use one without a network: Start then offers to restore the last backup onto it.'),actions:<>{radio}{settings}</>},
    identity_check_failed:{say:t('zeesm could not compare the radio with the network it saved, because reading its own records failed.'),next:t('Check free disk space and the gateway log, then start the network again.')},
    recovery_failed:{say:t('The radio is connected, but loading the network\'s devices failed.'),next:t('zeesm tries again by itself.'),settles:true},
    settings_failed:{say:t('The radio did not take the requested transmit power, so the network did not start.'),next:t('Clear or change the requested power in the network settings, then start the network again.'),actions:settings},
    input_lost:{say:t('The radio sent more data than zeesm could check in time, so some reports may be missing.'),next:t('zeesm reconnects by itself.'),settles:true},
    resuming_network:{say:t('The radio restarted and is resuming its network.'),next:t('zeesm tries again by itself.'),settles:true},
    backup_switch_failed:{say:t('The radio stopped responding, and switching to the backup radio failed.'),next:t('Start the network to try the main radio again.')},
    migration_required:{say:t('The configuration file gives {network} a radio that cannot take its Zigbee network, so the network stays stopped and nothing is written to that radio.',{network:network.name}),next:t('Assign its previous radio again in the network settings, or a Z-Stack, EmberZNet, ZigbeeHostStack, deCONZ or ESPZB radio, which the network can then move to.'),actions:settings},
  };
  const known=text[code];
  if(!known)return <p role="alert">{network.error}</p>;
  return <div role={known.settles?'status':'alert'} class="network-error">
    <p>{known.say}{known.next&&' '+known.next}</p>
    {known.actions&&<div class="actions">{known.actions}</div>}
    <Details network={network}/>
  </div>;
}
