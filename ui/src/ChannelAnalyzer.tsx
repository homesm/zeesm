import type {RefObject} from 'preact';
import {useId,useRef,useState} from 'preact/hooks';
import type {Json} from './api';
import {InlineQuestion,useReturnFocus} from './ConfirmDialog';
import {t} from './i18n';
import {ChannelChart,ChannelTable,reasonText,scannedAt,seconds,useChannelScan} from './ChannelScan';
function Analyzer({network,canManage,heading}:{network:Json;canManage:boolean;heading:RefObject<HTMLHeadingElement>}){
  const scan=useChannelScan(network),[duration,setDuration]=useState(3),[confirming,setConfirming]=useState(false);
  const result=scan.result,running=network.state==='ready',button=useRef<HTMLButtonElement>(null),warning=useId();
  // The question takes focus while it is open; afterwards focus goes back to Scan, or to the
  // view's heading while the scan it started runs.
  useReturnFocus(confirming,button,heading);
  function start(){if(running&&!confirming){setConfirming(true);return}setConfirming(false);void scan.scan(duration)}
  return <>
    <div class="toolbar"><label>{t('Scan length')}<select value={duration} disabled={scan.running} onChange={e=>setDuration(Number(e.currentTarget.value))}>
      <option value={2}>{t('Quick, about {seconds} s',{seconds:seconds(2)})}</option><option value={3}>{t('Standard, about {seconds} s',{seconds:seconds(3)})}</option><option value={5}>{t('Thorough, about {seconds} s',{seconds:seconds(5)})}</option></select></label>
      <button ref={button} class="primary" disabled={!canManage||!scan.available||scan.running||confirming} onClick={start}>{scan.running?t('Scanning…'):result?t('Scan again'):t('Scan channels')}</button></div>
    {scan.action&&!scan.available&&<p role="status">{scan.reason}</p>}
    {confirming&&<InlineQuestion class="confirmation" label={t('Scan a running Zigbee network?')} describedBy={warning} onCancel={()=>setConfirming(false)}><h3>{t('{name} is running',{name:network.name})}</h3><p id={warning}>{t('During the scan its radio leaves channel {channel} for about {seconds} seconds. Devices may briefly lose contact, and messages sent in that time can be lost. Nothing is changed on the network.',{channel:network.channel,seconds:seconds(duration)})}</p><div class="actions"><button class="primary" onClick={start}>{t('Scan now')}</button><button data-initial-focus onClick={()=>setConfirming(false)}>{t('Cancel')}</button></div></InlineQuestion>}
    <ChannelChart result={result} scanning={scan.running}/>
    {scan.running&&<p role="status">{t('Listening on all 16 channels…')}</p>}
    {scan.error&&<p class="error" role="alert">{scan.error}</p>}
    {result&&!scan.running&&<>
      <div class="channel-verdict" aria-label={t('Recommendation')}><strong>{result.recommended_channel??'—'}</strong><div><h3>{result.reason==='current_good'?t('Stay on channel {channel}',{channel:result.recommended_channel}):t('Best channel: {channel}',{channel:result.recommended_channel??'—'})}</h3><p>{reasonText(result)}</p><p class="muted">{scannedAt(result)}{result.alternatives?.length?' · '+t('Also good: {channels}',{channels:result.alternatives.join(', ')}):''}</p></div></div>
      {running&&result.recommended_channel!==network.channel&&<p>{t('To move this network, use Change channel on its card in the network list. Sleeping devices may need to rejoin after a move.')}</p>}
      <ChannelTable result={result}/>
    </>}
    {!result&&!scan.running&&!scan.error&&scan.available&&<p class="muted">{t('No scan yet. A scan measures radio noise on channels 11 to 26 and suggests the quietest suitable channel.')}</p>}
  </>;
}
export default function ChannelAnalyzer({networks,canManage}:{networks:Json[];canManage:boolean}){
  const usable=networks.filter(n=>n.coordinator_id);
  const [chosen,setChosen]=useState<string>(()=>(usable.find(n=>n.state==='ready')||usable[0])?.id||'');
  const network=usable.find(n=>n.id===chosen)||usable[0],heading=useRef<HTMLHeadingElement>(null);
  return <section class="panel channel-analyzer" aria-label={t('Channel analyzer')}>
    <div><h2 ref={heading} tabIndex={-1}>{t('Channel analyzer')}</h2><p>{t('See how busy each Zigbee channel is around this radio. Wi-Fi, Bluetooth and microwave ovens share the 2.4 GHz band; a quieter channel gives more reliable devices.')}</p></div>
    {usable.length?<label>{t('Radio')}<select value={network?.id} onChange={e=>setChosen(e.currentTarget.value)}>{usable.map(n=><option key={n.id} value={n.id}>{t('{network} · {state}',{network:n.name,state:n.state==='ready'?t('running on channel {channel}',{channel:n.channel}):t('stopped')})}</option>)}</select></label>:<p class="empty">{t('Add a Zigbee network with a radio to scan channels.')}</p>}
    {network&&<Analyzer key={network.id} network={network} canManage={canManage} heading={heading}/>}
  </section>;
}
