import {useEffect,useState} from 'preact/hooks';
import {api,collection,command,type Json} from './api';
import {t} from './i18n';
import {ChannelChart,reasonText,useChannelScan} from './ChannelScan';
import {ConfirmDialog} from './ConfirmDialog';
// Embedded in the setup guide, the form drops its own heading and Back button. The channel
// starts as the daemon suggests it (`suggested_channel` of network.create's discovery: the one
// farthest from the gateway's other networks), until the person or a creation plan sets it.
export default function NetworkCreate({network,operations,close,embedded=false}:{network:Json;operations:Json[];close:()=>void;embedded?:boolean}) {
  const [channel,setChannel]=useState(''),[pan,setPan]=useState(''),[extended,setExtended]=useState('');
  const [review,setReview]=useState<Json|null>(null),[attempted,setAttempted]=useState<Json|null>(null),[dismissed,setDismissed]=useState(''),[erasing,setErasing]=useState(false),[available,setAvailable]=useState<Json|null>(null),[saved,setSaved]=useState<Json[]>([]),[receipt,setReceipt]=useState<Json|null>(null),[busy,setBusy]=useState(false),[error,setError]=useState('');
  useEffect(()=>{const c=new AbortController();api('actions?target_kind=network&target_id='+network.id,{signal:c.signal}).then(v=>{const create=v.items.find((a:Json)=>a.action==='network.create')||{};setAvailable(create);if(create.suggested_channel)setChannel(old=>old||String(create.suggested_channel))}).catch(e=>{if(!c.signal.aborted)setError(e.message)});return()=>c.abort()},[network.id,network.revision,network.state]);
  useEffect(()=>{const c=new AbortController();collection('operations',c.signal).then(async items=>{
    const history=items.filter(o=>o.action==='network.create'&&o.target.id===network.id);
    if(network.lifecycle_operation&&!history.some(o=>o.operation_id===network.lifecycle_operation))history.push(await api('operations/'+network.lifecycle_operation,{signal:c.signal}));setSaved(history);
    const pending=history.find(o=>o.operation_id===network.lifecycle_operation)?.result?.creation;
    if(pending){setChannel(String(pending.channel));setPan(String(pending.pan_id));setExtended(pending.extended_pan_id)}
  }).catch(e=>{if(!c.signal.aborted)setError(e.message)});return()=>c.abort()},[network.id,network.lifecycle_operation]);
  const advice=useChannelScan(network,false),[advised,setAdvised]=useState<Json|null>(null);
  // A stopped radio scans without affecting any devices, so the thorough length is used.
  async function advise(){const result=await advice.scan(4);if(result){setAdvised(result);if(result.recommended_channel)setChannel(String(result.recommended_channel))}}
  const history=new Map(saved.map(o=>[o.operation_id,o]));if(receipt)history.set(receipt.operation_id,receipt);
  for(const o of operations)if(o.action==='network.create'&&o.target.id===network.id)history.set(o.operation_id,o);
  const current=[...history.values()].sort((a,b)=>String(b.updated_at||'').localeCompare(String(a.updated_at||''))).slice(0,5);
  const active=busy||current.some(o=>['queued','running'].includes(o.status));
  const pending=Boolean(network.lifecycle_operation&&!network.coordinator_identity);
  const settings=()=>({channel:Number(channel),...(pan?{pan_id:Number(pan)}:{}),...(extended?{extended_pan_id:extended.toLowerCase()}:{})});
  // Review shows the settings in the standard dialog; nothing is sent until it is confirmed.
  function prepare(event:Event){event.preventDefault();setError('');setReview(settings())}
  async function create(settings:Json){setReview(null);setErasing(false);setBusy(true);setError('');try{const r=await command({kind:'network',id:network.id},'network.create',settings,network.revision,120000);setReceipt({...r,action:'network.create'});setAttempted(settings)}catch(e){setError((e as Error).message)}finally{setBusy(false)}}
  // The coordinator still holds another network: creation waits until erasing it is confirmed.
  const erase=()=>create({...(attempted||settings()),erase_existing:true});
  const occupied=!active&&current[0]?.error?.code==='coordinator_not_blank'&&current[0].operation_id!==dismissed;
  const coordinator=network.coordinator_name||t('{name} radio',{name:network.name});
  return <section class={embedded?'setup-embedded':'panel'} aria-label={t('Network creation')}>
    {!embedded&&<div class="editor-heading"><div><p class="eyebrow">{network.name}</p><h2>{pending?t('Resume network creation'):t('Create Zigbee network')}</h2></div><button onClick={close}>{t('Back to networks')}</button></div>}
    <p>{t('Create a new Zigbee network on the assigned coordinator. Its identity and security key are saved privately before formation. If the coordinator still holds another network, you are asked before anything is erased.')}</p>
    <dl><dt>{t('Network')}</dt><dd>{network.name}</dd><dt>{t('Coordinator')}</dt><dd>{network.coordinator_name||t('{name} radio',{name:network.name})}</dd><dt>{t('Driver')}</dt><dd>{network.backend}</dd><dt>{t('Zigbee version')}</dt><dd>{network.zigbee4_keys?t('Zigbee 3.0, Zigbee 4.0'):t('Zigbee 3.0')}</dd><dt>{t('Status')}</dt><dd>{network.state}</dd></dl>
    {pending&&<p role="status">{t('A previous attempt needs verification. Resume with its original settings to keep the same identity and key.')}</p>}
    {occupied&&<div class="confirmation erase-question" role="group" aria-label={t('This coordinator holds another Zigbee network')}><h3>{t('This coordinator holds another Zigbee network')}</h3><p>{t('{coordinator} was used for another Zigbee network. To use it for {network}, the settings of that other network will be erased from the coordinator. Devices paired to the other network will need to be paired again. This cannot be undone.',{coordinator,network:network.name})}</p><div class="actions"><button class="primary danger" disabled={active} onClick={()=>setErasing(true)}>{t('Erase the coordinator and create the network')}</button><button disabled={active} onClick={()=>setDismissed(current[0].operation_id)}>{t('Keep the other network')}</button></div></div>}
    {occupied&&erasing&&<ConfirmDialog title={t('Erase the coordinator?')} description={t('The other Zigbee network is erased from {coordinator}, and its devices will need to be paired again. This cannot be undone.',{coordinator})} confirmLabel={t('Erase the coordinator and create the network')} onConfirm={()=>void erase()} onCancel={()=>setErasing(false)}/>}
    {occupied?null:network.coordinator_identity?<div class="confirmation"><h3>{t('Network created')}</h3><dl><dt>{t('Channel')}</dt><dd>{network.channel}</dd><dt>{t('Coordinator IEEE')}</dt><dd>{network.coordinator_identity.coordinator_ieee}</dd><dt>{t('Extended PAN')}</dt><dd>{network.coordinator_identity.extended_pan_id}</dd></dl>{current.some(o=>o.status==='succeeded'&&o.result?.security_state_verified===false)&&<p role="note">{t('This coordinator cannot report its network key, so the key was confirmed only by the radio accepting it. All other network settings were read back.')}</p>}<p>{embedded?t('The network is stopped. Start it in the next step.'):t('The network is stopped. Return to networks to start it and open pairing.')}</p></div>:<>
      {available&&!available.available&&<p role="status">{available.unavailable_reason==='formation_unavailable'?t('Network creation is unavailable for this driver.'):available.unavailable_reason==='network_stop_required'?t('Stop this network before creating it.'):t('Assign a coordinator to an empty, stopped network before creation.')}</p>}
      <form class="management-form" aria-label={t('Creation settings')} onSubmit={prepare}>
        <div class="channel-field"><label>{t('Zigbee channel')}<select value={channel} disabled={active} onChange={e=>setChannel(e.currentTarget.value)}>{Array.from({length:16},(_,i)=>i+11).map(c=><option key={c} value={String(c)}>{c}</option>)}</select></label>
          <button type="button" disabled={!advice.available||advice.running||active} onClick={()=>void advise()}>{advice.running?t('Scanning…'):t('Advise the best channel')}</button></div>
        <p class="field-help">{advice.action&&!advice.available?advice.reason:t('Choose a channel suited to nearby Wi-Fi and your devices.')}</p>
        {(advice.running||advised)&&<div class="channel-advice" aria-label={t('Channel advice')}><ChannelChart result={advised} scanning={advice.running} selected={Number(channel)} compact/>
          {advised&&!advice.running&&<p role="status">{advised.recommended_channel?t('Channel {channel} selected.',{channel:advised.recommended_channel})+' ':''}{reasonText(advised)}</p>}</div>}
        {advice.error&&<p class="error" role="alert">{advice.error}</p>}
        <details><summary>{t('Network identifiers')}</summary>
          <label>{t('PAN ID (optional)')}<input type="number" min="0" max="65534" step="1" value={pan} disabled={active} onInput={e=>setPan(e.currentTarget.value)} placeholder={t('Generate automatically')}/></label>
          <label>{t('Extended PAN ID (optional)')}<input value={extended} maxLength={18} pattern="0x[0-9a-fA-F]{16}" disabled={active} onInput={e=>setExtended(e.currentTarget.value)} placeholder="0x0123456789abcdef" spellcheck={false}/></label>
          <p class="field-help">{t('Leave identifiers empty to generate them. Security keys are generated and retained by the daemon.')}</p>
        </details>
        <button disabled={!available?.available||active}>{pending?t('Review retry'):t('Review creation')}</button>
      </form>
      {review&&<ConfirmDialog title={pending?t('Resume creating {network}?',{network:network.name}):t('Create {network}?',{network:network.name})} description={t('A new Zigbee network with its own security key is created on {coordinator}. Pairing stays closed, and the network stays stopped until you start it.',{coordinator})} confirmLabel={pending?t('Resume and verify'):t('Create on blank coordinator')} onConfirm={()=>void create(review)} onCancel={()=>setReview(null)}><p>{network.name} · {t('Channel {channel}',{channel:String(review.channel)})} · {review.pan_id!=null?t('PAN {pan}',{pan:String(review.pan_id)}):t('PAN generated automatically')}</p></ConfirmDialog>}
    </>}
    {error&&<p role="alert">{error}</p>}
    {current.filter(op=>op.error?.code!=='coordinator_not_blank'||(op.operation_id===current[0].operation_id&&!occupied)).map(op=><article class="confirmation" key={op.operation_id} aria-label={t('Creation operation')}><p role="status">{op.progress?t('Creation {status} · {stage}',{status:op.status,stage:String(op.progress.stage).replaceAll('_',' ')}):t('Creation {status}',{status:op.status})}</p>{op.progress&&['queued','running'].includes(op.status)&&<progress aria-label={t('Creation progress')} max={op.progress.total} value={op.progress.completed}/>} {op.error&&<p role="alert">{op.error.message}</p>}</article>)}
  </section>;
}
