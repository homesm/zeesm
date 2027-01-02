import {useState} from 'preact/hooks';
import {api,command,type Json} from './api';
import {sha256Digest} from './plainHttp';
import {ConfirmDialog} from './ConfirmDialog';
import {t,tn,formatDate} from './i18n';

// Why an import or a move cannot go ahead, in plain words; the codes come from the gateway's check.
export function refusalText(code:string):string{
  const text:Record<string,string>={
    coordinator_not_blank:t('The radio holds another Zigbee network. Use a radio without a network, or create a network on this one to erase it first.'),
    migration_unsupported:t('A backup cannot be written onto this radio type. Z-Stack, EmberZNet, ZigbeeHostStack, deCONZ and ESPZB radios take one.'),
    restore_incompatible:t('This radio\'s firmware cannot take a backup. Z-Stack radios need Z-Stack 3.x.0, deCONZ radios firmware that reports its frame counter, and ESPZB radios firmware with backup and restore.'),
    backup_time_unknown:t('The backup does not say when it was written, so its frame counters cannot be raised safely. Take a new backup.'),
    backup_time_in_future:t('The backup was written in the future by this gateway\'s clock. Check the clocks and take a new backup.'),
    backup_counters_unknown:t('The application that wrote this backup does not record the radio\'s current frame counters, so the network cannot continue safely from it.'),
    counter_range_exhausted:t('The backup is too old to continue from safely. Take a new backup.'),
    address_unavailable:t('The radio cannot take the network\'s coordinator address. An EmberZNet radio needs firmware with the rewritable address token.'),
    coordinator_backup_missing:t('The Zigbee2MQTT folder has no coordinator_backup.json, so its network can only be taken over from the radio Zigbee2MQTT used. Let Zigbee2MQTT write its coordinator backup, or use that radio.'),
  };
  return text[code]||code;
}
// What a restore onto another radio leaves behind, as the gateway reports it before writing.
export function LeftOut({left}:{left:Json|null|undefined}){
  if(!left)return null;
  const items:string[]=[];
  if(left.children_rejoin)items.push(tn(left.children_rejoin,'{count} device that used the coordinator as its parent rejoins by itself when it next wakes up.','{count} devices that used the coordinator as their parent rejoin by themselves when they next wake up.'));
  if(left.addresses_learned?.length)items.push(tn(left.addresses_learned.length,'{count} device keeps its keys and gets its network address when it is next heard.','{count} devices keep their keys and get their network address when they are next heard.'));
  if(left.zigbee4_devices?.length)items.push(tn(left.zigbee4_devices.length,'{count} Zigbee 4.0 device may need to pair again.','{count} Zigbee 4.0 devices may need to pair again.'));
  if(left.hashed_trust_center_key)items.push(t('Devices whose own link key came from the EmberZNet hashed key keep working; a later trust-center rejoin may need pairing again.'));
  if(left.roles_assumed)items.push(tn(left.roles_assumed,'{count} device counts as a router or end device by its parent until it is heard again.','{count} devices count as routers or end devices by their parent until they are heard again.'));
  if(left.link_keys_dropped?.length)items.push(tn(left.link_keys_dropped.length,'{count} device with its own link key keeps working with the network key; a later trust-center rejoin may need pairing again.','{count} devices with their own link key keep working with the network key; a later trust-center rejoin may need pairing again.'));
  if(left.source_without_device_tables)items.push(t('The old radio does not report its device tables, so the new radio learns routers as it hears them and devices that used the coordinator as their parent rejoin.'));
  return items.length?<ul class="left-out">{items.map(i=><li key={i}>{i}</li>)}</ul>:null;
}
// What a Zigbee2MQTT data directory adds to the check: names, interviews, groups and reporting,
// and what stays behind.
function Zigbee2mqtt({summary}:{summary:Json|null|undefined}){
  if(!summary)return null;
  const left=summary.left_out,items:string[]=[];
  if(left.not_described)items.push(tn(left.not_described,'{count} device has no completed interview in Zigbee2MQTT and is interviewed again.','{count} devices have no completed interview in Zigbee2MQTT and are interviewed again.'));
  if(left.green_power)items.push(tn(left.green_power,'{count} Green Power device must be paired again.','{count} Green Power devices must be paired again.'));
  if(left.names_refused)items.push(tn(left.names_refused,'{count} name contains control characters or is too long; its device keeps its model name.','{count} names contain control characters or are too long; their devices keep their model names.'));
  if(left.group_members_waiting)items.push(tn(left.group_members_waiting,'{count} group member belongs to a device without an interview; add it to its group once the device is interviewed.','{count} group members belong to devices without an interview; add them to their groups once the devices are interviewed.'));
  return <div role="group" aria-label={t('From Zigbee2MQTT')}>
    <dl>
      <dt>{t('Files read')}</dt><dd>{summary.files.join(', ')}</dd>
      <dt>{t('Devices with their interview')}</dt><dd>{t('{described} of {devices}',{described:summary.described,devices:summary.devices})}</dd>
      <dt>{t('Names')}</dt><dd>{tn(summary.named,'{count} device name','{count} device names')}</dd>
      <dt>{t('Groups')}</dt><dd>{tn(summary.groups,'{count} group','{count} groups')} · {tn(summary.group_members,'{count} member','{count} members')}</dd>
      <dt>{t('Reporting')}</dt><dd>{tn(summary.configured_reportings,'{count} reporting configuration','{count} reporting configurations')}</dd>
      {summary.home_assistant&&<><dt>{t('Home Assistant entities')}</dt><dd>{tn(summary.home_assistant_identities,'{count} device keeps its entities','{count} devices keep their entities')}</dd></>}
    </dl>
    {items.length>0&&<ul class="left-out">{items.map(i=><li key={i}>{i}</li>)}</ul>}
    {summary.default_network_key&&<p role="note">{t('This network uses the example network key from Zigbee2MQTT\'s documentation, which anyone can look up. Change the network key when the radio allows it, or pair the devices into a new network.')}</p>}
    {summary.base_topic&&<p class="field-help">{t('Zigbee2MQTT published under the MQTT topic {topic}. MQTT clients keep working when this network uses it as its MQTT topic prefix (Configuration → Connectors).',{topic:summary.base_topic})}</p>}
  </div>;
}
// Follows an operation to its outcome within its 120-second deadline and a little more.
export async function outcome(receipt:Json):Promise<Json>{
  const until=Date.now()+125000;
  while(Date.now()<until){
    const op=await api('operations/'+receipt.operation_id);
    if(!['queued','running'].includes(op.status))return op;
    await new Promise(resolve=>setTimeout(resolve,300));
  }
  throw Error(t('The operation remains pending. Check Operations before sending it again.'));
}
// Bringing a network over from Zigbee2MQTT or ZHA: the gateway checks the file and the radio
// first and writes the radio only after the person confirms the other application stopped.
// Embedded in the setup guide, the network is started in the guide's own next step.
export default function CoordinatorImport({network,canManage,act,embedded=false}:{network:Json;canManage:boolean;act:(target:Json,action:string,args:Json,revision?:string)=>Promise<boolean>;embedded?:boolean}){
  // The input the check read: an uploaded file or a folder on the gateway.
  const [input,setInput]=useState<Json|null>(null),[folder,setFolder]=useState(''),[check,setCheck]=useState<Json|null>(null),[retired,setRetired]=useState(false);
  const [asking,setAsking]=useState(false),[busy,setBusy]=useState(false),[error,setError]=useState(''),[done,setDone]=useState<Json|null>(null);
  const run=async(args:Json)=>outcome(await command({kind:'network',id:network.id},'backup.import_coordinator',args,network.revision,120000));
  async function checked(source:Json){
    const op=await run({...source,check_only:true});
    if(op.status!=='succeeded')throw Error(op.error?.message||t('The backup could not be checked.'));
    setInput(source);setCheck(op.result.preflight);
  }
  async function choose(file:File|undefined){
    setInput(null);setCheck(null);setDone(null);setError('');if(!file)return;setBusy(true);
    try{
      const archive=/\.zip$/i.test(file.name);
      if(archive&&file.size>32*1024*1024)throw Error(t('Zigbee2MQTT archives are at most 32 MiB.'));
      if(!archive&&file.size>4*1024*1024)throw Error(t('Coordinator backups are at most 4 MiB.'));
      const bytes=await file.arrayBuffer(),digest=await sha256Digest(bytes);
      const sha256=Array.from(new Uint8Array(digest),b=>b.toString(16).padStart(2,'0')).join('');
      const staged=await api('artifacts',{method:'POST',body:bytes,headers:{'Content-Type':'application/octet-stream','X-Zeesm-Artifact-Kind':'backup_import','X-Zeesm-Artifact-Length':String(file.size),'X-Zeesm-Artifact-Sha256':sha256}});
      await checked({artifact_id:staged.artifact_id});
    }catch(e){setError((e as Error).message)}finally{setBusy(false)}
  }
  async function checkFolder(){
    setInput(null);setCheck(null);setDone(null);setError('');setBusy(true);
    try{await checked({path:folder.trim()})}catch(e){setError((e as Error).message)}finally{setBusy(false)}
  }
  async function confirm(){
    setAsking(false);setBusy(true);setError('');
    try{const op=await run({...input,source_retired:true});if(op.status!=='succeeded')throw Error(op.error?.message||op.status);setDone(op.result)}
    catch(e){setError((e as Error).message)}finally{setBusy(false)}
  }
  const p=check,holds=p?.radio?.holds;
  return <section aria-label={t('Import from Zigbee2MQTT or ZHA')} class="confirmation">
    <h3>{t('Import from Zigbee2MQTT or ZHA')}</h3>
    <p>{t('Bring a network over with its coordinator backup: coordinator_backup.json from Zigbee2MQTT, or the backup ZHA downloads. Devices stay paired.')}</p>
    <p>{t('From Zigbee2MQTT, the whole data folder also brings device names, groups and interviews: upload the archive its backup download makes, or name the folder on this gateway.')}</p>
    <label>{t('Backup file or Zigbee2MQTT archive')} <input type="file" accept=".json,.zip,application/json,application/zip" disabled={busy||!canManage} onChange={e=>void choose((e.currentTarget as HTMLInputElement).files?.[0])}/></label>
    <form class="import-folder" onSubmit={e=>{e.preventDefault();void checkFolder()}}>
      <label>{t('Zigbee2MQTT data folder on this gateway')} <input value={folder} placeholder="/opt/zigbee2mqtt/data" disabled={busy||!canManage} onInput={e=>setFolder(e.currentTarget.value)}/></label>
      <button disabled={busy||!canManage||!folder.trim()}>{t('Check folder')}</button>
    </form>
    {busy&&<p role="status">{t('Checking the backup and the radio…')}</p>}
    {p&&!done&&<div role="group" aria-label={t('Backup check')}>
      <dl>
        <dt>{t('Written by')}</dt><dd>{p.source}{p.created_at?' · '+formatDate(p.created_at):''}</dd>
        <dt>{t('Network')}</dt><dd>{t('Channel {channel}, PAN ID {pan}',{channel:p.channel,pan:'0x'+Number(p.pan_id).toString(16).padStart(4,'0')})}</dd>
        <dt>{t('Devices')}</dt><dd>{tn(p.devices,'{count} device','{count} devices')}</dd>
      </dl>
      <Zigbee2mqtt summary={p.zigbee2mqtt}/>
      {p.importable?<>
        <p>{holds==='this_network'?t('This radio already runs this network. It is only read, nothing is written to it.'):t('This radio has no network. The backup is written onto it.')}</p>
        {p.address_written&&<p>{t('The radio takes the network\'s coordinator address {address}, so devices keep their trust center.',{address:p.coordinator_ieee})}</p>}
        <LeftOut left={p.left_out}/>
        <p class="field-help">{p.zigbee2mqtt?t('Devices that Zigbee2MQTT interviewed work at once with their names. Their records are completed when they are next heard: routers when the network starts, battery devices when they wake up.'):t('Devices appear as waiting for their interview. Routers are interviewed when the network starts; battery devices when they next wake up.')}</p>
        <label class="check-label"><input type="checkbox" checked={retired} onChange={e=>setRetired(e.currentTarget.checked)}/>{t('Zigbee2MQTT or ZHA no longer runs this network, and will not run it again')}</label>
        <div class="actions"><button class="primary" disabled={!retired||busy||!canManage} onClick={()=>setAsking(true)}>{t('Import backup')}</button></div>
      </>:<p role="alert">{refusalText(p.refusal)}</p>}
    </div>}
    {done&&<article aria-label={t('Import outcome')}>
      <p role="status">{done.radio_written?t('Imported. The radio holds the network and its security state was read back and verified.'):t('Imported. The network on the radio was read and taken over without writing to it.')}</p>
      {network.state==='stopped'&&!embedded&&<button class="primary" disabled={!canManage} onClick={()=>act({kind:'network',id:network.id},'network.start',{},network.revision)}>{t('Start network')}</button>}
    </article>}
    {asking&&<ConfirmDialog title={t('Import this backup into {network}?',{network:network.name})} description={t('This gateway takes over the network from the backup. Never start Zigbee2MQTT or ZHA with this network again: two coordinators running one network make devices drop off.')} confirmLabel={t('Import backup')} onConfirm={()=>void confirm()} onCancel={()=>setAsking(false)}/>}
    {error&&<p role="alert">{error}</p>}
  </section>;
}
