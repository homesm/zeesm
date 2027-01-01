import {useEffect,useMemo,useState} from 'preact/hooks';
import {api,command,type Json} from './api';
import {t,tn,formatDate} from './i18n';
type Node={id:string;name:string;role:number;available:boolean;x:number;y:number};
const roleLabel=(role:number)=>[t('Coordinator'),t('Router'),t('End device'),t('Unknown role')][role];
const relationshipLabel=(relationship:number)=>[t('Parent'),t('Child'),t('Sibling'),t('Other'),t('Previous child'),t('Unauthenticated child')][relationship]||t('Unknown');
export default function NetworkMap({network,operations,canManage,close}:{network:Json;operations:Json[];canManage:boolean;close:()=>void}) {
  const [records,setRecords]=useState<Json[]>([]),[loading,setLoading]=useState(true),[error,setError]=useState('');
  const [receipt,setReceipt]=useState<Json|null>(null),[submitting,setSubmitting]=useState(false),[selected,setSelected]=useState(''),[search,setSearch]=useState(''),[page,setPage]=useState(0),[zoom,setZoom]=useState(1);
  const operation=operations.find(o=>o.operation_id===receipt?.operation_id)||operations.find(o=>o.action==='network.map.scan'&&o.target.id===network.id&&['queued','running'].includes(o.status))||receipt;
  const active=operation&&['queued','running'].includes(operation.status);
  const latest=operations.filter(o=>o.action==='network.map.scan'&&o.target.id===network.id&&o.status==='succeeded').sort((a,b)=>b.updated_at.localeCompare(a.updated_at))[0]?.operation_id;
  useEffect(()=>{
    const c=new AbortController();setLoading(true);
    (async()=>{let cursor:string|null=null,items:Json[]=[];do{const value=await api('networks/'+network.id+'/topology?limit=250'+(cursor?'&cursor='+encodeURIComponent(cursor):''),{signal:c.signal});items.push(...value.items);if(items.length>5097)throw Error(t('Map exceeds the browser observation limit.'));cursor=value.next_cursor;}while(cursor);setRecords(items);setError('');setPage(0)})().catch(e=>{if(!c.signal.aborted)setError(e.message)}).finally(()=>{if(!c.signal.aborted)setLoading(false)});
    return()=>c.abort();
  },[network.id,network.state,latest]);
  const summary=records.find(r=>r.kind==='summary');
  const observations=records.filter(r=>r.kind==='neighbors').map(r=>r.observation);
  const graph=useMemo(()=>{
    const nodes=new Map<string,Node>(),links:Json[]=[];
    const coordinator=network.coordinator_identity?.coordinator_ieee;
    if(coordinator)nodes.set(coordinator,{id:coordinator,name:network.coordinator_name||t('Coordinator'),role:0,available:network.state==='ready',x:500,y:380});
    for(const r of records.filter(r=>r.kind==='node')){const id=r.ieee;if(id)nodes.set(id,{id,name:r.name,role:3,available:r.availability==='online',x:0,y:0})}
    for(const observation of observations){
      if(!nodes.has(observation.source_ieee))nodes.set(observation.source_ieee,{id:observation.source_ieee,name:observation.source_ieee,role:1,available:false,x:0,y:0});
      for(const neighbor of observation.neighbors){
        const old=nodes.get(neighbor.ieee);if(old)old.role=neighbor.device_type;else nodes.set(neighbor.ieee,{id:neighbor.ieee,name:neighbor.ieee,role:neighbor.device_type,available:false,x:0,y:0});
        links.push({...neighbor,source:observation.source_ieee,observed_at:observation.observed_at});
      }
    }
    const ordered=[...nodes.values()].sort((a,b)=>a.id.localeCompare(b.id)),routers=ordered.filter(n=>n.role===1);
    routers.forEach((n,i)=>{const angle=2*Math.PI*i/Math.max(1,routers.length)-Math.PI/2;n.x=500+210*Math.cos(angle);n.y=380+210*Math.sin(angle)});
    const parent=new Map<string,string>();for(const link of links)if(link.relationship===1&&nodes.get(link.source)?.role===1)parent.set(link.ieee,link.source);
    const groups=new Map<string,Node[]>();for(const n of ordered.filter(n=>n.role!==0&&n.role!==1)){const p=parent.get(n.id)||'';let children=groups.get(p);if(!children){children=[];groups.set(p,children)}children.push(n)}
    for(const [id,children] of groups){const root=nodes.get(id);children.forEach((n,i)=>{const angle=2*Math.PI*i/children.length-Math.PI/2;n.x=(root?.x||500)+(root?85:330)*Math.cos(angle);n.y=(root?.y||380)+(root?85:330)*Math.sin(angle)})}
    return {nodes,ordered,links,parent};
  },[network,records]);
  const needle=search.toLowerCase(), matches=graph.ordered.filter(n=>(n.name+' '+n.id).toLowerCase().includes(needle));
  const matchingIds=new Set(matches.map(n=>n.id));
  const links=graph.links.filter(l=>!needle||[graph.nodes.get(l.source)?.name,l.source,graph.nodes.get(l.ieee)?.name,l.ieee].join(' ').toLowerCase().includes(needle));
  const visible=graph.ordered.slice(0,1500),visibleIds=new Set(visible.map(n=>n.id)),chosen=graph.nodes.get(selected);
  async function refresh(){setSubmitting(true);setError('');try{setReceipt(await command({kind:'network',id:network.id},'network.map.scan',{},undefined,120000))}catch(e){setError((e as Error).message)}finally{setSubmitting(false)}}
  async function cancel(){if(!operation)return;setSubmitting(true);try{await api('operations/'+operation.operation_id+'/cancel',{method:'POST',body:JSON.stringify({request_id:crypto.randomUUID(),admit_before:new Date(Date.now()+30000).toISOString()})})}catch(e){setError((e as Error).message)}finally{setSubmitting(false)}}
  return <section class="panel network-map" aria-label={t('Network map')}>
    <div class="editor-heading"><div><p class="eyebrow">{network.name}</p><h2>{t('Network map')}</h2></div><button onClick={close}>{t('Back to networks')}</button></div>
    <div class="toolbar"><p>{tn(graph.nodes.size,'{count} node','{count} nodes')} · {tn(graph.links.length,'{count} directional neighbor observation','{count} directional neighbor observations')}</p><div class="actions"><button class="primary" disabled={!canManage||network.state!=='ready'||!!active||submitting} onClick={refresh}>{t('Refresh map')}</button>{active&&<button disabled={submitting} onClick={cancel}>{t('Cancel scan')}</button>}</div></div>
    <p class="field-help">{t('Refresh reads neighbor tables once. Lines show observed neighbors; LQI is measured by the reporting node. Missing links remain unknown.')}</p>
    {error&&<p role="alert" class="error">{error}</p>}
    {/* One live status: a finished scan reloads its observations while its result is still shown. */}
    {(loading||operation)&&<p role="status">{operation&&<>{t('Scan {status}',{status:operation.status})}{operation.progress&&' · '+String(operation.progress.stage).replaceAll('_',' ')}{operation.error?.message&&' · '+operation.error.message}{loading&&' · '}</>}{loading&&t('Loading saved observations.')}</p>}
    <div class="map-legend"><span><i class="map-key coordinator"/>{t('Coordinator')}</span><span><i class="map-key router"/>{t('Router')}</span><span><i class="map-key end-device"/>{t('End device')}</span><span><i class="map-key unknown"/>{t('Unknown role')}</span></div>
    <p class="map-evidence">{summary?.completed_at?t('Observed {time}',{time:formatDate(summary.completed_at)}):t('No scan saved yet.')}{summary?.stale||network.state!=='ready'?' · '+t('Stale / network not freshly observed'):''}{summary?.coverage==='partial'?' · '+t('Partial mesh observations'):''}{summary?.truncated?' · '+t('Scan limits reached'):''}{observations.some(o=>o.error)?' · '+t('Some nodes did not respond'):''}</p>
    <div class="toolbar"><label>{t('Find a device')}<input type="search" value={search} onInput={e=>{setSearch(e.currentTarget.value);setPage(0)}} placeholder={t('Name or IEEE address')}/></label><label>{t('Map zoom')}<select value={zoom} onChange={e=>setZoom(Number(e.currentTarget.value))}><option value={1}>{t('Fit')}</option><option value={1.5}>150%</option><option value={2}>200%</option><option value={3}>300%</option></select></label></div>
    <div class={zoom===1?"map-canvas map-fit":"map-canvas"} tabIndex={0} aria-label={t('Scrollable network diagram')}>
      <svg role="img" aria-label={t('Neighbor map for {name}',{name:network.name})} viewBox="0 0 1000 760" style={{width:zoom*100+'%',minWidth:zoom===1?0:zoom*650}}>
        <title>{t('{name}: timestamped neighbor observations',{name:network.name})}</title>
        {graph.links.filter(l=>visibleIds.has(l.source)&&visibleIds.has(l.ieee)).map((l,i)=>{const a=graph.nodes.get(l.source)!,b=graph.nodes.get(l.ieee)!;return <line key={i} x1={a.x} y1={a.y} x2={b.x} y2={b.y} class={selected&&(selected===a.id||selected===b.id)?'map-link selected':'map-link'}><title>{t('{source} observes {target} · LQI {lqi}',{source:a.name,target:b.name,lqi:l.lqi})}</title></line>})}
        {visible.map(n=><g key={n.id} transform={'translate('+n.x+' '+n.y+')'} class={'map-node '+['coordinator','router','end-device','unknown'][n.role]+(selected===n.id?' selected':'')+(needle&&!matchingIds.has(n.id)?' dim':'')} onClick={()=>setSelected(n.id)}><title>{n.name+' · '+n.id}</title><circle r={n.role===0?18:n.role===1?13:8}/>{(visible.length<=40||selected===n.id)&&(()=>{const parent=graph.nodes.get(graph.parent.get(n.id)||''),dx=parent?n.x-parent.x:0,dy=parent?n.y-parent.y:0;const side=n.role===2&&Math.abs(dx)>Math.abs(dy)/2;return <text x={side?Math.sign(dx)*14:0} y={side?4:n.role===0?35:n.role===2&&dy<0?-14:27} text-anchor={side?dx<0?'end':'start':'middle'}>{n.role===0?t('Coordinator'):n.name.length>24?n.name.slice(0,23)+'…':n.name}</text>})()}</g>)}
      </svg>
    </div>
    {graph.ordered.length>visible.length&&<p>{tn(visible.length,'The diagram shows {count} node. All observations remain available in the table.','The diagram shows {count} nodes. All observations remain available in the table.')}</p>}
    <label>{t('Select a node')}<select value={selected} onChange={e=>setSelected(e.currentTarget.value)}><option value="">{t('Choose a device or coordinator')}</option>{matches.map(n=><option key={n.id} value={n.id}>{n.name} · {n.id}</option>)}</select></label>
    {chosen&&<p class="map-evidence">{chosen.name} · {chosen.id} · {roleLabel(chosen.role)} · {chosen.available?t('Available'):t('Availability not confirmed')}</p>}
    <details open={!!needle}><summary>{t('Neighbor observations ({count})',{count:links.length})}</summary><div class="map-table" tabIndex={0} role="region" aria-label={t('Neighbor observations ({count})',{count:links.length})}><table><thead><tr><th>{t('Reporting node')}</th><th>{t('Observed neighbor')}</th><th>LQI</th><th>{t('Relationship')}</th><th>{t('Observed')}</th></tr></thead><tbody>{links.slice(page*50,page*50+50).map((l,i)=><tr key={i}><td>{graph.nodes.get(l.source)?.name}</td><td>{graph.nodes.get(l.ieee)?.name}</td><td>{l.lqi}</td><td>{relationshipLabel(l.relationship)}</td><td>{formatDate(l.observed_at,'time')}</td></tr>)}</tbody></table></div>{links.length>50&&<div class="actions"><button disabled={page===0} onClick={()=>setPage(p=>p-1)}>{t('Previous links')}</button><span>{t('Page {page} / {pages}',{page:page+1,pages:Math.ceil(links.length/50)})}</span><button disabled={(page+1)*50>=links.length} onClick={()=>setPage(p=>p+1)}>{t('Next links')}</button></div>}{!links.length&&<p>{t('No matching neighbor observations.')}</p>}</details>
  </section>
}
