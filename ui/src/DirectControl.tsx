import {useEffect,useRef,useState} from 'preact/hooks';
import {api,command,type Json} from './api';
import {intl,t,tn} from './i18n';

// "Works without the hub": a remote or wall switch bound to lights so they keep working
// without zeesm. The gateway computes candidates and existing links on request; setup and
// removal run as ordinary group and binding operations, one step at a time, so every step
// keeps its own outcome and a retry repeats only what is not yet confirmed.
type Light={component_id:string;resource_id:string;name:string;key:string;endpoint:number;availability:string;clusters?:number[];state?:string};
type Binding={id:string;cluster:number;status:string;state:string};
type Destination={kind:string;id:string};
type Link={source:Light;destination:Destination;group:{id:string;name:string;zigbee_group_id:number;status:string;created_for_this_control:boolean}|null;group_removable:boolean;lights:Light[];bindings:Binding[];state:string};
type Group={id:string;name:string;zigbee_group_id:number;status:string;members:{component_id:string;resource_id:string;endpoint:number}[];confirmed_members:string[];pending_removals:number};
type Control={component_id:string;key:string;endpoint:number;clusters:number[];targets:Light[];targets_truncated:boolean;groups:Group[];links:Link[]};
type Controlled={controller:Light;destination:Destination;group:{id:string;name:string}|null;light:Light;bindings:Binding[];state:string};
type View={resource_id:string;network_id:string;name:string;may_sleep:boolean;sends_only_to_gateway:boolean;controls:Control[];controlled_by:Controlled[];free_group_id:number|null};
type Step={label:string;target:Destination;action:string;args:Json;status:'waiting'|'working'|'done'|'failed';detail?:string;results?:string[]};

const MAX_LIGHTS=32,NEW_GROUP='new-group',BINDING_DEADLINE_MS=15000;
const functionLabel=(cluster:number)=>cluster===6?t('on and off'):cluster===8?t('dimming'):cluster===768?t('color'):String(cluster);
const stateLabel=(state:string)=>state==='confirmed'?t('Confirmed by the device'):state==='failed'?t('Did not finish'):t('Requested, not confirmed yet');
const bindingState=(state:string)=>state==='confirmed'?t('confirmed'):state==='failed'?t('did not finish'):t('requested only');
const stepLabel=(status:Step['status'])=>status==='done'?t('Done'):status==='failed'?t('Did not finish'):status==='working'?t('Working…'):t('Waiting');
const badge=(state:string)=>`badge${state==='confirmed'||state==='done'?' success':state==='failed'?' warning':''}`;
function list(items:string[]){
  const shown=items.length>4?[...items.slice(0,3),tn(items.length-3,'{count} more light','{count} more lights')]:items;
  return new Intl.ListFormat(intl(),{type:'conjunction'}).format(shown);
}
// A device with several matching endpoints is told apart by its component key.
function lightLabel(light:{resource_id:string;name:string;key:string},all:{resource_id:string}[]){
  return all.filter(other=>other.resource_id===light.resource_id).length>1?`${light.name} · ${light.key}`:light.name;
}
// A plain name such as "Remote: Hall dimmer", shortened to the 128-byte group name limit.
function groupName(controller:string){
  const chars=Array.from(controller),encoder=new TextEncoder();
  while(chars.length>1&&encoder.encode(t('Remote: {name}',{name:chars.join('')})).length>128)chars.pop();
  return t('Remote: {name}',{name:chars.join('')});
}
const sleepHint=(view:View)=>view.may_sleep?t('{controller} did not answer. It is probably asleep: press any button on it, then select Retry.',{controller:view.name}):t('A device did not answer. Check that it has power and is in range, then select Retry.');

