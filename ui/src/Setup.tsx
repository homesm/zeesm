import {lazy,Suspense} from 'preact/compat';
import {useEffect,useRef,useState} from 'preact/hooks';
import {api,command,settled,type Json} from './api';
import {settings,replace,radios} from './networkSettings';
import {routeParam,setRouteParams} from './route';
import {t} from './i18n';
import OpenPairing from './OpenPairing';
import {RadioCheck} from './RadioCheck';
import {adapter} from './Coordinators';
import NetworkProblem,{useLifecycleOperation} from './NetworkProblem';
import {progressText} from './NetworkFailover';
const CoordinatorEditor=lazy(()=>import('./CoordinatorEditor'));
const NetworkCreate=lazy(()=>import('./NetworkCreate'));
const CoordinatorImport=lazy(()=>import('./CoordinatorImport'));
const ArchiveRestore=lazy(()=>import('./ArchiveRestore'));

type Act=(target:Json,action:string,args:Json,revision?:string)=>Promise<boolean>;
type Method='create'|'import'|'archive'|'attach';
// What an unfinished operation of the network says about the way it was being set up.
const methodOf:Record<string,Method>={'network.create':'create','backup.import_coordinator':'import','backup.restore':'archive','network.start':'attach'};
// The guided path from a gateway without a Zigbee network to a running one: choose the radio,
// name the network, put a Zigbee network on the radio (new, imported, restored or the one it
// already holds) and start it. Every step uses the gateway's ordinary operations and reads its
// state from the gateway, so a reload continues where the setup stands.
export default function Setup({networks,operations,canManage,canBackup,act,close,openDevices}:{networks:Json[];operations:Json[];canManage:boolean;canBackup:boolean;act:Act;close:()=>void;openDevices:()=>void}){
  const [config,setConfig]=useState<Json|null>(null),[checks,setChecks]=useState<Record<string,Json>>({}),[checkRevision,setCheckRevision]=useState(0);
  const [networkId,setNetworkId]=useState(routeParam('id')),[radioId,setRadioId]=useState(''),[name,setName]=useState('');
  const [adding,setAdding]=useState(false),[method,setMethod]=useState<Method|''>(''),[startWithGateway,setStartWithGateway]=useState(true);
  const [busy,setBusy]=useState(false),[error,setError]=useState(''),[loadError,setLoadError]=useState('');
  // While the network takes a backup's identity, the old record is shown until the new one arrives.
  const [adopting,setAdopting]=useState<string|null>(null),held=useRef<Json|null>(null);
  const live=networks.find(n=>n.id===networkId);
  if(live)held.current=live;
  const network:Json|undefined=live||(adopting?held.current??undefined:undefined);
  // The old record stays in view until the guide follows the new one and the gateway lists it.
  useEffect(()=>{if(adopting&&networkId===adopting&&networks.some(n=>n.id===adopting))setAdopting(null)},[networks,adopting,networkId]);
  // Configuration changes made here or elsewhere reload the registry.
  const revision=operations.filter(o=>String(o.action).startsWith('configuration.')&&o.status==='succeeded').map(o=>o.operation_id).join(',');
  useEffect(()=>{const c=new AbortController();api('configuration',{signal:c.signal}).then(setConfig).catch(e=>{if(!c.signal.aborted)setLoadError(e.message)});return()=>c.abort()},[revision]);
  useEffect(()=>{const c=new AbortController();api('radio-checks',{signal:c.signal}).then(v=>setChecks(Object.fromEntries(v.items.map((i:Json)=>[i.radio_id,i])))).catch(e=>{if(!c.signal.aborted)setLoadError(e.message)});return()=>c.abort()},[revision,checkRevision]);
  useEffect(()=>{const update=(e:Event)=>{const item=(e as CustomEvent).detail;setChecks(c=>({...c,[item.radio_id]:item}))};window.addEventListener('zeesm-radio-check',update);return()=>window.removeEventListener('zeesm-radio-check',update)},[]);
  const value=config&&settings(config.configuration);
  // Without an address, the setup continues the one network that has a radio but no Zigbee network yet.
  useEffect(()=>{if(networkId)return;const open=networks.filter(n=>!n.saved&&n.coordinator_id&&!n.coordinator_identity);if(open.length===1){setNetworkId(open[0].id);setRouteParams({id:open[0].id})}},[networks,networkId]);
  useEffect(()=>{if(network){setName(old=>old||network.name);setRadioId(network.coordinator_id||'')}},[network?.id,network?.coordinator_id]);
  // An unfinished creation, import, restore or start shows the way it was going.
  const {operation}=useLifecycleOperation(network||{},operations);
  useEffect(()=>{const known=operation&&methodOf[String(operation.action)];if(known&&!network?.coordinator_identity)setMethod(known)},[operation?.operation_id]);
  // A radio added here is chosen as soon as the registry lists it.
  const known=useRef<Set<string>|null>(null);
  useEffect(()=>{
    if(!value)return;const ids=radios(value.coordinators).map(r=>r.radio.id);
    if(known.current){const added=ids.find(id=>!known.current!.has(id));if(added){setRadioId(added);setAdding(false)}}
    known.current=new Set(ids);
  },[config]);
  const owner=(id:string)=>value?.networks.find((n:Json)=>n.coordinator_id===id||n.backup_coordinator_id===id);
  const choices=value?radios(value.coordinators).map(item=>{const used=owner(item.radio.id),kept=networks.find(n=>n.saved&&n.coordinator_id===item.radio.id);return {...item,free:(!used||used.id===network?.id)&&!kept,usedBy:used&&used.id!==network?.id?used.name:kept?.name}}):[];
  const created=Boolean(network?.coordinator_identity),running=network?.state==='ready';
  // Start waits while anything else runs on the network, such as an import still reading the radio back.
  const transitioning=Boolean(network?.lifecycle_operation)||!!network&&operations.some(o=>o.target?.kind==='network'&&o.target.id===network.id&&['queued','running'].includes(o.status));
  // Steps: 1 radio, 2 name, 3 the Zigbee network on the radio, 4 start.
  const saved=!!network&&network.coordinator_id===radioId&&network.name===name.trim();
  const step=created?4:!saved?(radioId?2:1):method==='attach'?4:3;
  const headings=useRef<(HTMLHeadingElement|null)[]>([]),shown=useRef<number|null>(null);
  useEffect(()=>{if(shown.current!==null&&shown.current!==step)headings.current[step]?.focus();shown.current=step},[step]);
  async function saveEntry(entry:Json){
    const current=await api('configuration'),draft=settings(current.configuration);
    const existing=draft.networks.find((n:Json)=>n.id===entry.id);
    const candidate={...draft,networks:replace(draft.networks,{...(existing||{mode:'attach',autostart:false}),...entry})};
    const review=await api('configuration/networks/review',{method:'POST',body:JSON.stringify({settings:candidate,base_revision:current.revision,base_fingerprint:current.fingerprint})});
    if(!review.valid)throw Error(review.errors.map((e:Json)=>e.message).join(' '));
    const op=await settled(await command({kind:'service',id:'daemon'},'configuration.networks.set',{settings:candidate},current.revision),30000);
    if(op.status!=='succeeded')throw Error(op.error?.message||t('The settings were not saved ({status}).',{status:op.status}));
  }
  async function saveNetwork(event:Event){
    event.preventDefault();setBusy(true);setError('');
    try{const id=network?.id||crypto.randomUUID();await saveEntry({id,name:name.trim(),coordinator_id:radioId});setNetworkId(id);setRouteParams({id})}
    catch(e){setError((e as Error).message)}finally{setBusy(false)}
  }
  // A zeesm backup restores only into a network with its own identity: the empty network made
  // here gives way to one with the backup's network ID on the same radio.
  async function adopt(archiveNetwork:string){
    const old=network!;setAdopting(archiveNetwork);
    try{
      const removed=await settled(await command({kind:'network',id:old.id},'network.remove',{keep_backups:false},old.revision,60000),60000);
      if(removed.status!=='succeeded')throw Error(removed.error?.message||t('The network was not removed ({status}).',{status:removed.status}));
      await saveEntry({id:archiveNetwork,name:old.name,coordinator_id:old.coordinator_id});
      setNetworkId(archiveNetwork);setRouteParams({id:archiveNetwork});
    }catch(e){setAdopting(null);throw e}
  }
  // Once it runs, the network starts with the gateway from now on, if that was chosen.
  const autostartSent=useRef('');
  useEffect(()=>{
    if(!network||!running||!startWithGateway||network.autostart||autostartSent.current===network.id||!canManage)return;
    autostartSent.current=network.id;
    command({kind:'network',id:network.id},'network.settings.set',{autostart:true},network.revision).catch(e=>setError((e as Error).message));
  },[running,network?.revision]);
  const radioName=(id:string)=>choices.find(c=>c.radio.id===id)?.label||t('Unassigned');
  const selected=choices.find(c=>c.radio.id===radioId);
  const attachFailed=!!network&&!created&&!transitioning&&['coordinator_check_failed','no_saved_network','blank_radio'].includes(network.diagnostic);
  // A radio found without a Zigbee network offers creating one first.
  const offersCreation=!created&&network?.diagnostic==='blank_radio'&&!!network.blank_radio?.create_new?.available;
  useEffect(()=>{if(offersCreation&&!method&&!transitioning)setMethod('create')},[offersCreation,method,transitioning]);
  const heading=(index:number,text:string)=><h3 ref={el=>{headings.current[index]=el}} tabIndex={-1}>{text}</h3>;
  const done=<span class="badge status success">{t('Done')}</span>;
  const methods:[Method,string,string][]=[
    ['create',t('Create a new Zigbee network'),t('For a new installation. Devices pair with it from the start.')],
    ['import',t('Bring a network over from Zigbee2MQTT or ZHA'),t('Uses the coordinator backup file of that application. Devices stay paired.')],
    ['archive',t('Restore a zeesm backup file'),t('An encrypted backup exported from zeesm. Devices, groups, bindings and scenes come back.')],
    ['attach',t('Use the network already on this radio'),t('When the radio already runs your Zigbee network. Devices appear as they are heard.')]];
  return <section class="panel setup" aria-labelledby="setup-title">
    <div class="editor-heading"><div><p class="eyebrow">{t('Networks')}</p><h2 id="setup-title">{t('Set up a Zigbee network')}</h2></div><button onClick={close}>{t('Back to networks')}</button></div>
    <p>{t('Choose the radio, put a Zigbee network on it — a new one, or yours from a backup — and start it. Each step is saved, so you can leave and continue later.')}</p>
    {loadError&&<p role="alert">{loadError}</p>}
    {!value?<p role="status">{t('Loading coordinators.')}</p>:<ol role="list" class="setup-steps">
      <li class={step===1?'setup-step current':'setup-step'} aria-current={step===1?'step':undefined}>
        {heading(1,t('1. Choose the radio'))}
        {created?<p>{done} {radioName(network!.coordinator_id)}</p>:<>
          {!choices.length&&<p>{t('No coordinator is registered yet. Add the coordinator that holds your Zigbee radio: zeesm can search your local network and USB ports for it.')}</p>}
          {choices.length>0&&<fieldset class="setup-choices" disabled={busy||transitioning}><legend>{t('Radios')}</legend>
            {choices.map(({radio,label,free,usedBy})=><label key={radio.id} class={radioId===radio.id?'setup-choice picked':'setup-choice'}>
              <input type="radio" name="setup-radio" value={radio.id} checked={radioId===radio.id} disabled={!free} onChange={()=>{setRadioId(radio.id);setError('')}}/>
              <span><strong>{label}</strong><small>{adapter(radio.backend)} · {radio.transport}{usedBy?' · '+t('Used by {network}',{network:usedBy}):''}</small></span>
            </label>)}
          </fieldset>}
          {selected&&<RadioCheck radio={selected.radio} state={checks[selected.radio.id]} adapter={adapter} refresh={()=>setCheckRevision(n=>n+1)}/>}
          {!transitioning&&(adding||!choices.length?<Suspense fallback={<p role="status">{t('Loading editor.')}</p>}><CoordinatorEditor operations={operations} close={()=>setAdding(false)}/></Suspense>
            :<div class="actions"><button onClick={()=>setAdding(true)}>{t('Add a coordinator')}</button></div>)}
        </>}
      </li>
      <li class={step===2?'setup-step current':'setup-step'} aria-current={step===2?'step':undefined}>
        {heading(2,t('2. Name the network'))}
        {step>2&&<p>{done} {t('{network} uses {radio}.',{network:network!.name,radio:radioName(network!.coordinator_id)})}</p>}
        {step<=2&&<form class="management-form" onSubmit={saveNetwork}>
          <label>{t('Network name')}<input required maxLength={512} value={name} disabled={busy||!radioId} placeholder={t('For example: Home')} onInput={e=>setName(e.currentTarget.value)}/></label>
          <div class="actions"><button class="primary" disabled={busy||!radioId||!name.trim()}>{t('Save and continue')}</button></div>
        </form>}
        {busy&&<p role="status">{t('Saving the network.')}</p>}
        {error&&<p role="alert">{error}</p>}
      </li>
      <li class={step===3?'setup-step current':'setup-step'} aria-current={step===3?'step':undefined}>
        {heading(3,t('3. Put a Zigbee network on the radio'))}
        {created&&<p>{done} {t('The radio holds the Zigbee network {network}.',{network:network!.name})}</p>}
        {step>=3&&network&&!created&&<>
          <fieldset class="setup-choices" disabled={transitioning||!!adopting}><legend>{t('How do you want to start?')}</legend>
            {methods.map(([key,title,help])=><label key={key} class={method===key?'setup-choice picked':'setup-choice'}><input type="radio" name="setup-method" value={key} checked={method===key} onChange={()=>setMethod(key)}/><span><strong>{title}</strong><small>{help}</small></span></label>)}
          </fieldset>
          <Suspense fallback={<p role="status">{t('Loading view…')}</p>}>
            {method==='create'&&<NetworkCreate key={network.id} network={network} operations={operations} close={()=>setMethod('')} embedded/>}
            {method==='import'&&(canBackup?<CoordinatorImport key={network.id} network={network} canManage={canManage} act={act} embedded/>:<p>{t('Importing a backup needs backup permission.')}</p>)}
            {method==='archive'&&(canBackup?<ArchiveRestore key="archive" network={network} adopt={adopt}/>:<p>{t('Restoring a backup needs backup permission.')}</p>)}
          </Suspense>
          {adopting&&<p role="status">{t('Giving the network the backup\'s identity…')}</p>}
        </>}
      </li>
      <li class={step===4?'setup-step current':'setup-step'} aria-current={step===4?'step':undefined}>
        {heading(4,t('4. Start the network'))}
        {step===4&&network&&(running?<div class="setup-done" role="status">
            <p><strong>{t('{network} is running.',{network:network.name})}</strong> {t('Open pairing, then reset or switch on a device to add it.')}</p>
            <div class="actions"><OpenPairing primary disabled={!canManage} open={seconds=>act({kind:'network',id:network.id},'network.permit_join',{seconds})}/><button onClick={openDevices}>{t('Go to devices')}</button><button onClick={close}>{t('Back to networks')}</button></div>
          </div>:<>
            <label class="check-label"><input type="checkbox" checked={startWithGateway} disabled={transitioning} onChange={e=>setStartWithGateway(e.currentTarget.checked)}/>{t('Start this network whenever the gateway starts')}</label>
            <div class="actions"><button class="primary" disabled={!canManage||transitioning||!network.coordinator_id} onClick={()=>act({kind:'network',id:network.id},'network.start',{},network.revision)}>{t('Start the network')}</button>{attachFailed&&<button onClick={()=>setMethod('')}>{t('Choose another way')}</button>}</div>
            {transitioning&&!network.progress&&<p role="status">{t('Waiting for the current operation on {network} to finish.',{network:network.name})}</p>}
            {network.progress&&<p role="status">{progressText(String(network.progress.stage))} <progress aria-label={t('Network operation progress')} max={network.progress.total} value={network.progress.completed}/></p>}
            {attachFailed&&<div role="alert" class="network-error"><p>{t('The radio holds no Zigbee network to use. Choose another way to start in step 3: create a new network, or restore a backup.')}</p>{network.error&&<details><summary>{t('Technical details')}</summary><p>{network.error}</p></details>}</div>}
            <NetworkProblem network={network} operations={operations} canManage={canManage} canBackup={canBackup} act={act}/>
          </>)}
      </li>
    </ol>}
  </section>;
}
