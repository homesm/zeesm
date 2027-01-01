import {useEffect,useRef,useState} from 'preact/hooks';
import {api,collection,command,type Json} from './api';
import {t,formatDate} from './i18n';
import './channel.css';
export const SCAN='network.channel.scan';
const channels=Array.from({length:16},(_,i)=>i+11);
// 2.4 GHz geometry: Zigbee channel c is centred on 2405+5(c-11) MHz and 2 MHz wide;
// Wi-Fi channel n is centred on 2407+5n MHz and about 22 MHz wide.
const zigbee=(c:number)=>2405+5*(c-11),wifi=(n:number)=>2407+5*n;
export function wifiOverlap(c:number){const n=Array.from({length:13},(_,i)=>i+1).filter(w=>Math.abs(zigbee(c)-wifi(w))<12);return !n.length?'—':n.length===1?String(n[0]):`${n[0]}–${n[n.length-1]}`}
const x=(mhz:number)=>40+(mhz-2400)*580/85;
const levelLabel=(level:string)=>({quiet:t('Quiet'),moderate:t('Moderate'),busy:t('Busy')} as Record<string,string>)[level]||level;
// Approximate scan time for all sixteen channels, in seconds.
export const seconds=(duration:number)=>Math.max(1,Math.round(16*(2**duration+1)*15.36/1000));
export function reasonText(result:Json){
  const c=result.recommended_channel;
  const base=({quietest:t('Channel {channel} had the least interference in this scan.',{channel:c}),
    preferred:t('Channel {channel} is almost as quiet as the quietest channel and sits between the usual Wi-Fi channels, which suits most devices.',{channel:c}),
    current_good:t('The current channel {channel} is still among the quietest, so there is no need to move.',{channel:c}),
    no_readings:t('The radio returned no readings. Try the scan again.')} as Record<string,string>)[result.reason]||'';
  const caveat=c===26?t('Some older devices cannot use channel 26, and many send at lower power on it.'):c===11?t('Channel 11 shares its frequencies with Wi-Fi channel 1.'):'';
  const busy=result.recommended_level==='busy'?t('Every channel is busy here. Moving the coordinator away from Wi-Fi routers and USB 3 ports can help.'):'';
  return [base,caveat,busy].filter(Boolean).join(' ');
}
/** Spectrum view: Wi-Fi 1, 6 and 11 behind, one bar per Zigbee channel. Pure SVG and CSS. */
export function ChannelChart({result,scanning=false,selected,compact=false}:{result?:Json|null;scanning?:boolean;selected?:number;compact?:boolean}){
  const readings=new Map<number,Json>((result?.channels||[]).map((r:Json)=>[r.channel,r]));
  const best=result?.recommended_channel,current=result?.current_channel;
  const summary=result?t('Energy by channel. Recommended channel {channel}.',{channel:best??'—'}):t('No scan yet.');
  return <svg class={`channel-chart${scanning?' scanning':''}${compact?' compact':''}`} viewBox="0 0 640 230" role="img" aria-label={summary}>
    {[1,6,11].map(n=><g class="wifi" key={n}><path d={`M${x(wifi(n)-11)} 190 C${x(wifi(n)-6)} 30 ${x(wifi(n)+6)} 30 ${x(wifi(n)+11)} 190`}/><text x={x(wifi(n))} y="20">{t('Wi-Fi {channel}',{channel:n})}</text></g>)}
    <line class="axis" x1="34" x2="626" y1="190" y2="190"/>
    {channels.map((c,i)=>{const r=readings.get(c),h=r?Math.max(4,r.energy/255*150):6,cx=x(zigbee(c));
      return <g key={`${c}-${result?.scanned_at||''}`} class={`bar ${r?.level||'none'}${c===best?' best':''}${c===selected?' chosen':''}`}>
        <title>{r?t('Channel {channel}: {level}, energy {energy} of 255',{channel:c,level:levelLabel(r.level),energy:r.energy})+(r.rssi_dbm!=null?` (${r.rssi_dbm} dBm)`:''):t('Channel {channel}',{channel:c})}</title>
        <rect x={cx-11} y={190-h} width="22" height={h} rx="4" style={{animationDelay:i*35+'ms'}}/>
        <text class="label" x={cx} y="208">{c}</text>
        {c===best&&<text class="tag" x={cx} y={182-h}>★</text>}
        {c===current&&<text class="now" x={cx} y="224">{t('now')}</text>}
      </g>})}
    {scanning&&<line class="sweep" x1="40" x2="40" y1="30" y2="190"/>}
  </svg>;
}
export function ChannelTable({result}:{result:Json}){
  return <details class="channel-readings"><summary>{t('Channel readings')}</summary><div class="table-scroll compact" tabIndex={0} role="region" aria-label={t('Channel readings')}><table><thead><tr><th>{t('Channel')}</th><th>{t('Level')}</th><th>{t('Energy')}</th><th>{t('Overlaps Wi-Fi')}</th></tr></thead>
    <tbody>{result.channels.map((r:Json)=><tr key={r.channel}><td>{r.channel}</td><td>{levelLabel(r.level)}</td><td>{r.energy}/255{r.rssi_dbm!=null?` · ${r.rssi_dbm} dBm`:''}</td><td>{wifiOverlap(r.channel)}</td></tr>)}</tbody></table></div></details>;
}
const unavailable=(reason:string)=>({scan_unavailable:t('This radio\'s driver cannot measure channel noise. Channels 15, 20 and 25 are good defaults.'),
  network_start_required:t('This radio can measure channels only while a network is running on it. Channels 15, 20 and 25 are good defaults.'),
  coordinator_unassigned:t('Assign a radio to this network before scanning.'),
  network_busy:t('Wait until the network finishes starting or stopping, then scan.')} as Record<string,string>)[reason]||t('Scanning is not available right now.');