/** The steps that are still needed to let `control` drive `chosen`, from the current view. */
function plan(view:View,control:Control,chosen:Light[]):{steps:Step[];kind:'direct'|'reuse'|'create';group:string;clusters:number[]}{
  const controller=view.name,source=control.component_id,steps:Step[]=[];
  const names=list(chosen.map(light=>lightLabel(light,control.targets)));
  let destination:Destination,label:string,kind:'direct'|'reuse'|'create',group='';
  const clusters=[6,8,768].filter(cluster=>chosen.some(light=>light.clusters?.includes(cluster)));
  if(chosen.length===1){
    destination={kind:'component',id:chosen[0].component_id};label=lightLabel(chosen[0],control.targets);kind='direct';
  }else{
    const wanted=new Set(chosen.map(light=>`${light.resource_id}/${light.endpoint}`));
    const existing=control.groups.find(g=>g.members.length===wanted.size&&g.members.every(m=>wanted.has(`${m.resource_id}/${m.endpoint}`)));
    if(existing){
      kind='reuse';group=existing.name;label=existing.name;destination={kind:'group',id:existing.id};
      // Membership that a light never confirmed is sent again; confirmed groups are left alone.
      if(existing.status!=='confirmed'||existing.pending_removals>0||existing.members.some(m=>!existing.confirmed_members.includes(m.component_id)))
        steps.push({label:t('Add {lights} to the group {group}',{lights:names,group:existing.name}),target:{kind:'group',id:existing.id},action:'group.members.set',args:{members:existing.members.map(m=>m.component_id)},status:'waiting'});
    }else{
      kind='create';group=groupName(controller);label=group;destination={kind:'group',id:NEW_GROUP};
      steps.push({label:t('Add {lights} to a new group, {group}',{lights:names,group}),target:{kind:'network',id:view.network_id},action:'group.create',args:{name:group,members:chosen.map(light=>light.component_id),controller:source},status:'waiting'});
    }
  }
  for(const cluster of clusters){
    const done=control.links.some(link=>link.destination.kind===destination.kind&&link.destination.id===destination.id&&link.bindings.some(b=>b.cluster===cluster&&b.state==='confirmed'));
    if(!done)steps.push({label:t('Connect {controller} to {destination} for {function}',{controller,destination:label,function:functionLabel(cluster)}),target:{kind:'network',id:view.network_id},action:'binding.set',args:{source,cluster,destination},status:'waiting'});
  }
  return {steps,kind,group,clusters};
}
function removal(view:View,link:Link,control:Control):Step[]{
  const destination=link.group?link.group.name:list(link.lights.map(light=>lightLabel(light,control.targets)));
  const steps:Step[]=link.bindings.map(b=>({label:t('Disconnect {controller} from {destination} for {function}',{controller:view.name,destination,function:functionLabel(b.cluster)}),target:{kind:'binding',id:b.id},action:'binding.remove',args:{},status:'waiting'}));
  if(link.group&&link.group_removable)steps.push({label:t('Remove the group {group}',{group:link.group.name}),target:{kind:'group',id:link.group.id},action:'group.remove',args:{},status:'waiting'});
  return steps;
}
async function outcome(id:string,alive:()=>boolean,wait:number):Promise<Json|null>{
  const deadline=Date.now()+wait;
  while(alive()&&Date.now()<deadline){
    const op=await api(`operations/${id}`);
    if(!['queued','running'].includes(op.status))return op;
    await new Promise(resolve=>setTimeout(resolve,300));
  }
  if(!alive())return null;
  throw Error(t('This step is still pending. Check Operations for its outcome, then retry.'));
}
/** Run steps in order, stopping at the first that does not succeed. */
async function run(steps:Step[],update:(steps:Step[])=>void,alive:()=>boolean,nameOf:(component:string)=>string):Promise<boolean>{
  let created='';
  for(let i=0;i<steps.length;i++){
    if(steps[i].status==='done')continue;
    if(!alive())return false;
    steps[i]={...steps[i],status:'working',detail:undefined,results:undefined};update([...steps]);
    try{
      const args=steps[i].args.destination?.id===NEW_GROUP?{...steps[i].args,destination:{kind:'group',id:created}}:steps[i].args;
      // Binding changes wait on the controller itself; a short deadline bounds how long an
      // unanswered request holds the network's command sequence.
      const timeout=steps[i].action.startsWith('binding.')?BINDING_DEADLINE_MS:30000;
      const accepted=await command(steps[i].target,steps[i].action,args,undefined,timeout);
      const op=await outcome(accepted.operation_id,alive,timeout+5000);
      if(!op)return false;
      if(op.result?.group_id)created=op.result.group_id;
      const results=Array.isArray(op.outcomes)&&op.outcomes.length?op.outcomes.map((o:Json)=>o.status==='confirmed'?t('{light}: confirmed',{light:nameOf(o.component_id)}):t('{light}: did not confirm',{light:nameOf(o.component_id)})):undefined;
      if(op.status!=='succeeded'){steps[i]={...steps[i],status:'failed',detail:op.error?.message||op.status,results};update([...steps]);return false}
      steps[i]={...steps[i],status:'done',results};update([...steps]);
    }catch(error){steps[i]={...steps[i],status:'failed',detail:(error as Error).message};update([...steps]);return false}
  }
  return true;
}
function Steps({steps,label}:{steps:Step[];label:string}){
  return <ol class="direct-steps" aria-label={label}>{steps.map((step,index)=><li key={index}><span>{step.label}</span> <span class={badge(step.status)}>{stepLabel(step.status)}</span>{step.results&&<ul>{step.results.map(result=><li>{result}</li>)}</ul>}{step.detail&&<small>{step.detail}</small>}</li>)}</ol>;
}

