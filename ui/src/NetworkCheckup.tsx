import {useEffect,useRef,useState} from 'preact/hooks';
import {api,command,type Json} from './api';
import {formatDate,formatRelative,t,tn} from './i18n';

// Placeholder for a device name that is shown as a link inside translated text.
const ROUTER='\u0001';
const badge=(severity:string)=>({attention:['warning',t('Needs attention')],tip:['tip',t('Tip')],good:['success',t('Fine')]} as Record<string,string[]>)[severity]??['',severity];

// Plain words for one finding, chosen by its stable code; device names are links beside it.
function describe(finding:Json,network:Json):string {
  const p=finding.params||{},count=Number(p.count)||0;
  switch(finding.code){
    case 'all_good':return p.devices?tn(p.devices,'Nothing needs attention. {count} device checked.','Nothing needs attention. {count} devices checked.'):t('Nothing needs attention. This network has no devices yet.');
    case 'network_not_running':return t('{network} is not running, so its devices cannot be checked. Start the network first.',{network:network.name});
    case 'offline_now':return p.power==='battery'
      ?tn(count,'{count} battery device has not reported for a long time. Its battery may be empty, or it may be out of range.','{count} battery devices have not reported for a long time. Their batteries may be empty, or they may be out of range.')
      :tn(count,'{count} plugged-in device is offline. Check that it has power and is within range.','{count} plugged-in devices are offline. Check that they have power and are within range.');
    case 'unstable_device':return tn(count,'{count} device went offline several times since the gateway started. It may be at the edge of range or losing power.','{count} devices went offline several times since the gateway started. They may be at the edge of range or losing power.');
    case 'weak_signal':return tn(count,'{count} device has a weak signal. Move it closer to the gateway or add a plugged-in device in between.','{count} devices have a weak signal. Move them closer to the gateway or add a plugged-in device in between.');
    case 'single_parent':return tn(count,'{count} device connects through {router}. Keep it plugged in.','{count} devices connect through {router}. Keep it plugged in.',{router:ROUTER});
    case 'few_routers':return p.routers
      ?tn(p.routers,'{battery} battery devices rely on {count} plugged-in device that passes signals on. Another smart plug or bulb would make the network sturdier.','{battery} battery devices rely on {count} plugged-in devices that pass signals on. Another smart plug or bulb would make the network sturdier.',{battery:Number(p.battery_devices)||0})
      :tn(Number(p.battery_devices)||0,'{count} battery device talks to the gateway directly, because no plugged-in device passes signals on. A smart plug or bulb in between would make the network sturdier.','{count} battery devices talk to the gateway directly, because no plugged-in device passes signals on. A smart plug or bulb in between would make the network sturdier.');
    case 'not_in_map':return tn(count,'The last network map did not see {count} device. It may have joined after the scan or have an unreliable connection.','The last network map did not see {count} devices. They may have joined after the scan or have unreliable connections.');
    case 'stale_or_missing_map':return p.map==='missing'?t('No network map has been scanned yet.'):typeof p.age_seconds==='number'?t('The network map was last scanned {time}.',{time:formatRelative(Date.now()-p.age_seconds*1000)}):t('The network map is old.');
    default:return t('Unknown result.');
  }
}
function Text({finding,network,open}:{finding:Json;network:Json;open:(id:string)=>void}) {
  const text=describe(finding,network),router=finding.params?.router;
  if(finding.code!=='single_parent'||!router||!text.includes(ROUTER))return <>{text}</>;
  const [before,...after]=text.split(ROUTER);
  return <>{before}<button class="link" onClick={()=>open(router.id)}>{router.name}</button>{after.join(router.name)}</>;
}
function Devices({finding,open}:{finding:Json;open:(id:string)=>void}) {
  const items:Json[]=finding.resources||[],more=(Number(finding.params?.count)||items.length)-items.length;
  if(!items.length)return null;
  return <ul role="list" class="checkup-devices" aria-label={t('Affected devices')}>
    {items.map(device=><li key={device.id}><button class="link" onClick={()=>open(device.id)}>{device.name}</button>{typeof device.offline_count==='number'&&<span class="muted"> {tn(device.offline_count,'({count} time)','({count} times)')}</span>}</li>)}
    {more>0&&<li class="muted">{tn(more,'and {count} more','and {count} more')}</li>}
  </ul>;
}

