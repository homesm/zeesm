import {useState} from 'preact/hooks';
import {api, type Json} from './api';
import {ManagementOperation} from './ManagementOperation';
import {t} from './i18n';
const channels=Array.from({length:16},(_,i)=>i+11);
const other=(current:number)=>current===26?25:Math.min(26,current+1);
export default function NetworkChannel({network}:{network:Json}){
  const [channel,setChannel]=useState<number>(other(network.channel)),[outcome,setOutcome]=useState('');
  return <section aria-label={t('Radio channel')}><h3>{t('Radio channel')}</h3><label>{t('New channel')} <select value={channel} onChange={e=>setChannel(Number(e.currentTarget.value))}>{channels.map(c=><option key={c} value={c} disabled={c===network.channel}>{c===network.channel?t('{channel} (current)',{channel:c}):c}</option>)}</select></label>
    <ManagementOperation key={channel} api={api} label={t('Move to channel {channel}',{channel})} question={t('Move {network} to channel {channel}?',{network:network.name,channel})} description={t('Move this network from channel {from} to channel {to}. Routers and awake devices follow the coordinator\'s broadcast; sleeping end devices that miss it must rejoin or be paired again.',{from:network.channel,to:channel})} request={{target:{kind:'network',id:network.id},action:'network.channel.set',arguments:{channel},expected_revision:network.revision,timeout_ms:30000}} onComplete={op=>{if(op.status==='succeeded'){setOutcome(t('Coordinator now reports channel {channel}. {impact}',{channel:op.result.channel,impact:op.result.rejoin_impact||''}));setChannel(other(op.result.channel))}else setOutcome(t('Channel change outcome: {status}. The coordinator channel was not confirmed.',{status:op.status}))}}/>
    {outcome&&<p role="status">{outcome}</p>}</section>
}