function Wizard({view,controlId,initial,reload,onClose}:{view:View;controlId:string;initial:string[];reload:()=>Promise<View|null>;onClose:()=>void}){
  const [phase,setPhase]=useState<'pick'|'review'|'progress'|'done'>(initial.length?'review':'pick');
  const [chosen,setChosen]=useState<string[]>(initial),[steps,setSteps]=useState<Step[]>([]),[busy,setBusy]=useState(false),[failed,setFailed]=useState(false);
  const alive=useRef(true);useEffect(()=>{alive.current=true;return()=>{alive.current=false}},[]);
  const control=view.controls.find(c=>c.component_id===controlId);
  if(!control)return null;
  const lights=control.targets.filter(light=>chosen.includes(light.component_id));
  const names=list(lights.map(light=>lightLabel(light,control.targets)));
  const preview=plan(view,control,lights);
  const nameOf=(id:string)=>{const light=control.targets.find(l=>l.component_id===id);return light?lightLabel(light,control.targets):id};
  async function start(){
    setBusy(true);setFailed(false);setPhase('progress');
    let current=steps.filter(step=>step.status==='done');
    try{
      // Each attempt plans again from the gateway, so confirmed work is not repeated.
      const fresh=current.length||failed?await reload():view;
      const latest=fresh?.controls.find(c=>c.component_id===controlId);
      if(!fresh||!latest)throw Error(t('This device can no longer control lights directly.'));
      current=[...current,...plan(fresh,latest,latest.targets.filter(light=>chosen.includes(light.component_id))).steps];
      setSteps(current);
      const ok=await run(current,next=>{if(alive.current)setSteps(next)},()=>alive.current,nameOf);
      if(!alive.current)return;
      setFailed(!ok);setBusy(false);if(ok)setPhase('done');
      await reload();
    }catch(error){if(alive.current){setFailed(true);setSteps([...current,{label:t('Prepare the setup'),target:{kind:'network',id:view.network_id},action:'',args:{},status:'failed',detail:(error as Error).message}])}}
    finally{if(alive.current)setBusy(false)}
  }
  const toggle=(id:string,on:boolean)=>setChosen(old=>on?[...old,id]:old.filter(other=>other!==id));
  return <div class="direct-wizard" role="region" aria-label={t('Direct control setup')}>
    {phase==='pick'&&<>
      <h3>{t('Step 1 of 3: choose lights')}</h3>
      {control.targets.length?<fieldset><legend>{t('Which lights should {controller} control?',{controller:view.name})}</legend>
        {control.targets.map(light=>{const checked=chosen.includes(light.component_id);return <label class="check" key={light.component_id}><input type="checkbox" checked={checked} disabled={!checked&&chosen.length>=MAX_LIGHTS} onChange={e=>toggle(light.component_id,e.currentTarget.checked)}/><span>{lightLabel(light,control.targets)} <small class="muted">{t('Responds to: {functions}',{functions:list((light.clusters||[6]).map(functionLabel))})}</small></span></label>})}
      </fieldset>:<p class="empty">{t('No lights or plugs in this Zigbee network can be controlled by this device directly.')}</p>}
      {control.targets_truncated&&<p class="muted">{t('Only the first 256 lights are listed.')}</p>}
      {chosen.length>=MAX_LIGHTS&&<p class="muted">{t('Up to 32 lights can be controlled together.')}</p>}
      <div class="actions"><button class="primary" disabled={!lights.length} onClick={()=>setPhase('review')}>{t('Next')}</button><button onClick={onClose}>{t('Cancel')}</button></div>
    </>}
    {phase==='review'&&<>
      <h3>{t('Step 2 of 3: review')}</h3>
      <p>{t('{controller} will control {lights} directly.',{controller:view.name,lights:names})}</p>
      <p class="direct-promise"><strong>{t('Works even if zeesm or Wi-Fi is down.')}</strong></p>
      <p>{preview.kind==='direct'?t('zeesm connects {controller} straight to the light.',{controller:view.name}):preview.kind==='reuse'?t('These lights are already together in the group {group}; zeesm connects {controller} to it.',{group:preview.group,controller:view.name}):t('zeesm puts these lights in a new group, {group}, and connects {controller} to it.',{group:preview.group,controller:view.name})}</p>
      <p>{t('Its buttons will handle {functions}.',{functions:list(preview.clusters.map(functionLabel))})}{lights.length>1&&preview.clusters.includes(8)&&lights.some(light=>!light.clusters?.includes(8))?' '+t('Lights that cannot dim only switch on and off.'):''}</p>
      {view.may_sleep&&<p class="warning">{t('{controller} sleeps to save its battery. Press any button on it just before you select Start, so it is awake.',{controller:view.name})}</p>}
      {preview.kind==='create'&&view.free_group_id===null&&<p class="error" role="alert">{t('This network has no free group number left.')}</p>}
      <div class="actions"><button class="primary" disabled={!lights.length||preview.kind==='create'&&view.free_group_id===null} onClick={()=>void start()}>{t('Start')}</button><button onClick={()=>setPhase('pick')}>{t('Back')}</button></div>
    </>}
    {(phase==='progress'||phase==='done')&&<>
      <h3>{phase==='done'?t('Step 3 of 3: done'):t('Step 3 of 3: setting up')}</h3>
      <Steps steps={steps} label={t('Setup progress')}/>
      {phase==='progress'&&busy&&<p role="status">{t('Setting up direct control…')}</p>}
      {!busy&&failed&&<p role="alert">{sleepHint(view)}</p>}
      {phase==='done'&&<p role="status">{t('Done. {controller} now controls {lights} directly, even when zeesm or Wi-Fi is off.',{controller:view.name,lights:names})}</p>}
      {!busy&&<div class="actions">{failed&&<button class="primary" onClick={()=>void start()}>{t('Retry')}</button>}<button onClick={onClose}>{t('Close')}</button></div>}
    </>}
  </div>;
}