/** Availability, the latest saved result and one scan at a time for a network. */
export function useChannelScan(network:Json,history=true){
  const [action,setAction]=useState<Json|null>(null),[latest,setLatest]=useState<Json|null>(null),[running,setRunning]=useState(false),[error,setError]=useState('');
  const alive=useRef(true);useEffect(()=>{alive.current=true;return()=>{alive.current=false}},[]);
  useEffect(()=>{const c=new AbortController();setAction(null);api('actions?target_kind=network&target_id='+network.id,{signal:c.signal}).then(v=>setAction(v.items.find((a:Json)=>a.action===SCAN)||{available:false,unavailable_reason:'scan_unavailable'})).catch(e=>{if(!c.signal.aborted)setError(e.message)});return()=>c.abort()},[network.id,network.state,network.revision,network.lifecycle_operation]);
  useEffect(()=>{if(!history)return;const c=new AbortController();setLatest(null);collection('operations',c.signal).then(items=>setLatest(items.find(o=>o.action===SCAN&&o.target?.id===network.id&&o.status==='succeeded'&&o.result)||null)).catch(()=>{});return()=>c.abort()},[network.id,history]);
  async function scan(duration?:number){
    setRunning(true);setError('');
    try{
      const accepted=await command({kind:'network',id:network.id},SCAN,duration?{duration}:{},undefined,30000);
      const deadline=Date.now()+35000;let op=accepted;
      while(alive.current&&['queued','running'].includes(op.status)&&Date.now()<deadline){await new Promise(r=>setTimeout(r,400));op=await api('operations/'+accepted.operation_id)}
      if(!alive.current)return null;
      if(op.status==='succeeded'&&op.result){setLatest(op);return op.result}
      setError(op.error?.message||t('The scan did not finish ({status}). Nothing was changed.',{status:op.status}));
    }catch(e){if(alive.current)setError((e as Error).message)}finally{if(alive.current)setRunning(false)}
    return null;
  }
  return {action,available:!!action?.available,reason:action&&!action.available?unavailable(action.unavailable_reason):'',latest,result:latest?.result as Json|undefined,running,error,scan};
}
export function scannedAt(result:Json){return t('Scanned {time}',{time:formatDate(result.scanned_at)})}
