import {useEffect,useRef,useState} from 'preact/hooks';
import {api,ApiError,command,type Json} from './api';
import {sha256Digest} from './plainHttp';
import {ManagementOperation} from './ManagementOperation';
import {t, formatDate, formatNumber} from './i18n';

type Attempt = {action:string;args:Json;revision:string;uncertain?:boolean};
const daemon = {kind:'service',id:'daemon'};
export default function Catalogs({onChange}:{onChange:()=>void}) {
  const [view,setView]=useState<Json|null>(null),[actions,setActions]=useState<Json|null>(null);
  const [file,setFile]=useState<File|null>(null),[target,setTarget]=useState(''),[artifact,setArtifact]=useState<Json|null>(null);
  const [busy,setBusy]=useState(false),[error,setError]=useState(''),[operation,setOperation]=useState<Json|null>(null);
  const [attempt,setAttempt]=useState<Attempt|null>(null);
  const controller=useRef<AbortController|null>(null);
  useEffect(()=>{const abort=new AbortController();controller.current=abort;void refresh(abort.signal).catch(e=>{if(!abort.signal.aborted)setError(e.message)});return()=>abort.abort()},[]);
  async function refresh(signal=controller.current!.signal) {
    const [catalogs,available]=await Promise.all([api('catalogs',{signal}),api('actions?target_kind=service&target_id=daemon',{signal})]);
    if(!signal.aborted){setView(catalogs);setActions(available)}
  }
  function definition(name:string) {return actions?.items.find((a:Json)=>a.action===name)}
  async function complete(op:Json) {
    setOperation(op);setAttempt(null);setArtifact(null);onChange();
    await refresh();
  }
  async function followOperation(id:string) {
    const signal=controller.current!.signal;
    setBusy(true);setError('');
    try {
      const until=Date.now()+35000;
      while(!signal.aborted&&Date.now()<until) {
        const op=await api(`operations/${id}`,{signal});
        if(signal.aborted)return;
        setOperation(op);
        if(!['queued','running'].includes(op.status)){await complete(op);return}
        await new Promise(resolve=>setTimeout(resolve,300));
      }
      if(!signal.aborted)setError(t('The operation is still pending. Check its status before requesting another update.'));
    } catch(e) {
      if(!signal.aborted)setError(t('Could not refresh the accepted operation. Check its status to continue. {message}', {message: (e as Error).message}));
    } finally {if(!signal.aborted)setBusy(false)}
  }
  async function execute(next:Attempt) {
    const signal=controller.current!.signal;
    setAttempt(next);setBusy(true);setError('');
    try {
      const receipt=await command(daemon,next.action,next.args,next.revision);
      if(signal.aborted)return;
      setAttempt(null);setOperation({...receipt,status:'queued'});
      await followOperation(receipt.operation_id);
    } catch(e) {
      if(!signal.aborted){
        if(!(e instanceof ApiError))next.uncertain=true;
        if(!next.uncertain)setAttempt(null);
        setError((e as Error).message);
      }
    } finally {if(!signal.aborted)setBusy(false)}
  }
  async function install(event:Event) {
    event.preventDefault();if(!file||!target.trim())return;
    setBusy(true);setError('');const signal=controller.current!.signal;
    try {
      if(file.size===0||file.size>64*1024*1024)throw Error(t('Choose a catalog package between 1 byte and 64 MiB.'));
      let staged=artifact;
      if(!staged){
        const digest=await sha256Digest(await file.arrayBuffer());
        if(signal.aborted)return;
        const sha256=Array.from(new Uint8Array(digest),b=>b.toString(16).padStart(2,'0')).join('');
        staged=await api('artifacts',{method:'POST',signal,body:file,headers:{'Content-Type':'application/octet-stream','X-Zeesm-Artifact-Kind':'profile','X-Zeesm-Artifact-Length':String(file.size),'X-Zeesm-Artifact-Sha256':sha256}});
        if(signal.aborted)return;setArtifact(staged);
      }
      await execute({action:'catalog.install',args:{artifact_id:staged!.artifact_id,target:target.trim()},revision:definition('catalog.install').revision??actions!.revision});
    }catch(e){if(!signal.aborted)setError((e as Error).message)}finally{if(!signal.aborted)setBusy(false)}
  }
  const pending=!!operation&&['queued','running'].includes(operation.status);
  const locked=busy||!!attempt||pending;
  const current=view?.active?.source;
  const prior=view?.previous?.source;
  return <section class="panel" aria-label={t('Device catalogs')}><h2>{t('Device catalogs')}</h2>
    <p>{t('A catalog contains device support rules. Installing a package makes it available; activating it updates device interpretation.')}</p>
    {error&&<p role="alert">{error}</p>}
    {view&&<><p>{t('Catalog revision {revision} · {state}', {revision: view.revision, state: current?(current.kind==='baseline'?t('Saved original catalog'):t('Installed catalog active')):t('Original catalog active')})}</p>
      <form onSubmit={install}><fieldset disabled={locked||!definition('catalog.install')?.available}>
        <legend>{t('Install a catalog package')}</legend>
        <label>{t('Catalog package')}<input type="file" accept=".zst,.tzst" onChange={e=>{setFile(e.currentTarget.files?.[0]??null);setArtifact(null)}}/></label>
        <label>{t('Package name')}<input value={target} maxLength={192} placeholder="profiles/catalog.tar.zst" required onInput={e=>setTarget(e.currentTarget.value)}/></label>
        <p>{t('The name this package has in the package list at the update address.')}</p>
        <button disabled={!file||!target.trim()}>{t('Install catalog')}</button>
      </fieldset></form>
      {!definition('catalog.install')?.available&&<p>{definition('catalog.install')?.unavailable_reason||t('Catalog installation is unavailable. Set the update address in gateway settings.')}</p>}
      <div class="catalog-list">{view.items.map((item:Json)=><article class="catalog-card" key={item.generation_id} aria-label={t('Catalog {generation}', {generation: item.generation_id})}>
        <h3>{item.target}</h3><p>{t('Version {version} · {size} KiB', {version: item.package_version, size: formatNumber(item.length/1024, {minimumFractionDigits: 1, maximumFractionDigits: 1})})}</p>
        <p>{item.generation_id===current?.generation_id?t('Active'):item.generation_id===prior?.generation_id?t('Previous · protected for rollback'):t('Available for activation')}</p>
        <details><summary>{t('Package verification')}</summary><p>{t('Generation {generation}', {generation: item.generation_id})}</p><p>SHA-512 {item.sha512}</p><p>{t('Installed {time}', {time: formatDate(item.installed_at)})}</p></details>
        {item.generation_id!==current?.generation_id&&<button disabled={locked||!definition('catalog.activate')?.available} onClick={()=>void execute({action:'catalog.activate',args:{generation_id:item.generation_id},revision:view.revision})}>{t('Activate catalog')}</button>}
      </article>)}</div>
      {!view.items.length&&<p>{t('No catalog packages installed.')}</p>}
      {prior&&!locked&&<ManagementOperation key={view.revision} api={api} request={{target:daemon,action:'catalog.rollback',arguments:{},expected_revision:view.revision,timeout_ms:30000}} label={t('Roll back catalog')} question={t('Restore the previous catalog?')} description={t('Restore the previous catalog and its saved device profile assignments. Device readings will refresh under the restored rules.')} onComplete={op=>{void complete(op).catch(e=>setError(e.message))}}/>}
      <p>{t('The active and previous catalogs are protected. Older unused copies may be reclaimed when installing an update.')}</p>
      <button disabled={locked} onClick={()=>{setError('');void refresh().catch(e=>setError(e.message))}}>{t('Refresh catalogs')}</button>
    </>}
    {attempt&&!busy&&<button onClick={()=>void execute(attempt)}>{t('Retry same catalog request')}</button>}
    {pending&&!busy&&<button onClick={()=>void followOperation(operation!.operation_id)}>{t('Check catalog operation')}</button>}
    {busy&&<p role="status">{t('Processing catalog request…')}</p>}
    {operation&&<p role="status">{t('Catalog operation {operation}: {status}.', {operation: operation.operation_id, status: operation.status})}{operation.error?.message&&` ${operation.error.message}`}</p>}
  </section>;
}
