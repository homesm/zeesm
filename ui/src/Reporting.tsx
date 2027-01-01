import {useEffect,useRef,useState} from 'preact/hooks';
import {t,tn} from './i18n';
export type ReportingOption={component_id:string;component_key:string;property:string;change_required:boolean;change_max:number;change_unit:string};
type Configuration={minimum_interval_s?:number;maximum_interval_s?:number;change_raw?:number;mode:string;configuration_retained?:boolean};
type Api=(path:string,options?:RequestInit)=>Promise<any>;
export function Reporting({options,revision,api}:{options:ReportingOption[];revision:string;api:Api}){
  const [selected,setSelected]=useState(''),[mode,setMode]=useState('periodic'),[min,setMin]=useState(5),[max,setMax]=useState(300),[change,setChange]=useState(1);
  const [busy,setBusy]=useState(false),[error,setError]=useState(''),[observed,setObserved]=useState<Configuration|null>(null);
  const alive=useRef(true);const controller=useRef<AbortController|null>(null);
  useEffect(()=>{alive.current=true;return()=>{alive.current=false;controller.current?.abort()}},[]);
  const item=options.find(o=>`${o.component_id}/${o.property}`===selected)||options[0];
  async function run(action:string){
    if(!item)return;setBusy(true);setError('');setObserved(null);const abort=new AbortController();controller.current=abort;
    const args:Record<string,string|number>={property:item.property};
    if(action==='reporting.configure'){
      args.minimum_interval_s=mode==='defaults'?65535:mode==='disabled'?0:min;
      args.maximum_interval_s=mode==='disabled'?65535:mode==='periodic'?max:0;
      if(item.change_required)args.change_raw=['disabled','defaults'].includes(mode)?0:change;
    }
    try{
      const accepted=await api('operations',{method:'POST',signal:abort.signal,body:JSON.stringify({request_id:crypto.randomUUID(),admit_before:new Date(Date.now()+30000).toISOString(),target:{kind:'component',id:item.component_id},action,arguments:args,timeout_ms:30000,...(action==='reporting.configure'?{expected_revision:revision}:{})})});
      const deadline=Date.now()+35000;
      while(alive.current&&Date.now()<deadline){
        const operation=await api(`operations/${accepted.operation_id}`,{signal:abort.signal});
        if(!['queued','running'].includes(operation.status)){
          if(operation.status!=='succeeded')throw Error(t('{status}: {message}',{status:operation.status,message:operation.error?.message||t('Device configuration could not be confirmed.')}));
          const value=operation.result.configuration as Configuration;setObserved(value);
          if(value.minimum_interval_s!==undefined)setMin(value.minimum_interval_s);
          if(value.maximum_interval_s!==undefined&&value.maximum_interval_s<65535)setMax(value.maximum_interval_s||300);
          if(value.change_raw!==undefined)setChange(value.change_raw);
          setMode(value.mode==='disabled'?'disabled':value.mode==='change_only'?'change':'periodic');return;
        }
        await new Promise(resolve=>setTimeout(resolve,150));
      }
      if(alive.current)throw Error(t('The operation is still pending. Check Operations for its final outcome.'));
    }catch(e){if(alive.current)setError((e as Error).message)}finally{if(alive.current)setBusy(false)}
  }
  if(!item)return null;
  return <section aria-label={t('Reporting configuration')} class="reporting"><h2>{t('Reporting')}</h2><p>{t('Set how often the device reports a property. Changes are confirmed by reading the settings back from the device. Existing bindings remain unchanged.')}</p>
    <form onSubmit={e=>{e.preventDefault();void run('reporting.configure')}}><fieldset disabled={busy}><label>{t('Reported property')}<select aria-label={t('Reported property')} value={`${item.component_id}/${item.property}`} onChange={e=>{setSelected(e.currentTarget.value);setObserved(null);setError('');setChange(1)}}>{options.map(o=><option value={`${o.component_id}/${o.property}`}>{o.component_key} · {o.property}</option>)}</select></label>
      <label>{t('Reporting mode')}<select aria-label={t('Reporting mode')} value={mode} onChange={e=>setMode(e.currentTarget.value)}><option value="periodic">{t('Periodic and on change')}</option><option value="change">{t('On change only')}</option><option value="disabled">{t('Disabled')}</option><option value="defaults">{t('Restore device defaults')}</option></select></label>
      {!['disabled','defaults'].includes(mode)&&<div class="reporting-fields"><label>{t('Minimum interval (seconds)')}<input aria-label={t('Minimum interval (seconds)')} type="number" min="0" max="65534" required value={min} onInput={e=>setMin(Number(e.currentTarget.value))}/></label>{mode==='periodic'&&<label>{t('Maximum interval (seconds)')}<input aria-label={t('Maximum interval (seconds)')} type="number" min={Math.max(1,min)} max="65534" required value={max} onInput={e=>setMax(Number(e.currentTarget.value))}/></label>}{item.change_required&&<label>{t('Change threshold (raw units)')}<input aria-label={t('Change threshold (raw units)')} aria-describedby="reporting-change-unit" type="number" min="0" max={item.change_max} required value={change} onInput={e=>setChange(Number(e.currentTarget.value))}/><small id="reporting-change-unit">{t('Each unit: {unit}.',{unit:item.change_unit})}</small></label>}</div>}
      <div class="actions"><button type="submit">{t('Apply reporting')}</button><button type="button" onClick={()=>void run('reporting.read')}>{t('Read reporting')}</button></div></fieldset></form>
    <div aria-live="polite">{busy&&<p role="status">{t('Waiting for device confirmation…')}</p>}{error&&<p role="alert">{error}</p>}{observed&&<div role="status"><p>{t('Device configuration confirmed.')}</p><dl><dt>{t('Mode')}</dt><dd>{observed.mode==='disabled'?t('Disabled'):observed.mode==='change_only'?t('On change only'):t('Periodic and on change')}</dd>{observed.minimum_interval_s!==undefined&&<><dt>{t('Minimum interval')}</dt><dd>{tn(observed.minimum_interval_s,'{count} second','{count} seconds')}</dd></>}{observed.maximum_interval_s!==undefined&&<><dt>{t('Maximum interval')}</dt><dd>{tn(observed.maximum_interval_s,'{count} second','{count} seconds')}</dd></>}{observed.change_raw!==undefined&&<><dt>{t('Change threshold')}</dt><dd>{tn(observed.change_raw,'{count} raw unit','{count} raw units')}</dd></>}{observed.configuration_retained===false&&<p>{t('The device removed the reporting record when reporting was disabled.')}</p>}</dl></div>}</div>
  </section>
}
/** Reporting of one device, with the properties its recorded interview can configure. A device
 *  whose interview failed has none; nothing shows until the options are known. */
export function DeviceReporting({resource,revision,status,api}:{resource:string;revision:string;status:string;api:Api}){
  const [options,setOptions]=useState<ReportingOption[]|null>(null),[error,setError]=useState('');
  useEffect(()=>{let active=true;setOptions(null);setError('');if(status==='failed')return;api(`resources/${resource}/interview`).then(value=>{if(active)setOptions(value.reporting)}).catch(cause=>{if(active)setError((cause as Error).message)});return()=>{active=false}},[resource,revision,status]);
  if(error)return <section aria-label={t('Reporting configuration')} class="reporting"><h2>{t('Reporting')}</h2><p role="alert">{error}</p></section>;
  return options?<Reporting options={options} revision={revision} api={api}/>:null;
}