// Computed by the gateway on request from what it already knows; it is read when the
// panel opens and when Check again is pressed, never on a timer, and sends no radio traffic.
export default function NetworkCheckup({network,operations,canManage,openDevice}:{network:Json;operations:Json[];canManage:boolean;openDevice:(id:string)=>void}) {
  const [result,setResult]=useState<Json|null>(null),[busy,setBusy]=useState(false),[error,setError]=useState('');
  const [receipt,setReceipt]=useState<Json|null>(null),[scanning,setScanning]=useState(false),[scanError,setScanError]=useState('');
  const current=useRef<AbortController|null>(null),rechecked=useRef('');
  async function load() {
    current.current?.abort();
    const controller=new AbortController();current.current=controller;
    setBusy(true);setError('');
    try{const value=await api(`networks/${network.id}/checkup`,{signal:controller.signal});if(!controller.signal.aborted)setResult(value)}
    catch(cause){if(!controller.signal.aborted)setError((cause as Error).message)}
    finally{if(!controller.signal.aborted)setBusy(false)}
  }
  useEffect(()=>{void load();return()=>current.current?.abort()},[network.id]);
  // The map scan the person started here; check again once when it succeeds.
  const scan=receipt&&(operations.find(o=>o.operation_id===receipt.operation_id)||receipt);
  const active=scanning||['queued','running'].includes(scan?.status);
  useEffect(()=>{
    if(!scan||rechecked.current===scan.operation_id||['queued','running'].includes(scan.status))return;
    rechecked.current=scan.operation_id;
    if(scan.status==='succeeded')void load();
    else setScanError(scan.error?.message||t('The map scan did not finish ({status}).',{status:scan.status}));
  },[scan?.status]);
  async function scanMap() {
    setScanning(true);setScanError('');
    try{setReceipt(await command({kind:'network',id:network.id},'network.map.scan',{},undefined,120000))}
    catch(cause){setScanError((cause as Error).message)}
    finally{setScanning(false)}
  }
  const findings:Json[]=result?.findings||[];
  const needs=result?.attention?tn(result.attention,'{count} thing needs attention','{count} things need attention'):t('Nothing needs attention');
  const summary=result?.tips?t('{attention}, {tips}',{attention:needs,tips:tn(result.tips,'{count} tip','{count} tips')}):needs;
  return <section class="network-checkup" aria-label={t('Network health')} aria-busy={busy}>
    <div class="editor-heading"><h3>{t('Network health')}</h3><button disabled={busy} onClick={()=>void load()}>{busy&&result?t('Checking…'):t('Check again')}</button></div>
    {error&&<p class="error" role="alert">{error}</p>}
    {!result?!error&&<p role="status">{t('Checking the network…')}</p>:<>
      <p class="checkup-summary" role="status"><strong>{summary}</strong> <span class="muted">{t('Checked {date}',{date:formatDate(result.checked_at)})}</span></p>
      <ul role="list" class="checkup-findings">{findings.map((finding,i)=>{const [tone,label]=badge(finding.severity);return <li key={finding.code+i} class={'checkup-finding '+finding.severity}>
        <span class={'badge '+tone}>{label}</span>
        <p><Text finding={finding} network={network} open={openDevice}/></p>
        <Devices finding={finding} open={openDevice}/>
        {finding.code==='stale_or_missing_map'&&<div class="checkup-map">
          <p>{t('Scan the network map first for fuller advice.')}</p>
          <button class="primary" disabled={!canManage||network.state!=='ready'||active} onClick={()=>void scanMap()}>{active?t('Scanning the map…'):t('Scan network map')}</button>
          {!canManage&&<p class="hint">{t('Scanning the map needs permission to manage the network.')}</p>}
        </div>}
      </li>})}</ul>
      {scanError&&<p class="error" role="alert">{scanError}</p>}
      {result.scope==='devices'&&<p class="hint">{t('This covers only the devices you can access. Advice from the network map needs access to the whole network.')}</p>}
      <p class="hint">{t('The check uses what the gateway already knows and sends nothing to your devices. Offline counts start when the gateway starts.')}</p>
    </>}
  </section>;
}
