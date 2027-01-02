import {useEffect,useRef,useState} from 'preact/hooks';
import {api,command,type Json} from './api';
import {ConfirmDialog} from './ConfirmDialog';
import {t,formatDate} from './i18n';
import './touchlink.css';
export const SCAN='network.touchlink.scan';
const IDENTIFY='network.touchlink.identify',RESET='network.touchlink.reset',HUE='network.touchlink.hue_reset';
const unavailable=(reason:string)=>({touchlink_unavailable:t('This radio\'s driver or firmware cannot send Touchlink frames. Touchlink works with Silicon Labs (EmberZNet), Texas Instruments (Z-Stack), ESP32 (espzb) and ZigbeeHostStack coordinators.'),
  network_start_required:t('Start this network to use Touchlink.'),
  coordinator_unassigned:t('Assign a radio to this network before using Touchlink.'),
  network_unavailable:t('Wait until the network is running, then try again.')} as Record<string,string>)[reason]||t('Touchlink is not available right now.');
const hex=(value:number,digits:number)=>'0x'+value.toString(16).padStart(digits,'0');
/** Six hexadecimal digits each, separated by spaces or commas; at most 16. */
export function serials(text:string):{list:string[];error:string}{
  const list=text.split(/[\s,;]+/).map(s=>s.trim().toLowerCase()).filter(Boolean);
  if(!list.length)return {list,error:''};
  if(list.some(s=>!/^[0-9a-f]{6}$/.test(s)))return {list,error:t('Each serial number has six characters, 0-9 and A-F, as printed on the light.')};
  if(new Set(list).size!==list.length)return {list,error:t('A serial number is listed twice.')};
  if(list.length>16)return {list,error:t('Name at most 16 serial numbers at a time.')};
  return {list,error:''};
}
async function finish(id:string,alive:{current:boolean}):Promise<Json|null>{
  const deadline=Date.now()+75000;let op=await api('operations/'+id);
  while(alive.current&&['queued','running'].includes(op.status)&&Date.now()<deadline){await new Promise(r=>setTimeout(r,400));op=await api('operations/'+id)}
  return alive.current?op:null;
}
function Device({device,canManage,busy,onIdentify,onReset}:{device:Json;canManage:boolean;busy:boolean;onIdentify:(device:Json)=>void;onReset:(device:Json)=>void}){
  const [asking,setAsking]=useState(false);
  const signal=device.rssi_dbm!=null?t('{rssi} dBm',{rssi:device.rssi_dbm}):device.lqi!=null?t('LQI {lqi}',{lqi:device.lqi}):'—';
  return <li class="touchlink-device" aria-label={device.ieee}>
    <div class="touchlink-heading"><strong>{device.ieee}</strong><span class={`badge ${device.factory_new?'success':''}`}>{device.factory_new?t('Factory new'):t('On a network')}</span></div>
    <dl>
      <dt>{t('Channel')}</dt><dd>{device.channel}</dd>
      <dt>{t('Signal')}</dt><dd>{signal}</dd>
      {!device.factory_new&&<><dt>{t('Its network')}</dt><dd>{t('PAN {pan}, address {address}',{pan:hex(device.pan_id,4),address:hex(device.network_address,4)})}</dd></>}
      {device.device_id!=null&&<><dt>{t('Device type')}</dt><dd>{hex(device.device_id,4)}</dd></>}
    </dl>
    <div class="actions"><button disabled={!canManage||busy} onClick={()=>onIdentify(device)}>{t('Identify')}</button><button class="danger-outline" disabled={!canManage||busy||asking} onClick={()=>setAsking(true)}>{t('Factory reset')}</button></div>
    {asking&&<ConfirmDialog title={t('Reset {ieee} to factory settings?',{ieee:device.ieee})}
      description={t('The device forgets its network and returns to factory settings. Pair it again afterwards. The coordinator leaves its channel for a few seconds.')}
      confirmLabel={t('Reset to factory settings')} onCancel={()=>setAsking(false)} onConfirm={()=>{setAsking(false);onReset(device)}}/>}
  </li>;
}
function Panel({network,canManage}:{network:Json;canManage:boolean}){
  const [action,setAction]=useState<Json|null>(null),[scan,setScan]=useState<Json|null>(null),[running,setRunning]=useState<string|null>(null),[status,setStatus]=useState(''),[error,setError]=useState('');
  const [text,setText]=useState(''),[hueOpen,setHueOpen]=useState(false),[askingHue,setAskingHue]=useState(false);
  const alive=useRef(true);useEffect(()=>{alive.current=true;return()=>{alive.current=false}},[]);
  useEffect(()=>{const c=new AbortController();setAction(null);api('actions?target_kind=network&target_id='+network.id,{signal:c.signal}).then(v=>setAction(v.items.find((a:Json)=>a.action===SCAN)||{available:false,unavailable_reason:'touchlink_unavailable'})).catch(e=>{if(!c.signal.aborted)setError(e.message)});return()=>c.abort()},[network.id,network.state,network.revision]);
  const available=!!action?.available,busy=running!==null;
  // Resets name the network's revision, so a network that changed meanwhile refuses them.
  async function run(kind:string,args:Json,progress:string,done:(op:Json)=>void,revision?:string){
    setError('');setStatus(progress);
    try{
      const accepted=await command({kind:'network',id:network.id},kind,args,revision,60000);
      setRunning(accepted.operation_id);
      const op=await finish(accepted.operation_id,alive);
      if(!op)return;
      if(op.status==='succeeded')done(op);
      else if(op.status==='cancelled')setStatus(t('Stopped. The coordinator is back on channel {channel}.',{channel:network.channel}));
      else{setStatus('');setError(op.error?.message||t('Touchlink did not finish ({status}).',{status:op.status}))}
    }catch(e){if(alive.current){setStatus('');setError((e as Error).message)}}
    finally{if(alive.current)setRunning(null)}
  }
  async function cancel(){
    if(!running)return;
    try{await api(`operations/${running}/cancel`,{method:'POST',body:JSON.stringify({request_id:crypto.randomUUID(),admit_before:new Date(Date.now()+30000).toISOString()})})}
    catch(e){setError((e as Error).message)}
  }
  const startScan=()=>run(SCAN,{},t('Looking for Touchlink devices on channels 11 to 26…'),op=>{setScan(op.result);setStatus(op.result.devices.length?'':t('No Touchlink device answered. Hold the device within about 50 cm of the coordinator, switch it on and scan again.'))});
  const identify=(device:Json)=>run(IDENTIFY,{ieee:device.ieee,channel:device.channel,duration:10},t('Asking {ieee} to identify…',{ieee:device.ieee}),()=>setStatus(t('{ieee} should blink or beep for about 10 seconds.',{ieee:device.ieee})));
  const reset=(device:Json)=>run(RESET,{ieee:device.ieee,channel:device.channel},t('Resetting {ieee}…',{ieee:device.ieee}),op=>{
    setStatus(op.result.factory_new===true?t('{ieee} is factory new now. Open a pairing window to add it to this network.',{ieee:op.result.ieee}):t('The reset was sent to {ieee}. It did not answer afterwards; if it still works on its old network, bring it closer and try again.',{ieee:op.result.ieee}));
    setScan(null)},network.revision);
  const parsed=serials(text);
  const hueReset=()=>run(HUE,{serial_numbers:parsed.list},t('Sending the Hue reset on every channel…'),op=>{setText('');setStatus(t('The reset was sent on {count} channels.',{count:op.result.channels_sent.length}))},network.revision);
  return <>
    {action&&!available&&<p role="status">{unavailable(action.unavailable_reason)}</p>}
    <p class="muted">{t('Touchlink finds lights and plugs nearby that are not part of this network, even when they belong to another one. While it runs, the coordinator leaves channel {channel} for about ten seconds; devices on this network may miss messages during that time.',{channel:network.channel})}</p>
    <div class="toolbar"><button class="primary" disabled={!canManage||!available||busy} onClick={()=>void startScan()}>{scan?t('Scan again'):t('Scan for Touchlink devices')}</button>
      {busy&&<button onClick={()=>void cancel()}>{t('Stop')}</button>}</div>
    {status&&<p role="status">{status}</p>}
    {error&&<p class="error" role="alert">{error}</p>}
    {scan&&<section aria-label={t('Touchlink devices found')}>
      <p class="muted">{t('Scanned {time}',{time:formatDate(scan.scanned_at)})}{scan.truncated?' · '+t('{count} more devices answered than can be listed.',{count:scan.truncated}):''}</p>
      {scan.devices.length?<ul role="list" class="touchlink-devices">{scan.devices.map((d:Json)=><Device key={d.ieee} device={d} canManage={canManage} busy={busy} onIdentify={identify} onReset={device=>void reset(device)}/>)}</ul>:<p class="empty">{t('No devices found.')}</p>}
    </section>}
    <details class="touchlink-hue" open={hueOpen} onToggle={e=>setHueOpen((e.currentTarget as HTMLDetailsElement).open)}><summary>{t('Reset Philips Hue lights by serial number')}</summary>
      <p class="muted">{t('Hue lights print a six-character serial number on the bulb or its box. The reset is sent on every channel, takes about 16 seconds and gets no answer: switch the light on and watch it blink.')}</p>
      <label>{t('Serial numbers')}<input value={text} placeholder="A1B2C3" disabled={busy} onInput={e=>{setText(e.currentTarget.value);setAskingHue(false)}}/></label>
      {parsed.error&&<p class="error" role="alert">{parsed.error}</p>}
      <div class="actions"><button class="danger-outline" disabled={!canManage||!available||busy||askingHue||!parsed.list.length||Boolean(parsed.error)} onClick={()=>setAskingHue(true)}>{t('Reset Hue lights')}</button></div>
      {askingHue&&<ConfirmDialog title={t('Reset these Hue lights to factory settings?')}
        description={t('The Hue lights with the serial numbers {serials} forget their network and return to factory settings.',{serials:parsed.list.join(', ')})}
        confirmLabel={t('Reset to factory settings')} onCancel={()=>setAskingHue(false)} onConfirm={()=>{setAskingHue(false);void hueReset()}}/>}
    </details>
  </>;
}
export default function Touchlink({networks,canManage}:{networks:Json[];canManage:boolean}){
  const usable=networks.filter(n=>n.coordinator_id);
  const [chosen,setChosen]=useState<string>(()=>(usable.find(n=>n.state==='ready')||usable[0])?.id||'');
  const network=usable.find(n=>n.id===chosen)||usable[0];
  return <section class="panel touchlink" aria-label={t('Touchlink')}>
    <div><h2>{t('Touchlink')}</h2><p>{t('Find, identify and factory reset Touchlink lights close to a coordinator, for example a light that belongs to another system or that you cannot reset with its switch.')}</p></div>
    {usable.length?<label>{t('Coordinator')}<select value={network?.id} onChange={e=>setChosen(e.currentTarget.value)}>{usable.map(n=><option key={n.id} value={n.id}>{t('{network} · {state}',{network:n.name,state:n.state==='ready'?t('running on channel {channel}',{channel:n.channel}):t('stopped')})}</option>)}</select></label>:<p class="empty">{t('Add a Zigbee network with a radio to use Touchlink.')}</p>}
    {network&&<Panel key={network.id} network={network} canManage={canManage}/>}
  </section>;
}
