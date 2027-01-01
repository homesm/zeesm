import {command, type Json} from './api';
import {lazy, Suspense} from 'preact/compat';
import {useEffect,useState} from 'preact/hooks';
import {t, tn, formatDate, formatNumber} from './i18n';
import {networkStateLabel, statusClass, zigbeeVersionLabel} from './labels';
import PairingWindow from './PairingWindow';
import OpenPairing from './OpenPairing';
import {badge,badgeTone,policyText,ReconnectNotice,ReconnectSwitch} from './NetworkReconnect';
import {BackupNotice,progressText} from './NetworkFailover';
import NetworkProblem from './NetworkProblem';
const Setup=lazy(()=>import('./Setup'));
const NetworkOptions=lazy(()=>import('./NetworkOptions'));
const NetworkKey=lazy(()=>import('./NetworkKey'));
const NetworkCreate=lazy(()=>import('./NetworkCreate'));
const NetworkBackup=lazy(()=>import('./NetworkBackup'));
const NetworkMap=lazy(()=>import('./NetworkMap'));
const NetworkEditor=lazy(()=>import('./NetworkEditor'));
const Coordinators=lazy(()=>import('./Coordinators'));
const NetworkChannel=lazy(()=>import('./NetworkChannel'));
const NetworkRemove=lazy(()=>import('./NetworkRemove'));
const BlankRadio=lazy(()=>import('./BlankRadio'));
const ChannelAnalyzer=lazy(()=>import('./ChannelAnalyzer'));
const Touchlink=lazy(()=>import('./Touchlink'));
const PairThrough=lazy(()=>import('./PairThrough'));
const PairWithCode=lazy(()=>import('./PairWithCode'));
const scopeLabel=(scope:string)=>scope==='network'?t('Whole network: the coordinator and every router'):scope==='coordinator'?t('Coordinator only'):t('Emulated network');
const NetworkCheckup=lazy(()=>import('./NetworkCheckup'));
const NetworkUpdates=lazy(()=>import('./NetworkUpdates'));
export default function Networks({items, act, canManage, canConfigure, canBackup, operations, openDevice, openDevices, view: shownView = 'networks', onView}: {view?: string; onView?: (view: string) => void; items: Json[]; canManage: boolean; canConfigure: boolean; canBackup: boolean; operations: Json[]; act: (target: Json, action: string, args: Json, revision?: string) => Promise<boolean>; openDevice: (id: string) => void; openDevices: () => void}) {
  const [creation,setCreation]=useState<string|null>(null);
  const [backup,setBackup]=useState<string|null>(null);
  const [map,setMap]=useState<string|null>(null);
  const [channelFor,setChannelFor]=useState<string|null>(null);
  const [pairThrough,setPairThrough]=useState<string|null>(null);
  const [pairCode,setPairCode]=useState<string|null>(null);
  const [removing,setRemoving]=useState<string|null>(null);
  const [checkup,setCheckup]=useState<string|null>(null);
  const [updatesFor,setUpdatesFor]=useState<string|null>(null);
  const [editing,setEditing]=useState<string|null>(null);
  const [settingsFor,setSettingsFor]=useState<string|null>(null),[keyFor,setKeyFor]=useState<string|null>(null);
  // The inner view (list, coordinators, channel analyzer, Touchlink, the setup guide) is part of the address.
  type View='networks'|'coordinators'|'channels'|'touchlink'|'setup';
  const view=(['coordinators','channels','touchlink'].includes(shownView)||shownView==='setup'&&canConfigure?shownView:'networks') as View,setView=(next:View)=>onView?.(next);
  // A network's backups and map show in place of the list; following an address to another
  // view (back, forward or an edited address) closes them so that view shows.
  useEffect(()=>{setBackup(null);setMap(null)},[shownView]);
  // Until a network holds a Zigbee network, the list leads to the setup guide.
  const unset=!items.some(n=>n.coordinator_identity);
  // A stopped network may be stored on disk instead of in memory. It is listed like any other;
  // a tool opened on it loads it first, and it returns to disk when it stays unused.
  const [loading,setLoading]=useState<string|null>(null),[loadError,setLoadError]=useState<{id:string;message:string}|null>(null);
  async function prepare(network:Json,open:()=>void){
    if(network.saved){
      setLoading(network.id);setLoadError(null);
      try{await command({kind:'network',id:network.id},'network.load',{},network.revision)}
      catch(e){setLoadError({id:network.id,message:(e as Error).message});return}
      finally{setLoading(null)}
    }
    open();
  }
  // A radio a network card overwrote with its network's last backup: the network starts once the
  // restore succeeded and its record no longer offers the blank-radio choices, with the record's
  // current revision. A failed restore leaves the card to report it.
  const [overwritten,setOverwritten]=useState<{network:string;receipt:Json}|null>(null);
  useEffect(()=>{
    if(!overwritten)return;
    const operation=operations.find(o=>o.operation_id===overwritten.receipt.operation_id)??overwritten.receipt;
    const network=items.find(n=>n.id===overwritten.network);
    if(!network||!['queued','running','succeeded'].includes(operation.status)){setOverwritten(null);return}
    if(operation.status==='succeeded'&&network.state==='stopped'&&!network.blank_radio&&!network.lifecycle_operation){
      setOverwritten(null);void act({kind:'network',id:network.id},'network.start',{},network.revision);
    }
  },[overwritten,operations,items]);
  // The channel analyzer scans with running radios; networks on disk have none.
  const loaded=items.filter(n=>!n.saved);
  if(creation){const network=items.find(n=>n.id===creation);if(network)return <Suspense fallback={<p role="status">{t('Loading creation settings.')}</p>}><NetworkCreate key={creation} network={network} operations={operations} close={()=>setCreation(null)}/></Suspense>}
  if(backup){const network=items.find(n=>n.id===backup);if(network)return <Suspense fallback={<p role="status">{t('Loading backups.')}</p>}><NetworkBackup key={backup} network={network} networks={items} operations={operations} canManage={canManage} act={act} close={()=>setBackup(null)}/></Suspense>}
  if(map){const network=items.find(n=>n.id===map);if(network)return <Suspense fallback={<p role="status">{t('Loading map.')}</p>}><NetworkMap network={network} operations={operations} canManage={canManage} close={()=>setMap(null)}/></Suspense>}
  if(view==='setup')return <Suspense fallback={<p role="status">{t('Loading view…')}</p>}><Setup networks={items} operations={operations} canManage={canManage} canBackup={canBackup} act={act} close={()=>setView('networks')} openDevices={openDevices}/></Suspense>;
  return <><div class="actions" aria-label={t('Network views')}><button aria-pressed={view==='networks'} disabled={editing!==null} onClick={()=>setView('networks')}>{t('Network list')}</button>{canConfigure&&<button aria-pressed={view==='coordinators'} disabled={editing!==null} onClick={()=>setView('coordinators')}>{t('Coordinators')}</button>}<button aria-pressed={view==='channels'} disabled={editing!==null} onClick={()=>setView('channels')}>{t('Channel analyzer')}</button><button aria-pressed={view==='touchlink'} disabled={editing!==null} onClick={()=>setView('touchlink')}>{t('Touchlink')}</button></div>
    {view==='touchlink'?<Suspense fallback={<p role="status">{t('Loading Touchlink.')}</p>}><Touchlink networks={loaded} canManage={canManage}/></Suspense>:view==='channels'?<Suspense fallback={<p role="status">{t('Loading channel analyzer.')}</p>}><ChannelAnalyzer networks={loaded} canManage={canManage}/></Suspense>:view==='coordinators'?<Suspense fallback={<p role="status">{t('Loading coordinators.')}</p>}><Coordinators operations={operations} networks={items}/></Suspense>:<>
    {canConfigure && unset && <section class="panel setup-callout" aria-labelledby="setup-callout-title"><h2 id="setup-callout-title">{t('Set up your Zigbee network')}</h2><p>{t('Choose the radio, create a new Zigbee network or bring yours over from a backup, then start it.')}</p><div class="actions"><button class="primary" onClick={()=>setView('setup')}>{t('Set up a network')}</button></div></section>}
    {!canConfigure && !items.length && <p class="empty">{t('No Zigbee network is set up yet. An administrator sets up Zigbee networks.')}</p>}
    {canConfigure && <div class="toolbar"><p>{t('Manage Zigbee networks. Assign physical radios in each network\'s settings.')}</p><div class="actions">{!unset&&<button disabled={editing!==null} onClick={()=>setView('setup')}>{t('Set up a network')}</button>}<button disabled={editing!==null} onClick={()=>setEditing('new')}>{t('Add network')}</button></div></div>}
    {editing && <Suspense fallback={<p role="status">{t('Loading editor.')}</p>}><NetworkEditor key={editing} network={items.find(n=>n.id===editing)} networks={items} operations={operations} close={()=>setEditing(null)}/></Suspense>}
    <div class="devices">{items.map(network => {
    const transitioning = Boolean(network.lifecycle_operation), created = Boolean(network.coordinator_identity);
    // A start or stop in progress is not an unfinished creation; an operation this page has not seen may be one.
    const lifecycle = operations.find(op => op.operation_id === network.lifecycle_operation), resume = transitioning && (!lifecycle || lifecycle.action === 'network.create');
    const capabilities = network.state === 'ready' ? network.capabilities : null;
    const lastStop=operations.reduce<Json|undefined>((latest,op)=>op.target?.id===network.id&&['network.stop','network.restart'].includes(op.action)&&(!latest||op.created_at>latest.created_at)?op:latest,undefined);
    // A capture that Stop continued after the network was down settles its checkpoint; a later
    // backup that saved it replaces the capture.
    const followUp=lastStop?.result?.checkpoint_follow_up,follow=followUp&&operations.find(op=>op.operation_id===followUp);
    const checkpoint=followUp?(follow?.status==='succeeded'||follow?.error?.code==='checkpoint_replaced'?'saved':follow?.status==='cancelled'?'interrupted':follow&&!['queued','running'].includes(follow.status)?'failed':undefined):lastStop?.result?.checkpoint_refresh;
    const checkpointText:Record<string,string>={saved:t('Coordinator snapshot saved. Restore availability depends on the driver and current security state.'),interrupted:t('The recovery checkpoint capture ended before it finished. Export a fresh backup before replacing the coordinator.'),backend_unavailable:t('Safe automatic checkpoint capture is unavailable for this driver.'),identity_unavailable:t('Coordinator identity is not available for checkpoint capture.')};
    return <article key={network.id} class="panel" aria-label={network.name}>
      <span class={statusClass(badgeTone(network))}>{badge(network)}</span><h2>{network.name}</h2>
      <dl>
        <dt>{t('Requested state')}</dt><dd>{network.desired_state}</dd>
        <dt>{t('Start with daemon')}</dt><dd>{network.autostart ? t('Enabled') : t('Disabled')}</dd>
        <dt>{t('Reconnect to coordinator')}</dt><dd>{policyText(network)}</dd>
        <dt>{t('Coordinator')}</dt><dd>{network.coordinator_id ? network.coordinator_name || t('{name} radio', {name: network.name}) : t('Unassigned')}{network.on_backup && ' · ' + t('backup radio')}</dd><dt>{t('Driver')}</dt><dd>{network.coordinator_id ? network.backend : t('Not assigned')}</dd>
        <dt>{t('Channel')}</dt><dd>{network.coordinator_identity ? network.channel : t('Unknown')}</dd>
        <dt>{t('Requested power')}</dt><dd>{network.transmit_power_dbm==null?t('Keep coordinator setting'):network.transmit_power_dbm+' dBm'}</dd>
        <dt>{t('Observed power')}</dt><dd>{capabilities?.transmit_power_dbm==null?t('Unavailable'):capabilities.transmit_power_dbm+' dBm'}</dd>
        <dt>{t('Firmware')}</dt><dd title={network.firmware_version ? network.firmware : undefined}>{network.firmware_version || network.firmware || t('Unknown')}</dd>
        <dt>{t('Zigbee version')}</dt><dd>{zigbeeVersionLabel(network)}</dd>
        {network.key_table&&<><dt>{t('Zigbee 4.0 key table')}</dt><dd>{t('{used} of {size} in use',{used:network.key_table.used,size:network.key_table.size})}</dd></>}
        {network.coordinator_identity && <>
          <dt>{t('Coordinator IEEE')}</dt><dd>{network.coordinator_identity.coordinator_ieee}</dd>
          <dt>{t('Extended PAN')}</dt><dd>{network.coordinator_identity.extended_pan_id}</dd>
        </>}
        <dt>{t('Pairing window')}</dt><dd><PairingWindow network={network}/></dd>
        <dt>{t('Pairing scope')}</dt><dd>{capabilities ? scopeLabel(capabilities.permit_join_scope) : t('Unavailable until attached')}</dd>
      </dl>
      {capabilities && <details><summary>{t('Coordinator capabilities')}</summary><dl>
        {capabilities.protocol_version != null && <><dt>{t('Protocol version')}</dt><dd>{capabilities.protocol_version}</dd></>}
        {capabilities.api_framing != null && <><dt>{t('API framing mode')}</dt><dd>{capabilities.api_framing}</dd></>}
        <dt>{t('Firmware payload limit')}</dt><dd>{capabilities.max_aps_payload == null ? t('Not queried by this backend') : tn(capabilities.max_aps_payload, '{count} byte', '{count} bytes')}</dd>
        <dt>{t('Network creation')}</dt><dd>{capabilities.network_create ? t('Available') : t('Not available')}</dd>
        <dt>{t('Channel change')}</dt><dd>{capabilities.channel_management ? t('Available') : t('Not available')}</dd>
        <dt>{t('Pairing through one device')}</dt><dd>{capabilities.permit_join_via_router ? t('Available') : t('Not available')}</dd>
        <dt>{t('Pairing with a code')}</dt><dd>{capabilities.install_codes ? t('Available') : t('Not available')}</dd>
        <dt>{t('Security-state export')}</dt><dd>{capabilities.security_backup ? t('Available') : t('Not available')}</dd>
        <dt>{t('Security-state restore')}</dt><dd>{capabilities.security_restore ? t('Available') : t('Not available')}</dd>
      </dl></details>}
      <NetworkSecurity network={network} capabilities={capabilities}/>
      {network.progress && <p role="status">{progressText(String(network.progress.stage))} <progress aria-label={t('Network operation progress')} max={network.progress.total} value={network.progress.completed}/></p>}
      {created && network.state === 'stopped' && <p>{t('Network stopped. Devices and settings are retained.')}</p>}
      {!created && <p class="network-next" role="note">{t('This network has not been created yet. Create it on its coordinator, or restore a backup. Start only takes over a network the coordinator already holds.')}</p>}
      {network.state==='stopped'&&!transitioning&&checkpoint&&<p aria-label={t('Recovery checkpoint')}>{checkpointText[String(checkpoint)]||t('A fresh recovery checkpoint was not saved. Review the network warning before replacing its coordinator.')}</p>}
      {loading===network.id&&<p role="status">{t('Opening {network}…',{network:network.name})}</p>}
      {loadError?.id===network.id&&<p role="alert">{loadError?.message}</p>}
      <BackupNotice network={network} canMove={canManage&&canBackup} act={act}/>
      {network.blank_radio&&created&&network.state==='stopped'&&!transitioning&&<Suspense fallback={null}><BlankRadio network={network} networks={items} operations={operations} canManage={canManage} canBackup={canBackup} act={act} openBackups={()=>setBackup(network.id)} onOverwrite={receipt=>setOverwritten({network:network.id,receipt})}/></Suspense>}
      <ReconnectNotice network={network}/>
      <KeyTableNotice table={network.key_table}/>
      {network.error && network.diagnostic !== 'reconnect_stopped' && !created && ['coordinator_check_failed','no_saved_network','blank_radio'].includes(network.diagnostic) && <div role="alert" class="network-error"><p>{t('The coordinator holds no network to use. Create the network first, or restore a backup.')}</p><details><summary>{t('Technical details')}</summary><p>{network.error}</p></details></div>}
      {network.error && network.backend === 'zhs' && network.diagnostic === 'identity_mismatch' && network.state === 'stopped' && <div role="alert" class="network-error"><p>{t('This radio does not match the network\'s saved coordinator. If you replaced the radio, the gateway can move the network to it and keep its devices paired.')}</p>{canManage&&canBackup&&<button onClick={()=>setBackup(network.id)}>{t('Review moving the network')}</button>}<details><summary>{t('Technical details')}</summary><p>{network.error}</p></details></div>}
      <NetworkProblem network={network} operations={operations} canManage={canManage} canBackup={canBackup} act={act} checkRadio={canConfigure?()=>setView('coordinators'):undefined} edit={canConfigure?()=>void prepare(network,()=>setEditing(network.id)):canManage?()=>setSettingsFor(network.id):undefined}/>
      <div class="network-actions">
        <div class="action-row" role="group" aria-label={t('Run')}><span class="action-label" aria-hidden="true">{t('Run')}</span><div class="actions">
          {canManage&&!created&&<button class="primary" disabled={loading!==null} onClick={()=>void prepare(network,()=>setCreation(network.id))}>{resume?t('Resume creation'):t('Create network')}</button>}
          {(created || network.state === 'stopped') && <button disabled={!canManage || transitioning || network.state === 'ready' || !network.coordinator_id} aria-label={t('Start network')} onClick={() => act({kind:'network',id:network.id},'network.start',{},network.revision)}>{t('Start')}</button>}
          {(created || network.state !== 'stopped') && <button disabled={!canManage || transitioning || network.state === 'stopped'} aria-label={t('Stop network')} onClick={() => act({kind:'network',id:network.id},'network.stop',{},network.revision)}>{t('Stop')}</button>}
          {created && <button disabled={!canManage || transitioning || !network.coordinator_id} aria-label={t('Restart network')} onClick={() => act({kind:'network',id:network.id},'network.restart',{},network.revision)}>{t('Restart')}</button>}
                  </div></div>
        {canConfigure && created && <div class="action-row" role="group" aria-label={t('Connection')}><span class="action-label" aria-hidden="true">{t('Connection')}</span><div class="actions">
          <ReconnectSwitch network={network} operations={operations} disabled={transitioning || editing!==null}/>
        </div></div>}
        {created && <div class="action-row" role="group" aria-label={t('Pairing')}><span class="action-label" aria-hidden="true">{t('Pairing')}</span><div class="actions">
          <OpenPairing primary={canManage && network.state === 'ready'} disabled={!canManage || network.state !== 'ready'} open={seconds => act({kind: 'network', id: network.id}, 'network.permit_join', {seconds})}/>
          <button disabled={!canManage || network.state !== 'ready'} onClick={() => act({kind: 'network', id: network.id}, 'network.permit_join', {seconds: 0})}>{t('Close pairing')}</button>
          {capabilities?.permit_join_via_router&&<button aria-expanded={pairThrough===network.id} disabled={!canManage} onClick={()=>setPairThrough(pairThrough===network.id?null:network.id)}>{t('Pair through a specific device')}</button>}
          {capabilities?.install_codes&&<button aria-expanded={pairCode===network.id} disabled={!canManage} onClick={()=>setPairCode(pairCode===network.id?null:network.id)}>{t('Pair with a code')}</button>}
        </div></div>}
        {pairThrough===network.id&&capabilities?.permit_join_via_router&&<Suspense fallback={<p role="status">{t('Loading devices.')}</p>}><PairThrough key={network.id} network={network} act={act} close={()=>setPairThrough(null)}/></Suspense>}
        {pairCode===network.id&&capabilities?.install_codes&&<Suspense fallback={<p role="status">{t('Loading view…')}</p>}><PairWithCode key={network.id} network={network} act={act} close={()=>setPairCode(null)}/></Suspense>}
        {(created || canBackup) && <div class="action-row" role="group" aria-label={t('Tools')}><span class="action-label" aria-hidden="true">{t('Tools')}</span><div class="actions">
          {created && <button aria-expanded={checkup===network.id} disabled={loading!==null} onClick={()=>checkup===network.id?setCheckup(null):void prepare(network,()=>setCheckup(network.id))} aria-label={t('Check network health')}>{t('Health')}</button>}
          {created && <button disabled={loading!==null} aria-label={t('View network map')} onClick={()=>void prepare(network,()=>setMap(network.id))}>{t('Map')}</button>}
          {canBackup&&<button disabled={loading!==null} onClick={()=>void prepare(network,()=>setBackup(network.id))}>{t('Backups')}</button>}
          {canManage&&capabilities?.channel_management&&<button aria-expanded={channelFor===network.id} aria-label={t('Change channel')} onClick={()=>setChannelFor(channelFor===network.id?null:network.id)}>{t('Channel')}</button>}
          {canManage&&created&&<button aria-expanded={updatesFor===network.id} disabled={network.state!=='ready'&&updatesFor!==network.id} aria-label={t('Check all devices for updates')} onClick={()=>setUpdatesFor(updatesFor===network.id?null:network.id)}>{t('Updates')}</button>}
          {canManage&&capabilities?.network_key_rotation&&<button aria-expanded={keyFor===network.id} aria-label={t('Change the network key')} onClick={()=>setKeyFor(keyFor===network.id?null:network.id)}>{t('Network key')}</button>}
        </div></div>}
        {keyFor===network.id&&<Suspense fallback={<p role="status">{t('Loading view…')}</p>}><NetworkKey key={network.id} network={network} operations={operations} close={()=>setKeyFor(null)}/></Suspense>}
        {checkup===network.id&&<Suspense fallback={<p role="status">{t('Loading network health.')}</p>}><NetworkCheckup key={network.id} network={network} operations={operations} canManage={canManage} openDevice={openDevice}/></Suspense>}
        {channelFor===network.id&&capabilities?.channel_management&&<Suspense fallback={<p role="status">{t('Loading channel settings.')}</p>}><NetworkChannel key={network.id} network={network}/></Suspense>}
        {updatesFor===network.id&&<Suspense fallback={<p role="status">{t('Loading firmware updates.')}</p>}><NetworkUpdates key={network.id} network={network} canManage={canManage}/></Suspense>}
        {!canConfigure && canManage && <div class="action-row" role="group" aria-label={t('Manage')}><span class="action-label" aria-hidden="true">{t('Manage')}</span><div class="actions">
          <button aria-expanded={settingsFor===network.id} disabled={loading!==null} aria-label={t('Network settings')} onClick={()=>settingsFor===network.id?setSettingsFor(null):void prepare(network,()=>setSettingsFor(network.id))}>{t('Settings')}</button>
        </div></div>}
        {settingsFor===network.id&&!canConfigure&&<Suspense fallback={<p role="status">{t('Loading network settings.')}</p>}><NetworkOptions key={network.id} network={network} operations={operations} close={()=>setSettingsFor(null)}/></Suspense>}
        {canConfigure && <div class="action-row" role="group" aria-label={t('Manage')}><span class="action-label" aria-hidden="true">{t('Manage')}</span><div class="actions">
          <button disabled={transitioning || editing!==null || loading!==null} aria-label={t('Edit network')} onClick={()=>void prepare(network,()=>setEditing(network.id))}>{t('Edit')}</button>
          <button class="danger-outline" aria-expanded={removing===network.id} disabled={editing!==null || loading!==null} onClick={()=>removing===network.id?setRemoving(null):void prepare(network,()=>setRemoving(network.id))} aria-label={t('Remove network')}>{t('Remove')}</button>
        </div></div>}
        {removing===network.id&&<Suspense fallback={<p role="status">{t('Loading removal.')}</p>}><NetworkRemove key={network.id} network={network} canManage={canManage} canConfigure={canConfigure} operations={operations} act={act} close={()=>setRemoving(null)}/></Suspense>}
      </div>
    </article>;
  })}</div>
    </>}</>;
}
/** Security counters from the latest coordinator snapshot and the trust-center rules of the
 * attached session; key material is never shown. */