function Stop({view,link,control,reload,onClose}:{view:View;link:Link;control:Control;reload:()=>Promise<View|null>;onClose:()=>void}){
  const [steps,setSteps]=useState<Step[]|null>(null),[busy,setBusy]=useState(false),[failed,setFailed]=useState(false),[done,setDone]=useState(false);
  const alive=useRef(true);useEffect(()=>{alive.current=true;return()=>{alive.current=false}},[]);
  const names=list(link.lights.map(light=>lightLabel(light,control.targets)));
  async function start(){
    setBusy(true);setFailed(false);
    const current=[...(steps||removal(view,link,control))];setSteps(current);
    try{
      const ok=await run(current,next=>{if(alive.current)setSteps(next)},()=>alive.current,id=>link.lights.find(light=>light.component_id===id)?.name||id);
      if(!alive.current)return;
      setFailed(!ok);setDone(ok);setBusy(false);await reload();
    }finally{if(alive.current)setBusy(false)}
  }
  return <div class="direct-wizard" role="region" aria-label={t('Stop direct control')}>
    {!steps?<>
      <p>{t('Stop {controller} from controlling {lights} directly? The lights keep working with zeesm and their own switches.',{controller:view.name,lights:names})}</p>
      {link.group&&link.group_removable&&<p>{t('The group {group}, made for this, is removed too.',{group:link.group.name})}</p>}
      {view.may_sleep&&<p class="warning">{t('Press any button on {controller} just before you confirm, so it is awake.',{controller:view.name})}</p>}
      <div class="actions"><button class="primary danger" onClick={()=>void start()}>{t('Yes, stop controlling directly')}</button><button onClick={onClose}>{t('Keep it')}</button></div>
    </>:<>
      <Steps steps={steps} label={t('Removal progress')}/>
      {busy&&!done&&<p role="status">{t('Stopping direct control…')}</p>}
      {!busy&&failed&&<p role="alert">{sleepHint(view)}</p>}
      {done&&<p role="status">{t('Direct control stopped.')}</p>}
      {!busy&&<div class="actions">{failed&&<button class="primary" onClick={()=>void start()}>{t('Retry')}</button>}<button onClick={onClose}>{t('Close')}</button></div>}
    </>}
  </div>;
}

