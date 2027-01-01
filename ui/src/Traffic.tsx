import {useEffect,useRef,useState} from 'preact/hooks';
import {api,command,settled,type Json} from './api';
import {formatDate,formatNumber,formatRelative,t,tn} from './i18n';
import {SAMPLE_MS,sample,trend} from './trafficHistory';
import {Sparkline,TrendChart,TrendTable} from './TrafficTrend';
import './traffic.css';

// One network's traffic statistics: read when the view opens, when the network changes, when
// Refresh is pressed and after the setting changes, and while counting every SAMPLE_MS when the
// page is visible, for the one-hour trend this page keeps. While the setting is off the gateway
// holds nothing for it, and the view says what switching it on costs.
const badge=(severity:string)=>({attention:['warning',t('Needs attention')],tip:['tip',t('Tip')],good:['success',t('Fine')]} as Record<string,string[]>)[severity]??['',severity];
const number=(value:unknown)=>Number(value)||0;
const CLUSTERS:Record<number,()=>string>={0x0001:()=>t('Battery'),0x0402:()=>t('Temperature'),0x0403:()=>t('Pressure'),0x0405:()=>t('Humidity'),0x0702:()=>t('Energy meter'),0x0b04:()=>t('Electrical measurement')};
const cluster=(id:number)=>CLUSTERS[id]?.()??`0x${id.toString(16).padStart(4,'0')}`;
const ATTRIBUTES:Record<string,()=>string>={'1/33':()=>t('battery level'),'2818/1285':()=>t('voltage'),'2818/1288':()=>t('current'),'2818/1291':()=>t('power')};
const attribute=(c:number,a:number)=>ATTRIBUTES[`${c}/${a}`]?.()??t('measured value');
const duration=(seconds:number)=>seconds<120?tn(seconds,'{count} second','{count} seconds'):seconds<7200?tn(Math.round(seconds/60),'{count} minute','{count} minutes'):tn(Math.round(seconds/3600),'{count} hour','{count} hours');