function NetworkSecurity({network,capabilities}:{network:Json;capabilities?:Json|null}) {
  const state=network.security,trust=capabilities?.trust_center;
  if(!state&&!network.coordinator_identity)return null;
  const used=state?state.nwk_frame_counter/4294967296*100:0;
  return <details><summary>{t('Network security')}</summary><dl>
    {state?<>
      <dt>{t('Network key sequence')}</dt><dd>{state.network_key_sequence}</dd>
      <dt>{t('Outgoing frame counter')}</dt><dd>{formatNumber(state.nwk_frame_counter)}{state.aps_frame_counter!=null&&` · ${t('APS {value}',{value:formatNumber(state.aps_frame_counter)})}`}<small class="field-help">{t('{percent}% of the counter range is used; the network key must change before it runs out.',{percent:formatNumber(used,{maximumFractionDigits:used<1?3:1})})}</small></dd>
      {state.hashed_trust_center_link_key!=null&&<><dt>{t('Trust center link key')}</dt><dd>{state.hashed_trust_center_link_key?t('Each device gets its own key derived from a hashed trust center key'):t('Devices share the trust center key')}</dd></>}
      <dt>{t('Devices with their own link key')}</dt><dd>{formatNumber(state.device_link_keys)}</dd>
      <dt>{t('Recorded')}</dt><dd>{formatDate(state.captured_at,'datetime')}</dd>
    </>:<><dt>{t('Counters')}</dt><dd>{t('Shown after the next coordinator snapshot.')}</dd></>}
    <dt>{t('Trust center')}</dt><dd>{!capabilities?t('Unavailable until attached'):trust?<>{trust.install_codes_required?t('New devices join only with an install code, while pairing is open.'):t('New devices join while pairing is open.')}{' '}{trust.trust_center_rejoins==='always'?t('A known device that rejoins without the network key gets it again at any time.'):t('A known device that rejoins without the network key gets it again only with its own link key or while pairing is open.')}</>:t('The coordinator firmware decides who may join and rejoin.')}</dd>
  </dl></details>;
}
/** The radio's key table nearly or completely full, as the latest checkpoint counted it: each
 * Zigbee 4.0 device with a negotiated key needs an entry. */
function KeyTableNotice({table}:{table?:Json|null}) {
  if(!table||table.used===0||table.size-table.used>Math.max(8,Math.floor(table.size/10)))return null;
  const full=table.used>=table.size;
  return <p class="key-table-notice">{full?t('The Zigbee 4.0 key table is full: all {size} keys are in use. New Zigbee 4.0 devices cannot get a key of their own.',{size:table.size})
    :t('The Zigbee 4.0 key table is nearly full: {used} of {size} keys are in use. New Zigbee 4.0 devices may not be able to join.',{used:table.used,size:table.size})}{' '}{t('Counted at {time}.',{time:formatDate(table.captured_at,'datetime')})}</p>;
}