/** Direct-control indicators and setup for one device; renders nothing when it has none. */
export default function DirectControl({resourceId,canManage,startOpen=false}:{resourceId:string;canManage:boolean;startOpen?:boolean}){
  const [view,setView]=useState<View|null>(null),[error,setError]=useState('');
  const [wizard,setWizard]=useState<{control:string;chosen:string[]}|null>(null),[stopping,setStopping]=useState<{link:Link;control:Control}|null>(null);
  const alive=useRef(true);
  async function load():Promise<View|null>{
    try{const value:View=await api(`resources/${resourceId}/direct-control`);if(alive.current){setView(value);setError('')}return value}
    catch(cause){if(alive.current)setError((cause as Error).message);return null}
  }
  useEffect(()=>{
    alive.current=true;setView(null);setWizard(null);setStopping(null);
    void load().then(value=>{if(alive.current&&startOpen&&canManage&&value?.controls[0])setWizard({control:value.controls[0].component_id,chosen:[]})});
    return()=>{alive.current=false};
  },[resourceId]);
  // Indicators are supplementary: a failed lookup is reported without an alert role.
  if(error)return <p class="muted">{t('Direct control information is unavailable: {message}',{message:error})}</p>;
  if(!view||!view.controls.length&&!view.controlled_by.length&&!view.sends_only_to_gateway&&!startOpen)return null;
  const links=view.controls.flatMap(control=>control.links.map(link=>({control,link})));
  return <section class="direct-control" aria-label={t('Direct control')}>
    <h2>{t('Direct control')}</h2>
    {!view.controls.length&&!view.controlled_by.length&&<p class="muted">{view.sends_only_to_gateway?t('This device sends its commands only to zeesm, even when it is bound to a light, so it cannot control lights directly.'):t('This device cannot control lights directly.')}</p>}
    {view.controls.length>0&&!links.length&&<p>{t('This remote or switch can control lights by itself, so they keep working even if zeesm or Wi-Fi is down.')}</p>}
    {(links.length>0||view.controlled_by.length>0)&&<ul role="list" class="direct-links">
      {links.map(({control,link})=>{
        const names=list(link.lights.map(light=>lightLabel(light,control.targets)));
        const key=`${link.destination.kind}:${link.destination.id}:${control.endpoint}`;
        return <li key={key}>
          <strong>{link.state==='confirmed'?t('Works without zeesm: controls {lights} directly',{lights:names}):link.state==='failed'?t('Direct control of {lights} did not finish',{lights:names}):t('Set up to control {lights} directly; not confirmed yet',{lights:names})}</strong> <span class={badge(link.state)}>{stateLabel(link.state)}</span>
          <p class="muted">{link.bindings.map(b=>t('{function}: {state}',{function:functionLabel(b.cluster),state:bindingState(b.state)})).join(' · ')}{link.group?' · '+t('through the group {group}',{group:link.group.name}):''}</p>
          {link.group&&link.lights.some(light=>light.state!=='confirmed')&&<p class="muted">{link.lights.map(light=>t('{light}: {state}',{light:lightLabel(light,control.targets),state:bindingState(light.state||'requested')})).join(' · ')}</p>}
          {canManage&&!wizard&&!stopping&&<div class="actions">{link.state!=='confirmed'&&<button onClick={()=>setWizard({control:control.component_id,chosen:control.targets.filter(target=>link.lights.some(light=>light.resource_id===target.resource_id&&light.endpoint===target.endpoint)).map(target=>target.component_id)})}>{t('Try again')}</button>}<button onClick={()=>setStopping({link,control})}>{t('Stop controlling directly')}</button></div>}
        </li>;
      })}
      {view.controlled_by.map(entry=><li key={`${entry.controller.component_id}:${entry.destination.kind}:${entry.destination.id}:${entry.light.component_id}`}>
        <strong>{entry.state==='confirmed'?t('Can be controlled directly by {controller}, even when zeesm is off',{controller:entry.controller.name}):entry.state==='failed'?t('Direct control by {controller} did not finish',{controller:entry.controller.name}):t('Set up to be controlled directly by {controller}; not confirmed yet',{controller:entry.controller.name})}</strong> <span class={badge(entry.state)}>{stateLabel(entry.state)}</span>
        <p class="muted">{entry.bindings.map(b=>t('{function}: {state}',{function:functionLabel(b.cluster),state:bindingState(b.state)})).join(' · ')}{entry.group?' · '+t('through the group {group}',{group:entry.group.name}):''}</p>
      </li>)}
    </ul>}
    {canManage&&!wizard&&!stopping&&<div class="actions">{view.controls.map(control=><button class="primary" key={control.component_id} onClick={()=>setWizard({control:control.component_id,chosen:[]})}>{view.controls.length>1?t('Control lights directly: {key}',{key:control.key}):t('Control lights directly')}</button>)}</div>}
    {wizard&&<Wizard key={wizard.control+wizard.chosen.join(',')} view={view} controlId={wizard.control} initial={wizard.chosen} reload={load} onClose={()=>{setWizard(null);void load()}}/>}
    {stopping&&<Stop view={view} link={stopping.link} control={stopping.control} reload={load} onClose={()=>{setStopping(null);void load()}}/>}
  </section>;
}

