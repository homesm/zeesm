import {useEffect,useState} from 'preact/hooks';
import {api,ApiError,command,type Json} from './api';
import {sha256Digest} from './plainHttp';
import {ConfirmDialog} from './ConfirmDialog';
import {ManagementOperation} from './ManagementOperation';
import {t,tn} from './i18n';
// The gateway checks the uploaded archive against this gateway first (network, capacity, the
// installed device catalog, the coordinator state) and reports it before anything is restored.
async function checked(network:Json,artifact:string):Promise<Json>{
  const receipt=await command({kind:'network',id:network.id},'backup.restore',{artifact_id:artifact,check_only:true},network.revision,60000);
  const until=Date.now()+65000;
  while(Date.now()<until){
    const op=await api('operations/'+receipt.operation_id);
    if(!['queued','running'].includes(op.status)){if(op.status!=='succeeded')throw Error(op.error?.message||op.status);return op.result}
    await new Promise(resolve=>setTimeout(resolve,300));
  }
  throw Error(t('The operation remains pending. Check Operations before sending it again.'));
}
// Why the gateway cannot open an uploaded archive, in plain words where the reason is known.
function failure(e:unknown):string{
  if(e instanceof ApiError&&e.code==='restore_identity_unconfigured')return t('Restoring a zeesm backup needs the gateway\'s restore key file, which is not set. A gateway administrator sets the Restore key file in Configuration, then you can upload the backup again.');
  return (e as Error).message;
}
/** Restores an encrypted gateway archive into this empty network. With `adopt`, an archive of
 * another network can give this empty network its identity first (the setup guide). */
export default function ArchiveRestore({network,adopt}:{network:Json;adopt?:(network:string)=>Promise<void>}){
  const [artifact,setArtifact]=useState(''),[retired,setRetired]=useState(false),[busy,setBusy]=useState(false),[error,setError]=useState(''),[outcome,setOutcome]=useState<Json|null>(null);
  // The check belongs to the network it was made against.
  const [report,setReport]=useState<{network:string;result:Json}|null>(null),[asking,setAsking]=useState(false);
  async function verify(id:string){const result=await checked(network,id);setReport({network:network.id,result})}
  async function upload(file:File|undefined){
    setArtifact('');setReport(null);setError('');setOutcome(null);if(!file)return;setBusy(true);
    try{
      if(file.size>32*1024*1024)throw Error(t('Archives restored here are limited to 32 MiB; use zeesm backup restore on the gateway for larger ones.'));
      const digest=await sha256Digest(await file.arrayBuffer());
      const sha256=Array.from(new Uint8Array(digest),b=>b.toString(16).padStart(2,'0')).join('');
      const staged=await api('artifacts',{method:'POST',body:file,headers:{'Content-Type':'application/octet-stream','X-Zeesm-Artifact-Kind':'backup_import','X-Zeesm-Artifact-Length':String(file.size),'X-Zeesm-Artifact-Sha256':sha256}});
      setArtifact(staged.artifact_id);
      await verify(staged.artifact_id);
    }catch(e){setError(failure(e))}finally{setBusy(false)}
  }
  // After this network took the archive's identity, the same upload is checked against it.
  useEffect(()=>{
    if(!artifact||!report||report.network===network.id)return;
    setBusy(true);setError('');
    verify(artifact).catch(e=>setError(failure(e))).finally(()=>setBusy(false));
  },[network.id]);
  async function takeArchiveNetwork(id:string){
    setAsking(false);setBusy(true);setError('');
    try{await adopt!(id)}catch(e){setError((e as Error).message);setBusy(false)}
  }
  const current=report&&report.network===network.id?report.result:null,check=current?.preflight,archived:string|undefined=current?.archive?.network_id;
  const missing:string[]=check?.catalog?.missing_profiles||[],mismatch=!!check&&check.network_matches===false;
  return <section aria-label={t('Restore gateway archive')} class="confirmation">
    <h3>{t('Restore gateway archive')}</h3>
    <p>{t('Rebuild this empty network\'s devices, groups, bindings and scenes from an encrypted gateway archive. The gateway decrypts it with the recovery identity configured by its administrator; the private key is never uploaded.')}</p>
    <label>{t('Encrypted archive')} <input type="file" accept=".age,.zeesm-backup,application/octet-stream" disabled={busy} onChange={e=>void upload((e.currentTarget as HTMLInputElement).files?.[0])}/></label>
    {busy&&<p role="status">{artifact?t('Checking the archive…'):t('Uploading archive…')}</p>}
    {check&&<div role="group" aria-label={t('Archive check')}>
      <p>{tn(check.devices,'The archive holds {count} device.','The archive holds {count} devices.')}</p>
      <p>{check.catalog?.same?t('This gateway\'s device catalog is the one the archive was made with.'):t('This gateway\'s device catalog differs from the archive\'s; devices are interpreted with the installed catalog.')}</p>
      {missing.length>0&&<p role="alert">{t('The archive assigns device profiles this gateway\'s catalog does not have: {profiles}. Install a catalog with them first.',{profiles:missing.join(', ')})}</p>}
      {check.conflict&&<p role="alert">{check.conflict}</p>}
      {mismatch&&(adopt&&archived?<div class="confirmation"><p>{t('This backup belongs to another network. zeesm can give {network} the backup\'s network identity on the same radio, then check the backup again.',{network:network.name})}</p>
          <div class="actions"><button class="primary" disabled={busy} onClick={()=>setAsking(true)}>{t('Use the backup\'s network')}</button></div></div>
        :<p role="alert">{t('This backup belongs to another network, so it cannot be restored into {network}.',{network:network.name})}</p>)}
    </div>}
    <label><input type="checkbox" checked={retired} onChange={e=>setRetired(e.currentTarget.checked)}/> {t('The source coordinator is permanently retired and will not transmit again')}</label>
    <p class="field-help">{t('Only a retired source lets the restored checkpoint rebuild a blank radio. Otherwise the restore keeps device identities and the checkpoint is evidence only.')}</p>
    {artifact&&check&&!mismatch&&missing.length===0&&!check.conflict&&<ManagementOperation key={`${artifact}-${retired}-${network.id}`} api={api} label={t('Restore archive')} question={t('Restore the archive into {network}?',{network:network.name})} description={t('Restore the uploaded archive into this network. Existing records are never overwritten; a network that already has devices is refused.')} request={{target:{kind:'network',id:network.id},action:'backup.restore',arguments:{artifact_id:artifact,source_retired:retired},expected_revision:network.revision,timeout_ms:60000}} onComplete={op=>{setOutcome(op);if(op.status==='succeeded')setArtifact('')}}/>}
    {outcome&&<article aria-label={t('Archive restore outcome')}><p role="status">{outcome.status==='succeeded'?tn(outcome.result.devices_restored,'Restored {count} device. {next_step}','Restored {count} devices. {next_step}',{next_step:outcome.result.next_step}):t('Archive restore {status}: {message}',{status:outcome.status,message:outcome.error?.message||''})}</p></article>}
    {error&&<p role="alert">{error}</p>}
    {asking&&archived&&<ConfirmDialog title={t('Give {network} the backup\'s network identity?',{network:network.name})} description={t('{network} has no devices and holds no Zigbee network yet, so nothing is lost: zeesm removes it and adds the backup\'s network with the same name on the same radio. Nothing is written to the radio.',{network:network.name})} confirmLabel={t('Use the backup\'s network')} onConfirm={()=>void takeArchiveNetwork(archived)} onCancel={()=>setAsking(false)}/>}
  </section>;
}
