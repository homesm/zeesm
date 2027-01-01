import {t} from './i18n';
type Evidence = {kind:string;confirmation?:string;interpretation?:{scope:string};observations?:{path:string;value:unknown;matches_requested:boolean|null}[]};
export default function OperationEvidence({items}:{items:Evidence[]}) {
  if (!items.length) return <>{t('Not transmitted')}</>;
  const labels:Record<string,string>={transmitted:t('Sent to coordinator'),transport_ack:t('Transport acknowledged'),protocol_response:t('Device response'),durable_local_commit:t('Saved locally')};
  const states:Record<string,string>={matched:t('State matches request'),conflicting:t('State differs from request'),partial:t('Some requested values observed'),observed:t('State read')};
  return <ul class="operation-evidence">{items.map((e,i)=><li key={i} class={e.confirmation==='conflicting'?'error':''}><span>{e.kind==='observed_state'?(states[e.confirmation||'']||t('State observed')):(labels[e.kind]||e.kind)}</span>{e.observations?.length?<details><summary>{t('Observed values')}</summary>{e.interpretation?.scope==='admitted_command'&&<p>{t('These values use the device rules from when the command was accepted. The catalog changed while it was running.')}</p>}<ul>{e.observations.map(o=><li key={o.path}>{o.matches_requested===false?t('{name}: {value} (differs from request)',{name:o.path.split('/').pop()||'',value:String(o.value)}):t('{name}: {value}',{name:o.path.split('/').pop()||'',value:String(o.value)})}</li>)}</ul></details>:null}</li>)}</ul>;
}