/** Bindings screen entry point: devices that can control lights directly. */
export function Controllers({canManage}:{canManage:boolean}){
  const [items,setItems]=useState<Json[]|null>(null),[open,setOpen]=useState<string|null>(null),[error,setError]=useState('');
  useEffect(()=>{let active=true;api('direct-control').then(value=>{if(active)setItems(value.items)}).catch(cause=>{if(active)setError((cause as Error).message)});return()=>{active=false}},[]);
  return <section class="panel" aria-label={t('Control lights directly')}>
    <h2>{t('Control lights directly')}</h2>
    <p>{t('Let a remote or wall switch control lights by itself, so it keeps working even if zeesm or Wi-Fi is down.')}</p>
    {error?<p class="error" role="alert">{error}</p>:!items?<p class="muted" role="status">{t('Loading…')}</p>:!items.length?<p class="empty">{t('No remotes or wall switches that can control lights directly were found.')}</p>:
      <ul role="list" class="direct-list">{items.map(item=><li key={item.resource_id}><div class="direct-row"><span>{item.name}</span>{canManage&&<button aria-expanded={open===item.resource_id} onClick={()=>setOpen(open===item.resource_id?null:item.resource_id)}>{open===item.resource_id?t('Hide'):t('Control lights directly')}</button>}</div>{open===item.resource_id&&<DirectControl resourceId={item.resource_id} canManage={canManage} startOpen/>}</li>)}</ul>}
  </section>;
}
