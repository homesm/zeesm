import {lazy,Suspense} from 'preact/compat';
import {useEffect,useState} from 'preact/hooks';
import {t,formatDate} from './i18n';
import type {Started} from './DeviceReplace';
import {NetworkSwitch} from './DeviceNetworks';
import {useSettings} from './appSettings';
import {DeviceViewSwitch} from './DeviceViewSwitch';
type Api=(path:string,options?:RequestInit)=>Promise<any>;
const DeviceReplace=lazy(()=>import('./DeviceReplace'));
export default function RemovedDevices({api,networks=[],network='',onNetwork=()=>{},canManage,onRestored,onReplace}:{api:Api;networks?:any[];network?:string;onNetwork?:(network:string)=>void;canManage:boolean;onRestored:(id:string)=>void;onReplace:(started:Started)=>void}){
  const [items,setItems]=useState<any[]>([]),[cursor,setCursor]=useState<string|null>(null),[busy,setBusy]=useState(false),[error,setError]=useState(''),[replacing,setReplacing]=useState<string|null>(null);
  async function load(next?:string){setBusy(true);setError('');try{const page=await api(`removed_devices?limit=50${next?`&cursor=${encodeURIComponent(next)}`:''}`);setItems(old=>next?[...old,...page.items]:page.items);setCursor(page.next_cursor)}catch(e){setError((e as Error).message)}finally{setBusy(false)}}
  useEffect(()=>{void load()},[]);
  async function restore(item:any){setBusy(true);setError('');try{const admitted=await api('operations',{method:'POST',body:JSON.stringify({request_id:crypto.randomUUID(),admit_before:new Date(Date.now()+30000).toISOString(),target:{kind:'resource',id:item.id},action:'device.restore_record',arguments:{},expected_revision:item.resource.revision,timeout_ms:30000})});const op=await api(`operations/${admitted.operation_id}`);if(op.status!=='succeeded')throw Error(op.error?.message||t('Check Operations for the restore outcome.'));onRestored(item.id)}catch(e){setError((e as Error).message)}finally{setBusy(false)}}
  // One network's records, or all; the choice is shared with the other device views.
  const counts=new Map<string,number>();for(const item of items)counts.set(item.resource.network_id,(counts.get(item.resource.network_id)??0)+1);
  const shown=network?items.filter(item=>item.resource.network_id===network):items;
  const networkName=new Map<string,string>(networks.map((n:any)=>[n.id,String(n.name)]));
  const view=useSettings().settings.layouts.devices;
  const removedText=(item:any)=>!network&&networks.length>1&&networkName.get(item.resource.network_id)?t('Removed from the “{network}” Zigbee network on {time}',{network:networkName.get(item.resource.network_id)!,time:formatDate(item.removed_at)}):t('Removed {time}',{time:formatDate(item.removed_at)});
  // A removed record can still hand its name and kept groups, links and scenes to a new device.
  const actions=(item:any)=><div class="actions"><button disabled={busy||!canManage} onClick={()=>void restore(item)}>{t('Restore {name}',{name:item.resource.name})}</button>{replacing!==item.id&&<button disabled={busy||!canManage} onClick={()=>setReplacing(item.id)}>{t('Replace with a new device')}</button>}</div>;
  const replace=(item:any)=>replacing===item.id&&<><p>{t('Pair the new device first. It takes over this device’s name, groups, links and scenes.')}</p><Suspense fallback={<p role="status">{t('Loading view…')}</p>}><DeviceReplace resource={item.resource} removed canManage={canManage} onStarted={started=>{setReplacing(null);onReplace(started)}} onCancel={()=>setReplacing(null)}/></Suspense></>;
  return <section aria-label={t('Removed devices')}><h2>{t('Removed devices')}</h2><p>{t('These records prevent automatic rediscovery. Restore a record to keep its identity and settings, then re-interview the device before controlling it.')}</p><div class="removed-bar"><NetworkSwitch networks={networks} counts={counts} total={items.length} value={network} onChange={onNetwork} label={t('Show removed devices of')}/><DeviceViewSwitch/></div>{error&&<p role="alert">{error}</p>}{!shown.length&&!busy&&<p>{items.length?t('No removed devices on this network.'):t('No removed devices.')}</p>}{view==='list'?<ul class="removed-list" role="list">{shown.map(item=><li key={item.id} aria-label={item.resource.name}><div class="removed-row"><div class="removed-name"><strong>{item.resource.name}</strong><span>{item.resource.external_ids.ieee}</span></div><span class="removed-when">{removedText(item)}</span>{actions(item)}</div>{replace(item)}</li>)}</ul>:<div class={view==='compact'?'devices removed-grid compact':'devices'}>{shown.map(item=><article class="panel" key={item.id} aria-label={item.resource.name}><h3>{item.resource.name}</h3><p>{item.resource.external_ids.ieee}</p><p>{removedText(item)}</p>{actions(item)}{replace(item)}</article>)}</div>}{cursor&&<button disabled={busy} onClick={()=>void load(cursor)}>{t('Load more removed devices')}</button>}{busy&&<p role="status">{t('Loading device records…')}</p>}</section>
}
