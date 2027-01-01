import {useEffect,useState,lazy,Suspense} from 'preact/compat';
import {api,command,type Json} from './api';
import {settings,replace,host} from './networkSettings';
import {t} from './i18n';
import {RadioCheck} from './RadioCheck';
import {networkStateTone,statusClass,type Tone} from './labels';
const Editor=lazy(()=>import('./CoordinatorEditor'));
const adapters:Record<string,string>={znp:'TI ZNP',ezsp:'Silicon Labs EZSP',ember:'Silicon Labs Ember',espzb:'Espressif ESPZB',zhs:'ZigbeeHostStack',deconz:'deCONZ',xbee:'Digi XBee'};
export const adapter=(backend:string)=>backend==='emulator'?t('Coordinator emulator'):adapters[backend]??backend;
const networked=(radio:Json)=>!radio.transport.startsWith('serial:');
// Separate one-radio coordinators reached at the same network address are one physical device.
function sameDevice(coordinators:Json[]) {
  const groups=new Map<string,Json[]>();
  for(const c of coordinators){const hosts=new Set(c.radios.filter(networked).map((r:Json)=>host(r.transport)));if(hosts.size!==1)continue;const [address]=hosts as Set<string>;groups.set(address,[...(groups.get(address)||[]),c]);}
  return [...groups].filter(([,items])=>items.length>1&&items.reduce((n,c)=>n+c.radios.length,0)<=4);
}
// Radios are what networks use; the coordinator badge summarises them. Radios whose firmware
// check found Thread firmware cannot run a Zigbee network and are left out of the count.
function usage(radios:Json[],owners:(Json|undefined)[],checks:Record<string,Json>) {
  const zigbee=radios.map((r,i)=>({r,used:!!owners[i]})).filter(({r,used})=>used||checks[r.id]?.check?.finding!=='thread_radio');
  const used=zigbee.filter(z=>z.used).length;
  if(!zigbee.length)return t('No Zigbee radio');
  if(radios.length===1)return used?t('In use'):t('Not in use');
  if(used===zigbee.length)return t('All radios in use');
  return t('{used} of {total} radios in use',{used,total:zigbee.length});
}
// The badge colour follows the networks on the radios: red when one has a problem, amber while one
// starts or stops, green when they run, grey when none runs.
// A coordinator whose radios all run Thread firmware is amber.
function usageTone(radios:Json[],owners:(Json|undefined)[],checks:Record<string,Json>,states:Map<string,string>):Tone {
  if(!owners.some(Boolean)&&radios.length&&radios.every(r=>checks[r.id]?.check?.finding==='thread_radio'))return 'warning';
  const tones=owners.filter((o):o is Json=>!!o).map(o=>networkStateTone(states.get(o.id)??'stopped'));
  return (['danger','warning','success'] as Tone[]).find(tone=>tones.includes(tone))??'';
}
export default function Coordinators({operations,networks}:{operations:Json[];networks:Json[]}) {
  const [current,setCurrent]=useState<Json|null>(null),[error,setError]=useState(''),[editing,setEditing]=useState<string|null>(null);
  const [receipt,setReceipt]=useState<Json|null>(null),[busy,setBusy]=useState(false);
  const revision=operations.filter(o=>o.action.startsWith('configuration.')&&o.status==='succeeded').map(o=>o.operation_id).join(',');
  useEffect(()=>{const c=new AbortController();api('configuration',{signal:c.signal}).then(setCurrent).catch(e=>{if(!c.signal.aborted)setError(e.message)});return()=>c.abort()},[revision]);
  const value=current&&settings(current.configuration);
  // Firmware checks: fetched with the configuration, then updated from the shared event stream.
  const [checks,setChecks]=useState<Record<string,Json>>({}),[checkRevision,setCheckRevision]=useState(0);
  useEffect(()=>{const c=new AbortController();api('radio-checks',{signal:c.signal}).then(v=>setChecks(Object.fromEntries(v.items.map((i:Json)=>[i.radio_id,i])))).catch(()=>{});return()=>c.abort()},[revision,checkRevision]);
  useEffect(()=>{const update=(e:Event)=>{const item=(e as CustomEvent).detail;setChecks(c=>({...c,[item.radio_id]:item}))};window.addEventListener('zeesm-radio-check',update);return()=>window.removeEventListener('zeesm-radio-check',update)},[]);
  const refresh=()=>setCheckRevision(n=>n+1);
  const operation=operations.find(op=>op.operation_id===receipt?.operation_id)||receipt;
  // Combining keeps each radio's id, so network assignments and recovery records stay valid.
  async function combine(items:Json[]) {
    const [first,...rest]=items, radios=items.flatMap(c=>c.radios), used=new Set<string>();
    const named=radios.map((r:Json,i:number)=>{let name=r.name||adapter(r.backend);if(used.has(name))name=t('Radio {number}',{number:i+1});used.add(name);return {...r,name};});
    const coordinators=replace(value!.coordinators.filter((c:Json)=>!rest.some(r=>r.id===c.id)),{...first,radios:named});
    setBusy(true);setError('');
    try {
      const review=await api('configuration/networks/review',{method:'POST',body:JSON.stringify({settings:{...value,coordinators},base_revision:current!.revision,base_fingerprint:current!.fingerprint})});
      if(!review.valid)throw new Error(review.errors.map((e:Json)=>e.message).join(' '));
      setReceipt(await command({kind:'service',id:'daemon'},'configuration.networks.set',{settings:{...value,coordinators}},current!.revision));
    } catch(e){setError((e as Error).message)} finally{setBusy(false)}
  }
  const states=new Map(networks.map(n=>[n.id as string,n.state as string]));
  const radioCount=value?value.coordinators.reduce((n:number,c:Json)=>n+c.radios.length,0):0;
  return <><div class="toolbar"><p>{t('Physical coordinators, their radios and the Zigbee network each radio runs. Radios without a Zigbee network stay disconnected.')}</p><button disabled={editing!==null||!value||radioCount>=16} onClick={()=>setEditing('new')}>{t('Add coordinator')}</button></div>
    {error&&<p role="alert">{error}</p>}
    {operation&&['queued','running'].includes(operation.status)&&<p role="status">{t('Saving coordinators.')}</p>}
    {editing===null&&value&&sameDevice(value.coordinators).map(([address,items])=><div class="notice" key={address} role="note">
      <p>{t('{names} use the same address {address}. If they are radios of one device, combine them into one coordinator. Running networks keep running.',{names:items.map(c=>c.name).join(', '),address})}</p>
      <button disabled={busy} onClick={()=>void combine(items)}>{t('Combine into one coordinator')}</button></div>)}
    {editing&&<Suspense fallback={<p role="status">{t('Loading editor.')}</p>}><Editor key={editing} coordinator={value?.coordinators.find((c:Json)=>c.id===editing)} operations={operations} close={()=>setEditing(null)}/></Suspense>}
    <div class="devices">{value?.coordinators.map((c:Json)=>{
      const owners=c.radios.map((r:Json)=>value.networks.find((n:Json)=>n.coordinator_id===r.id));
      const use=(i:number)=>owners[i]?t('Used by {network}',{network:owners[i].name}):t('Not in use');
      return <article class="panel" aria-label={c.name} key={c.id}><span class={statusClass(usageTone(c.radios,owners,checks,states))}>{usage(c.radios,owners,checks)}</span><h2>{c.name}</h2>
        {c.radios.length===1?<><dl><dt>{t('Status')}</dt><dd>{use(0)}</dd><dt>{t('Driver')}</dt><dd>{adapter(c.radios[0].backend)}</dd><dt>{t('Connection')}</dt><dd>{c.radios[0].transport}</dd></dl><RadioCheck radio={c.radios[0]} state={checks[c.radios[0].id]} adapter={adapter} refresh={refresh}/></>
        :<ul role="list" class="radio-list" aria-label={t('Radios')}>{c.radios.map((r:Json,i:number)=><li key={r.id} aria-label={r.name}><strong>{r.name}</strong><dl><dt>{t('Status')}</dt><dd>{use(i)}</dd><dt>{t('Driver')}</dt><dd>{adapter(r.backend)}</dd><dt>{t('Connection')}</dt><dd>{r.transport}</dd></dl><RadioCheck radio={r} state={checks[r.id]} adapter={adapter} refresh={refresh}/></li>)}</ul>}
        <button disabled={editing!==null} onClick={()=>setEditing(c.id)}>{t('Edit coordinator')}</button></article>})}</div>
    {value&&!value.coordinators.length&&<p class="empty">{t('No coordinators registered. Add a coordinator, then assign its radio to a Zigbee network.')}</p>}
  </>
}