// Plain words for one finding, chosen by its stable code.
function describe(finding:Json):string {
  const p=finding.params||{},count=number(p.count);
  switch(finding.code){
    case 'all_quiet':return tn(number(p.devices),'Nothing needs attention. {count} device sent {messages} messages.','Nothing needs attention. {count} devices sent {messages} messages.',{messages:formatNumber(number(p.messages))});
    case 'short_window':return t('Counting started {time}. The figures are more reliable after {minutes} minutes.',{time:formatRelative(Date.now()-number(p.seconds)*1000),minutes:Math.round(number(p.recommended_seconds)/60)});
    case 'chatty_device':return tn(count,'{count} device reports far more often than it needs to, filling the radio channel. Make it report less often, or only on a larger change.','{count} devices report far more often than they need to, filling the radio channel. Make them report less often, or only on a larger change.');
    case 'repeated_reports':return tn(count,'{count} device keeps reporting values that did not change. A larger reportable change lets it stay quiet until something changes.','{count} devices keep reporting values that did not change. A larger reportable change lets them stay quiet until something changes.');
    case 'busy_channel':return tn(number(p.failures),'A command failed {count} time because the radio channel was busy. Wi-Fi or other 2.4 GHz equipment may interfere; the channel analyzer shows how busy each channel is.','Commands failed {count} times because the radio channel was busy. Wi-Fi or other 2.4 GHz equipment may interfere; the channel analyzer shows how busy each channel is.');
    case 'unacknowledged':return tn(count,'{count} device did not acknowledge or answer commands several times. It may be out of range, asleep or switched off.','{count} devices did not acknowledge or answer commands several times. They may be out of range, asleep or switched off.');
    case 'route_requests':return t('{failures} failed deliveries made the network search for routes. Estimate: {min} to {max} broadcast frames across {routers} routers, about {airtime} of airtime. Remove devices that are gone for good, and bring the others back into range.',{failures:formatNumber(number(p.failures)),min:formatNumber(number(p.frames_min)),max:formatNumber(number(p.frames_max)),routers:number(p.routers),airtime:`${formatNumber(number(p.airtime_ms))} ms`});
    case 'coordinator_busy':return tn(number(p.failures),'The coordinator had no room for a command {count} time. Sending one command to a group instead of many to single devices eases the load.','The coordinator had no room for commands {count} times. Sending one command to a group instead of many to single devices eases the load.');
    case 'radio_link':return t('The connection to the coordinator lost data {input} times and dropped {lost} times. Check its cable, power supply or network connection.',{input:number(p.input_lost),lost:number(p.link_lost)});
    case 'expired':return tn(count,'{count} sleeping device did not collect a command held for it in time.','{count} sleeping devices did not collect commands held for them in time.');
    case 'time_requests':return tn(count,'{count} device asks the gateway for the time unusually often.','{count} devices ask the gateway for the time unusually often.');
    default:return t('Unknown result.');
  }
}
// The figure shown beside each affected device.
function detail(code:string,device:Json):string {
  switch(code){
    case 'chatty_device':return t('{rate} a minute, up to {peak} a second, {share}% of all messages',{rate:formatNumber(number(device.per_minute)),peak:number(device.peak_per_second),share:formatNumber(number(device.share_percent))});
    case 'repeated_reports':return t('{repeats} unchanged of {messages} ({percent}%)',{repeats:formatNumber(number(device.repeats)),messages:formatNumber(number(device.messages)),percent:formatNumber(number(device.repeat_percent))});
    case 'time_requests':return tn(number(device.time_requests),'{count} request','{count} requests');
    default:return typeof device.failures==='number'?tn(device.failures,'{count} failure','{count} failures'):'';
  }
}
function Suggestions({items}:{items:Json[]}) {
  if(!items?.length)return null;
  return <ul role="list" class="traffic-suggestions" aria-label={t('Suggested reporting')}>{items.map(s=><li key={`${s.endpoint}/${s.cluster}/${s.attribute}`}>
    {t('{cluster} {attribute}: every {minimum} to {maximum} seconds, on a change of {change} (raw units)',{cluster:cluster(s.cluster),attribute:attribute(s.cluster,s.attribute),minimum:s.minimum_interval,maximum:s.maximum_interval,change:s.reportable_change})}
  </li>)}</ul>;
}
function Devices({finding,open}:{finding:Json;open:(id:string)=>void}) {
  const items:Json[]=finding.resources||[],more=(number(finding.params?.count)||items.length)-items.length;
  if(!items.length)return null;
  return <ul role="list" class="checkup-devices" aria-label={t('Affected devices')}>
    {items.map(device=><li key={device.id}><button class="link" onClick={()=>open(device.id)}>{device.name}</button> <span class="muted">{detail(finding.code,device)}</span><Suggestions items={device.suggestions}/></li>)}
    {more>0&&<li class="muted">{tn(more,'and {count} more','and {count} more')}</li>}
  </ul>;
}
const kib=(bytes:number)=>t('{value} KiB',{value:formatNumber(bytes/1024,{maximumFractionDigits:1})});
const failed=(device:Json)=>Object.values(device.failures||{}).reduce((sum:number,count)=>sum+number(count),0);

