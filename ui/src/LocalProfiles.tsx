import {useEffect,useState} from 'preact/hooks';
import {api,command,type Json} from './api';
import {ConfirmDialog} from './ConfirmDialog';
import {t,tn,formatDate} from './i18n';

// Profiles installed on this gateway: list, source, removal, and adding one from its text.
// Read when the view opens and after a change; nothing polls.
type Validation={valid:boolean;errors:{message:string}[];profile:Json|null;devices:{resource_id:string;name:string;effect:string}[]};
export default function LocalProfiles({canManage,onChange}:{canManage:boolean;onChange:()=>void}){
  const [list,setList]=useState<Json|null>(null),[error,setError]=useState(''),[sources,setSources]=useState<Record<string,string>>({});
  const [removing,setRemoving]=useState<Json|null>(null),[busy,setBusy]=useState(false),[notice,setNotice]=useState('');
  const [adding,setAdding]=useState(false),[source,setSource]=useState(''),[validation,setValidation]=useState<Validation|null>(null),[confirming,setConfirming]=useState(false);
  async function load(){try{setList(await api('local-profiles'))}catch(e){setError((e as Error).message)}}
  useEffect(()=>{void load()},[]);
  async function view(id:string){
    if(sources[id]!==undefined){setSources(s=>{const next={...s};delete next[id];return next});return}
    try{const value=await api(`local-profiles/${encodeURIComponent(id)}`);setSources(s=>({...s,[id]:value.source}))}catch(e){setError((e as Error).message)}
  }
  async function remove(profile:Json){
    setRemoving(null);setBusy(true);setError('');setNotice('');
    try{
      const accepted=await command({kind:'service',id:'daemon'},'profile.local.remove',{profile_id:profile.id},list!.revision);
      if(accepted.status!=='succeeded')throw Error(accepted.error?.message||t('The profile was not removed.'));
      setNotice(t('Profile {id} was removed.',{id:profile.id}));onChange();await load();
    }catch(e){setError((e as Error).message)}finally{setBusy(false)}
  }
  async function check(){
    setBusy(true);setError('');
    try{setValidation(await api('local-profiles/validate',{method:'POST',body:JSON.stringify({source})}))}catch(e){setError((e as Error).message)}finally{setBusy(false)}
  }
  async function install(){
    setConfirming(false);setBusy(true);setError('');setNotice('');
    try{
      const accepted=await command({kind:'service',id:'daemon'},'profile.local.install',{source},list!.revision);
      if(accepted.status!=='succeeded')throw Error(accepted.error?.message||t('The profile was not installed.'));
      setNotice(t('Profile {id} is installed.',{id:validation?.profile?.id}));setAdding(false);setSource('');setValidation(null);onChange();await load();
    }catch(e){setError((e as Error).message)}finally{setBusy(false)}
  }
  const profiles:Json[]=list?.profiles||[];
  return <section class="panel" aria-label={t('Local profiles')}><h2>{t('Local profiles')}</h2>
    <p>{t('Profiles installed on this gateway only, for devices no catalog profile describes. A catalog profile that matches a device always takes precedence.')}</p>
    {error&&<p role="alert">{error}</p>}{notice&&<p role="status">{notice}</p>}
    {list===null&&!error&&<p role="status">{t('Loading profiles…')}</p>}
    {list&&!profiles.length&&<p>{t('No local profiles are installed.')}</p>}
    {profiles.map(p=><div class="local-profile" key={p.id}>
      <div><strong>{p.id}</strong> <span>{p.version}</span> <span class="badge">{t('local')}</span></div>
      <p>{p.vendor} {p.model} · {tn(p.devices.length,'{count} device uses it','{count} devices use it')} · {t('installed {time} by {principal}',{time:formatDate(p.installed_at),principal:p.installed_by})}</p>
      {p.error&&<p role="alert">{t('This stored profile no longer validates and matches no device: {error}',{error:p.error})}</p>}
      <div class="actions"><button aria-expanded={sources[p.id]!==undefined} onClick={()=>void view(p.id)}>{sources[p.id]!==undefined?t('Hide source'):t('View source')}</button>
        {canManage&&<button disabled={busy} onClick={()=>setRemoving(p)}>{t('Remove')}</button>}</div>
      {sources[p.id]!==undefined&&<pre class="profile-source">{sources[p.id]}</pre>}
    </div>)}
    {canManage&&list&&(adding
      ?<div class="local-profile-add"><label class="profile-source">{t('Profile source (TOML)')}<textarea rows={14} spellcheck={false} maxLength={65536} value={source} onInput={e=>{setSource(e.currentTarget.value);setValidation(null)}}/></label>
        <div class="actions"><button disabled={busy||!source.trim()} onClick={()=>void check()}>{t('Check profile')}</button>
          <button class="primary" disabled={busy||!validation?.valid} onClick={()=>setConfirming(true)}>{t('Install')}</button>
          <button onClick={()=>{setAdding(false);setValidation(null)}}>{t('Cancel')}</button></div>
        {validation&&(validation.valid
          ?<div role="status"><p>{t('The profile is valid.')}</p>{validation.devices.length>0?<ul>{validation.devices.map(d=><li key={d.resource_id}>{d.name}: {d.effect==='automatic'?t('used automatically'):d.effect==='assigned'?t('already assigned'):t('can be assigned (a catalog profile matches it)')}</li>)}</ul>:<p>{t('It applies to no device on this gateway yet.')}</p>}</div>
          :<ul role="alert">{validation.errors.map(e=><li>{e.message}</li>)}</ul>)}</div>
      :<button onClick={()=>setAdding(true)}>{t('Add a local profile')}</button>)}
    {removing&&<ConfirmDialog title={t('Remove profile {id}?',{id:removing.id})} description={tn(removing.devices.length,'{count} device returns to automatic matching and loses the values this profile described.','{count} devices return to automatic matching and lose the values this profile described.')}
      confirmLabel={t('Remove profile')} onConfirm={()=>void remove(removing)} onCancel={()=>setRemoving(null)}/>}
    {confirming&&<ConfirmDialog title={t('Install this profile?')} description={t('The devices it applies to are interpreted with it from now on, on every interface. Values they reported before are cleared until they report again.')}
      confirmLabel={t('Install')} onConfirm={()=>void install()} onCancel={()=>setConfirming(false)}/>}
  </section>;
}
