import {useState} from 'preact/hooks';
import {api,command,type Json} from './api';
import {sha256Digest} from './plainHttp';
import {outcome} from './CoordinatorImport';
import {t,tn} from './i18n';

// What Home Assistant's registries say about this network's ZHA devices: the gateway checks
// them first; importing keeps the entity IDs and areas for MQTT discovery and names devices that
// have no name of their own. Nothing is sent to a radio, so no question is asked.
export default function HomeAssistantIdentities({network,canManage}:{network:Json;canManage:boolean}){
  const [input,setInput]=useState<Json|null>(null),[folder,setFolder]=useState(''),[check,setCheck]=useState<Json|null>(null);
  const [busy,setBusy]=useState(false),[error,setError]=useState(''),[done,setDone]=useState<Json|null>(null);
  const run=async(args:Json)=>outcome(await command({kind:'network',id:network.id},'backup.import_identities',args,network.revision,120000));
  async function checked(source:Json){
    const op=await run({...source,check_only:true});
    if(op.status!=='succeeded')throw Error(op.error?.message||t('Home Assistant\'s records could not be checked.'));
    setInput(source);setCheck(op.result.home_assistant);
  }
  async function choose(file:File|undefined){
    setInput(null);setCheck(null);setDone(null);setError('');if(!file)return;setBusy(true);
    try{
      if(file.size>32*1024*1024)throw Error(t('Archives of Home Assistant\'s records are at most 32 MiB.'));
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
  async function apply(){
    setBusy(true);setError('');
    try{const op=await run({...input});if(op.status!=='succeeded')throw Error(op.error?.message||op.status);setDone(op.result.home_assistant)}
    catch(e){setError((e as Error).message)}finally{setBusy(false)}
  }
  const r=done||check,left=r?.left_out,items:string[]=[];
  if(left){
    if(r.names_kept)items.push(tn(r.names_kept,'{count} device keeps the name it has here.','{count} devices keep the names they have here.'));
    if(left.devices_elsewhere)items.push(tn(left.devices_elsewhere,'{count} ZHA device is not in this network.','{count} ZHA devices are not in this network.'));
    if(left.entities_unrecognized+left.entities_other_domains)items.push(tn(left.entities_unrecognized+left.entities_other_domains,'{count} entity has no counterpart that this gateway publishes.','{count} entities have no counterpart that this gateway publishes.'));
    if(left.entities_over_limit)items.push(tn(left.entities_over_limit,'{count} entity is beyond the 128 kept for each device.','{count} entities are beyond the 128 kept for each device.'));
    if(left.names_refused)items.push(tn(left.names_refused,'{count} Home Assistant name contains control characters or is too long; its device keeps its name here.','{count} Home Assistant names contain control characters or are too long; their devices keep their names here.'));
    if(left.areas_unknown)items.push(tn(left.areas_unknown,'{count} device is in an area the records do not name. Include core.area_registry to keep it.','{count} devices are in areas the records do not name. Include core.area_registry to keep them.'));
    if(r.aliases_not_carried)items.push(tn(r.aliases_not_carried,'{count} entity has voice assistant aliases, which Home Assistant does not take over MQTT. Add them again in Home Assistant.','{count} entities have voice assistant aliases, which Home Assistant does not take over MQTT. Add them again in Home Assistant.'));
  }
  return <section aria-label={t('Keep Home Assistant entities from ZHA')} class="confirmation">
    <h3>{t('Keep Home Assistant entities from ZHA')}</h3>
    <p>{t('Home Assistant keeps the names, areas and entity IDs of the devices ZHA presented. Import its records so that this network\'s devices get the same entity IDs and areas over MQTT, and devices without a name of their own take the name you gave them in Home Assistant.')}</p>
    <p class="field-help">{t('Remove the ZHA integration in Home Assistant before the MQTT connector publishes these devices: an entity ID that ZHA still holds gets a number added.')}</p>
    <label>{t('Archive of Home Assistant\'s .storage folder')} <input type="file" accept=".zip,application/zip" disabled={busy||!canManage} onChange={e=>void choose((e.currentTarget as HTMLInputElement).files?.[0])}/></label>
    <form class="import-folder" onSubmit={e=>{e.preventDefault();void checkFolder()}}>
      <label>{t('Home Assistant .storage folder on this gateway')} <input value={folder} placeholder="/config/.storage" disabled={busy||!canManage} onInput={e=>setFolder(e.currentTarget.value)}/></label>
      <button disabled={busy||!canManage||!folder.trim()}>{t('Check folder')}</button>
    </form>
    {busy&&<p role="status">{t('Checking Home Assistant\'s records…')}</p>}
    {r&&<div role="group" aria-label={t('Home Assistant records')}>
      <dl>
        <dt>{t('ZHA devices in this network')}</dt><dd>{t('{matched} of {devices}',{matched:r.matched,devices:r.devices})}</dd>
        <dt>{t('Names')}</dt><dd>{tn(r.names,'{count} device takes its Home Assistant name','{count} devices take their Home Assistant names')}</dd>
        <dt>{t('Areas')}</dt><dd>{tn(r.areas,'{count} device keeps its area','{count} devices keep their areas')}</dd>
        <dt>{t('Entity IDs')}</dt><dd>{tn(r.entities,'{count} entity ID','{count} entity IDs')}</dd>
      </dl>
      {items.length>0&&<ul class="left-out">{items.map(i=><li key={i}>{i}</li>)}</ul>}
      {!done&&<div class="actions"><button class="primary" disabled={busy||!canManage||!input} onClick={()=>void apply()}>{t('Import Home Assistant records')}</button></div>}
    </div>}
    {done&&<p role="status">{t('Imported. The MQTT connector publishes the devices again with these entity IDs and areas.')}</p>}
    {error&&<p role="alert">{error}</p>}
  </section>;
}