export default function Traffic({networks,resources,canManage,openDevice}:{networks:Json[];resources:Json[];canManage:boolean;openDevice:(id:string)=>void}) {
  const [network,setNetwork]=useState(''),[record,setRecord]=useState<Json|null>(null),[busy,setBusy]=useState(false),[error,setError]=useState(''),[switching,setSwitching]=useState(false);
  const current=useRef<AbortController|null>(null),loading=useRef(false);
  const chosen=networks.find(n=>n.id===network)||networks[0];
  // A sample read for the trend is quiet: it shows no progress, keeps an earlier error and never
  // replaces a read already under way.
  async function load(quiet=false) {
    if(quiet&&loading.current)return;
    current.current?.abort();
    if(!chosen)return;
    const controller=new AbortController();current.current=controller;loading.current=true;
    if(!quiet){setBusy(true);setError('')}
    try{const value=await api(`networks/${chosen.id}/traffic`,{signal:controller.signal});if(!controller.signal.aborted){sample(chosen.id,value);setRecord(value)}}
    catch(cause){if(!controller.signal.aborted)setError((cause as Error).message)}
    finally{if(!controller.signal.aborted){loading.current=false;if(!quiet)setBusy(false)}}
  }
  useEffect(()=>{setRecord(null);void load();return()=>current.current?.abort()},[chosen?.id]);
  // While counting, the trend samples the counters; a hidden page pauses it and reads again on return.
  const counting=!!record?.enabled;
  useEffect(()=>{
    if(!counting)return;
    const tick=()=>{if(!document.hidden)void load(true)};
    const timer=setInterval(tick,SAMPLE_MS);
    document.addEventListener('visibilitychange',tick);
    return()=>{clearInterval(timer);document.removeEventListener('visibilitychange',tick)};
  },[counting,chosen?.id]);
  async function toggle(on:boolean) {
    setSwitching(true);setError('');
    // The setting applies when the operation finishes; the record is read after that.
    try{
      const outcome=await settled(await command({kind:'network',id:chosen.id},'network.settings.set',{traffic_statistics:on},chosen.revision),30000);
      await load();
      if(outcome.status!=='succeeded')setError(outcome.error?.message||t('Network settings {status}.',{status:outcome.status}));
    }
    catch(cause){setError((cause as Error).message)}
    finally{setSwitching(false)}
  }
  if(!chosen)return <section class="panel"><h2>{t('Traffic')}</h2><p class="empty">{t('There is no Zigbee network yet.')}</p></section>;
  const devices=resources.filter(r=>r.network_id===chosen.id).length;
  const totals=record?.totals,findings:Json[]=record?.findings||[];
  const hour=chosen?trend(chosen.id):null,failing=!!hour?.slots.some(slot=>(slot.failures??0)>0);
  const needs=record?.attention?tn(record.attention,'{count} thing needs attention','{count} things need attention'):t('Nothing needs attention');
  const summary=record?.tips?t('{attention}, {tips}',{attention:needs,tips:tn(record.tips,'{count} tip','{count} tips')}):needs;
  return <section class="panel traffic" aria-label={t('Traffic')} aria-busy={busy||switching}>
    <div class="editor-heading"><h2>{t('Traffic')}</h2>
      {networks.length>1&&<label>{t('Zigbee network')}<select value={chosen.id} onChange={e=>setNetwork(e.currentTarget.value)}>{networks.map(n=><option key={n.id} value={n.id}>{n.name}</option>)}</select></label>}
      {record?.enabled&&<button disabled={busy} onClick={()=>void load()}>{busy?t('Refreshing…'):t('Refresh')}</button>}
    </div>
    {error&&<p class="error" role="alert">{error}</p>}
    {!record?!error&&<p role="status">{t('Loading traffic statistics…')}</p>:!record.enabled?<div class="traffic-off">
      <p>{t('Traffic statistics are off for {network}. When on, the gateway counts the messages each device sends and the commands to devices that fail, so this page can point out chatty devices, repeated reports and delivery problems.',{network:chosen.name})}</p>
      <p>{tn(devices,'Memory: about {bytes} bytes per device while on, about {total} for the {count} device of this network. Switching it off frees that memory.','Memory: about {bytes} bytes per device while on, about {total} for the {count} devices of this network. Switching it off frees that memory.',{bytes:number(record.bytes_per_device),total:kib(devices*number(record.bytes_per_device))})}</p>
      {canManage?<button class="primary" disabled={switching} onClick={()=>void toggle(true)}>{switching?t('Switching on…'):t('Start counting')}</button>:<p class="hint">{t('Switching traffic statistics on needs permission to manage the network.')}</p>}
    </div>:<>
      <p class="traffic-window" role="status"><strong>{summary}</strong> <span class="muted">{t('Counting since {date} ({duration}).',{date:formatDate(record.since),duration:duration(number(record.duration_seconds))})}</span></p>
      <dl class="traffic-totals">
        <div><dt>{t('Messages')}</dt><dd>{formatNumber(number(totals?.messages))}</dd></div>
        <div><dt>{t('Unchanged reports')}</dt><dd>{formatNumber(number(totals?.repeats))}</dd></div>
        <div><dt>{t('Failed commands')}</dt><dd>{formatNumber(failed(totals||{}))}</dd></div>
        <div><dt>{t('Channel use (estimate)')}</dt><dd>{formatNumber(number(totals?.channel_percent),{maximumFractionDigits:1})}%</dd></div>
        <div><dt>{t('Memory used')}</dt><dd>{kib(number(record.memory_bytes))}</dd></div>
      </dl>
      {hour&&<section class="traffic-hour" aria-label={t('Last hour')}>
        <TrendChart slots={hour.slots} series="messages" title={t('Messages per minute')}/>
        {failing&&<TrendChart slots={hour.slots} series="failures" title={t('Failed commands per minute')}/>}
        <p class="hint">{hour.collected?tn(hour.collected,'This page collected {count} minute while it was open, reading the counters every 30 seconds. The gateway keeps no history: the chart starts again when the page reloads.','This page collected {count} minutes while it was open, reading the counters every 30 seconds. The gateway keeps no history: the chart starts again when the page reloads.'):t('This page reads the counters every 30 seconds while it is open and shows the last hour here. The gateway keeps no history: the chart starts again when the page reloads.')}</p>
        <TrendTable slots={hour.slots}/>
      </section>}
      <ul role="list" class="checkup-findings">{findings.map((finding,i)=>{const [tone,label]=badge(finding.severity);return <li key={finding.code+i} class={'checkup-finding '+finding.severity}>
        <span class={'badge '+tone}>{label}</span><p>{describe(finding)}</p><Devices finding={finding} open={openDevice}/>
      </li>})}</ul>
      {record.devices.length>0&&<div class="table-scroll" tabIndex={0} role="region" aria-label={t('Busiest devices')}><table class="traffic-devices">
        <caption>{tn(record.devices_total,'Busiest devices: {shown} of {count} counted','Busiest devices: {shown} of {count} counted',{shown:record.devices.length})}</caption>
        <thead><tr><th scope="col">{t('Device')}</th><th scope="col">{t('Messages')}</th><th scope="col">{t('Per minute')}</th><th scope="col">{t('Peak a second')}</th><th scope="col">{t('Unchanged')}</th><th scope="col">{t('LQI average')}</th><th scope="col">{t('Failed commands')}</th><th scope="col">{t('Last hour')}</th></tr></thead>
        <tbody>{record.devices.map((d:Json)=><tr key={d.id}>
          <th scope="row"><button class="link" onClick={()=>openDevice(d.id)}>{d.name}</button></th>
          <td>{formatNumber(number(d.messages))}</td><td>{formatNumber(number(d.per_minute))}</td><td>{d.peak_per_second}</td>
          <td>{formatNumber(number(d.repeat_percent))}%</td><td>{d.lqi_average==null?'–':formatNumber(d.lqi_average)}</td><td>{failed(d)}</td><td><Sparkline values={hour?.devices.get(d.id)??[]}/></td>
        </tr>)}</tbody>
      </table></div>}
      {record.scope==='devices'&&<p class="hint">{t('This covers only the devices you can access. Network-wide figures need access to the whole network.')}</p>}
      <p class="hint">{t('Counting started when traffic statistics were switched on and starts again when the gateway restarts. Channel use and route searches are estimates from frame sizes, not radio measurements.')}</p>
      {canManage&&<div class="actions"><button disabled={switching} onClick={()=>void toggle(false)}>{switching?t('Switching off…'):t('Stop counting and free the memory')}</button></div>}
    </>}
  </section>;
}
