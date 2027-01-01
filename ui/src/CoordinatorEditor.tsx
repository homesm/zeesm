import {Fragment} from 'preact';
import {useEffect, useRef, useState} from 'preact/hooks';
import {api, command, lines, type Json} from './api';
import {settings, replace, host, radios as radiosOf} from './networkSettings';
import presets from './coordinatorModels.json';

// Connection presets: each fills in its radios' drivers and ports or serial paths so the user
// enters only an address. A preset is not a claim that the device has been validated.
type RadioPreset = {name: string; soc: string; backend: string; port?: number; path?: string; baud?: number};
type ModelPreset = {id: string; vendor: string; family: string; name: string; connection: string; radios: RadioPreset[]};
const models = presets as ModelPreset[];
const families = [...new Set(models.map(m => `${m.vendor} ${m.family}`))];
import {t, formatDate} from './i18n';
import {protocolName, flowLabel, type Step} from './serialSweep';

const drivers: Record<string,string> = {znp:'TI ZNP', ezsp:'Silicon Labs EZSP', ember:'Silicon Labs Ember (EZSP)', espzb:'Espressif ESPZB', zhs:'ZigbeeHostStack (Spinel RCP)', deconz:'deCONZ / ConBee', xbee:'Digi XBee', emulator:'Coordinator emulator'};
const driverLabel = (id: string) => id === 'emulator' ? t('Coordinator emulator') : drivers[id];
const protocolOf = (radio: Json) => radio.transport.split(':', 1)[0] || 'tcp';
const portOf = (transport: string) => transport.startsWith('serial:') ? '' : transport.match(/:(\d*)$/)?.[1] ?? '';
const network = (radio: Json) => protocolOf(radio) !== 'serial';
// The daemon's search names the preset of the model a found coordinator reports.
const presetFor = (found: Json) => found.preset ? models.find(m => m.id === found.preset) : undefined;
const squash = (text: string) => text.toLowerCase().replace(/[^a-z0-9]/g, '');
const foundKey = (found: Json) => found.path || `${found.host}:${found.port}`;
/** The step a sweep is asking, in boxes of fixed width on a line of their own, so each value
 * changes in place. A value that changes is drawn anew, which rings its box in the accent colour, fading, and,
 * unless reduced motion is asked for, slides the value in. */
function SweepStep({check}: {check: Json}) {
  const step: Step = check.step;
  const fields: [string, string, string][] = [
    ...place(check.transport), ['driver', t('Driver'), protocolName(step)], ['baud', t('Baud rate'), String(step.baud)],
    ['flow', t('Flow control'), flowLabel(step.flow)], ['count', t('Step'), `${check.number} / ${check.steps}`],
  ];
  return <span class="sweep-now">{fields.map(([kind, label, value]) => <span key={kind} class="sweep-field">{label}<b key={value} class={`sweep-${kind}`}><span>{value}</span></b></span>)}</span>;
}
/** Where a radio is reached, as the first box: a serial radio's port, a network radio's address. */
const place = (transport?: string): [string, string, string][] => transport?.startsWith('serial:') ? [['port', t('Port'), transport.slice(7)]]
  : transport?.startsWith('tcp:') ? [['address', t('Address'), transport.slice(4)]] : [];
/** A radio's settings in the boxes of the sweep: where it is reached, its driver, then a serial
 * radio's speed and flow control. `verified` when its firmware runs with them, `unsupported` when
 * firmware answered that zeesm cannot run. */
function RadioSettings({driver, serial, transport, tone}: {driver: string; serial?: Json; transport?: string; tone: 'verified' | 'unsupported'}) {
  const fields: [string, string, string][] = [...place(transport), ['driver', t('Driver'), driverLabel(driver) ?? driver]];
  if (serial) fields.push(['baud', t('Baud rate'), String(serial.baud)], ['flow', t('Flow control'), flowLabel(serial.flow_control)]);
  // A network radio has no serial settings in zeesm: the adapter runs the serial link to its chip.
  return <span class={`sweep-now sweep-${tone}`}>{fields.map(([kind, label, value]) => <span key={kind} class="sweep-field">{label}<b class={`sweep-${kind}`}><span>{value}</span></b></span>)}
    {!serial && transport?.startsWith('tcp:') && <span class="sweep-note">{t('A network radio: zeesm reaches it over the network, so its baud rate and flow control are set on the adapter, not here.')}</span>}</span>;
}
/** The settings a check found, as boxes beside its words: verified, or firmware that answered but
 * cannot run with them, named by the driver it was recognized as (or else the one it was asked
 * as). A configured radio's stored check says `verified`; a found radio's answer is usable or not. */
function CheckedSettings({check, serial, transport}: {check: Json; serial?: Json; transport?: string}) {
  if (check.verified ?? usable(check)) return <RadioSettings driver={check.driver} serial={serial} transport={transport} tone="verified"/>;
  if (!['unsupported_firmware', 'other_driver'].includes(check.finding)) return null;
  const driver = (check.detected_driver === 'ezsp' ? 'ember' : check.detected_driver) || check.driver || check.asked;
  return driver ? <RadioSettings driver={driver} serial={serial} transport={transport} tone="unsupported"/> : null;
}
// A USB coordinator's identity as zeesm records it: USB vendor and product ID and the serial
// number of its USB chip, which stay the same on another port.
const usbIdentity = (found: Json): string | undefined =>
  found.usb_id && found.serial_number ? `${found.usb_id}/${found.serial_number}`.toLowerCase() : undefined;
// Whether reading a radio's firmware found one zeesm can run a network on.
const usable = (check: Json) => !!check.driver && ['zigbee_coordinator', 'other_driver', 'thread_radio'].includes(check.finding);
const checkState = (check: Json) => check.state === 'checking' ? 'checking' : check.state === 'failed' ? 'bad' : usable(check) ? 'ok' : 'bad';
// What a found coordinator reports for each radio of its preset, matched by chip.
function reportsFor(found: Json, radios: RadioPreset[]): (Json | undefined)[] {
  const left: Json[] = [...(found.radios || [])];
  return radios.map(r => { const at = left.findIndex(f => squash(String(f.chip)) === squash(r.soc)); return at < 0 ? undefined : left.splice(at, 1)[0]; });
}

export default function CoordinatorEditor({coordinator, operations, close}: {coordinator?: Json; operations: Json[]; close: () => void}) {
  const [current,setCurrent]=useState<Json|null>(null), [draft,setDraft]=useState<Json|null>(null);
  const [review,setReview]=useState<Json|null>(null), [receipt,setReceipt]=useState<Json|null>(null);
  const [busy,setBusy]=useState(false), [error,setError]=useState(''), [saved,setSaved]=useState(false);
  const heading=useRef<HTMLHeadingElement>(null), loaded=useRef('');
  const [found,setFound]=useState<Json|null>(null), [lookup,setLookup]=useState<Json|null>(null), [address,setAddress]=useState('');
  const [searching,setSearching]=useState(false), [searchError,setSearchError]=useState(''), [picked,setPicked]=useState('');
  // The firmware a found coordinator reports, by radio ID of the draft.
  const [reports,setReports]=useState<Record<string,Json>>({});
  // What reading each radio's firmware found, by radio ID of the draft.
  const [checks,setChecks]=useState<Record<string,Json>>({});
  const searchAbort=useRef<AbortController|null>(null), identifyAbort=useRef<AbortController|null>(null);
  // What reading each found coordinator's radios found right after a search, by found key.
  const [foundChecks,setFoundChecks]=useState<Record<string,Json[]>>({});
  // Whether USB devices of unknown kind are asked for coordinator firmware too.
  const [unknownToo,setUnknownToo]=useState(false);
  // The latest check of each configured radio, by radio ID: shown for coordinators found
  // again, and compared by IEEE address with the radios just read.
  const [savedChecks,setSavedChecks]=useState<Record<string,Json>>({});
  const [remembered,setRemembered]=useState<string[]>([]);
  const foundAbort=useRef<AbortController|null>(null);
  const id=useRef(coordinator?.id || crypto.randomUUID());
  const operation=operations.find(op=>op.operation_id===receipt?.operation_id) || receipt;
  const activating=!!operation && ['queued','running'].includes(operation.status);
  const defaultDriver=(value:Json)=>value.network_options.drivers.find((d:Json)=>d.compiled && d.id!=='emulator')?.id || 'emulator';
  useEffect(()=>{
    const controller=new AbortController(); heading.current?.focus();
    api('configuration',{signal:controller.signal}).then(value=>{
      setCurrent(value);
      setDraft(settings(value.configuration).coordinators.find((n:Json)=>n.id===id.current) || null);
    }).catch(error=>{if(!controller.signal.aborted)setError(error.message)});
    return()=>controller.abort();
  },[]);
  useEffect(()=>{
    if(operation?.status!=='succeeded' || loaded.current===operation.operation_id)return;
    loaded.current=operation.operation_id; setSaved(true); setReview(null);
    const controller=new AbortController();
    api('configuration',{signal:controller.signal}).then(value=>{setCurrent(value);setDraft(settings(value.configuration).coordinators.find((n:Json)=>n.id===id.current));})
      .catch(error=>{if(!controller.signal.aborted)setError(error.message)});
    return()=>controller.abort();
  },[operation?.operation_id,operation?.status]);
  function update(changes:Json) {setDraft(old=>({...old,...changes}));setReview(null);setSaved(false);setError('');}
  function updateRadio(index:number, changes:Json) {update({radios:draft!.radios.map((r:Json,i:number)=>i===index?{...r,...changes}:r)});}
  // A new coordinator starts from a model preset or a generic network or serial radio.
  function draftFor(kind:string):Json|null {
    const preset=models.find(m=>m.id===kind);
    const radio=(rid:string,name:string,backend:string,transport:string)=>({id:rid,name,backend,transport,serial:transport.startsWith('serial:')?{baud:115200,flow_control:'none'}:null,tls:null,xbee:backend==='xbee'?{api_mode:2}:null});
    if(!kind)return null;
    return preset
      ? {id:id.current,name:`${preset.vendor} ${preset.name}`,model:preset.id,radios:preset.radios.map(r=>({...radio(preset.radios.length===1?id.current:crypto.randomUUID(),preset.radios.length===1?'':r.name,r.backend,r.port?`tcp::${r.port}`:`serial:${r.path??''}`),...(r.baud?{serial:{baud:r.baud,flow_control:'none'}}:{})}))}
      : {id:id.current,name:'',model:null,radios:[radio(id.current,'',defaultDriver(current!),kind==='serial'?'serial:':'tcp:')]};
  }
  function choose(kind:string) {identifyAbort.current?.abort();setReview(null);setError('');setPicked('');setReports({});setChecks({});setDraft(draftFor(kind));}
  const compiled=(backend:string)=>!!current?.network_options.drivers.some((d:Json)=>d.id===backend&&d.compiled);
  // A found coordinator fills the same draft as choosing its model and typing its address. The
  // firmware the device reports for a radio chooses its driver where one fits.
  function use(found:Json) {
    const preset=presetFor(found), next=draftFor(preset?preset.id:found.connection)!;
    next.radios=next.radios.map((r:Json,i:number)=>found.connection==='network'
      ? {...r,transport:`tcp:${found.host}:${preset?portOf(r.transport):found.port}`}
      : i===0?{...r,transport:`serial:${found.path}`}:r);
    const reported:Record<string,Json>={};
    if(preset){
      reportsFor(found,preset.radios).forEach((report,i)=>{
        if(!report)return;
        reported[next.radios[i].id]=report;
        if(report.backend&&compiled(report.backend))next.radios[i]={...next.radios[i],backend:report.backend};
      });
    }else{
      next.name=found.name||found.path||'';
      if(found.backend&&compiled(found.backend))next.radios[0].backend=found.backend;
      if(found.radios?.length===1)reported[next.radios[0].id]=found.radios[0];
    }
    // The device's identity goes with it, so a later search recognizes it at another address.
    if(found.mac)next.mac=found.mac;
    const usb=usbIdentity(found);if(usb)next.usb=usb;
    // Radios read right after the search keep that reading and its driver; others are read now.
    const read=foundChecks[foundKey(found)];
    const done=read?.length===next.radios.length&&read.every(check=>check.state!=='checking');
    // The serial settings the radio answered with, such as hardware flow control, go with it.
    if(done)next.radios=next.radios.map((r:Json,i:number)=>{const driver=read[i].driver,serial=usable(read[i])&&r.transport.startsWith('serial:')&&read[i].serial?{serial:read[i].serial}:{};return driver&&compiled(driver)&&driver!==r.backend?{...r,...serial,backend:driver,xbee:driver==='xbee'?r.xbee||{api_mode:2}:null}:{...r,...serial};});
    setReview(null);setError('');setSaved(false);setPicked(foundKey(found));setReports(reported);setDraft(next);
    if(done){identifyAbort.current?.abort();setChecks(Object.fromEntries(next.radios.map((r:Json,i:number)=>[r.id,read[i]])));}
    else void identify(next.radios,reported);
  }
  // A USB device of unknown kind (no preset and no driver suggestion) is read only on request.
  const unknownUsb=(found:Json)=>!!found.unknown_kind;
  // The daemon reads each found radio's firmware once (`configuration/coordinators/read`): each
  // radio of its preset, the most likely driver first, a USB radio step by step until it answers,
  // devices of unknown kind only when `unknown` asks for them. Each line it sends is a found
  // coordinator's readings as they change. A new search stops the readings of the last one.
  async function readFound(items:Json[], unknown:boolean, controller:AbortController) {
    if(!items.length)return;
    try {
      for await(const update of lines('configuration/coordinators/read',{method:'POST',body:JSON.stringify({coordinators:items.map(foundKey),unknown}),signal:controller.signal})){
        if(controller.signal.aborted)return;
        setFoundChecks(old=>({...old,[update.key]:update.readings}));
      }
    } catch(error) {
      if(controller.signal.aborted)return;
      const message=(error as Error).message,keys=new Set(items.map(foundKey));
      setFoundChecks(old=>Object.fromEntries(Object.entries(old).map(([key,checks])=>[key,keys.has(key)?checks.map(check=>check.state==='checking'?{...check,state:'failed',message}:check):checks])));
    }
  }
  function askUnknown(checked:boolean) {
    setUnknownToo(checked);
    const controller=foundAbort.current;
    if(checked&&controller&&!controller.signal.aborted)void readFound(offered.filter(item=>unknownUsb(item)&&!foundChecks[foundKey(item)]?.length),true,controller);
  }
  // The configured radios by ID with their display labels.
  const configuredRadios=current?Object.fromEntries(radiosOf(settings(current.configuration).coordinators).map(r=>[r.radio.id,r])):{};
  // A radio just read whose IEEE address a configured radio's latest check recorded.
  function knownRadio(check:Json):string|undefined {
    if(!check.ieee)return undefined;
    const same=Object.values(savedChecks).find((saved:Json)=>saved.check?.ieee&&saved.check.ieee.toLowerCase()===String(check.ieee).toLowerCase());
    return same?configuredRadios[same.radio_id]?.label:undefined;
  }
  // What reading a found radio's firmware found, in plain words.
  function foundNote(check:Json):string {
    const radio=check.label||t('This radio'),firmware=check.firmware_version||check.firmware||'';
    if(check.state==='checking')return t('{radio}: reading its firmware…',{radio});
    if(check.state==='failed')return t('{radio}: its firmware was not read. {error}',{radio,error:check.message});
    const known=knownRadio(check),also=(text:string)=>known?`${text} ${t('This is the radio of {name}.',{name:known})}`:text;
    // An OpenThread RCP reads the same whether it was asked as ZigbeeHostStack's radio or found.
    switch(check.driver==='zhs'?'thread_radio':check.finding){
      case 'zigbee_coordinator':case 'other_driver':
        return also(check.driver?t('{radio}: Zigbee coordinator firmware {firmware}, checked {date}.',{radio,firmware,date:formatDate(check.checked_at)})
          :t('{radio}: {firmware} needs the {driver} driver, which this build does not include.',{radio,firmware,driver:driverLabel(check.detected_driver==='ezsp'?'ember':check.detected_driver)}));
      case 'thread_radio':
        return also(check.driver?t('{radio}: OpenThread RCP firmware {firmware} for ZigbeeHostStack, checked {date}.',{radio,firmware,date:formatDate(check.checked_at)})
          :t('{radio}: OpenThread RCP firmware, which this build cannot run a Zigbee network on.',{radio}));
      case 'unsupported_firmware':return also(t('{radio}: {firmware}, a version zeesm cannot run. Update its firmware.',{radio,firmware}));
      case 'unreachable':return check.reason==='in_use_elsewhere'?t('{radio}: in use by another program.',{radio}):t('{radio}: could not be reached.',{radio});
      case 'bootloader':return t('{radio}: its bootloader answered ({text}), so no Zigbee firmware is running. Restart the adapter; if the bootloader answers again, flash coordinator firmware onto it.',{radio,text:check.firmware});
      case 'text_console':return t('{radio}: it answered with text ({text}), as firmware with a command line does, such as router firmware. That is not a coordinator interface.',{radio,text:check.firmware});
      default:{
        // After a sweep, what was asked: every protocol at its speeds, then the text console.
        const asked=(check.swept as Step[]|undefined)?.filter(step=>step.ask==='driver')??[],speeds=asked.map(step=>step.baud);
        if(!asked.length)return t('{radio}: no Zigbee coordinator firmware answered. It may run other firmware, such as router firmware, or use another serial speed.',{radio});
        const tried={radio,count:check.swept.length,protocols:[...new Set(asked.map(protocolName))].join(', '),lowest:String(Math.min(...speeds)),highest:String(Math.max(...speeds))};
        // A device of unknown kind may well be something other than a Zigbee radio.
        return check.unknown?t('{radio}: no Zigbee coordinator firmware answered in {count} tries ({protocols} at {lowest} to {highest} baud, each with every flow control it can use), and its text console stayed silent. It may be another kind of device, or a Zigbee radio whose firmware does not use its serial port, such as most router firmware.',tried)
          :t('{radio}: no Zigbee coordinator firmware answered in {count} tries ({protocols} at {lowest} to {highest} baud, each with every flow control it can use), and its text console stayed silent. It may run firmware that does not use its serial port, such as most router firmware.',tried);
      }
    }
  }
  // The latest check of a configured radio, in plain words.
  function savedNote(label:string, saved?:Json):string {
    if(!saved)return t('{radio}: not checked yet.',{radio:label});
    const firmware=saved.firmware_version||saved.firmware||'';
    // ZigbeeHostStack runs the network itself on an OpenThread radio co-processor.
    if(saved.verified&&saved.driver==='zhs')return t('{radio}: OpenThread RCP firmware {firmware} for ZigbeeHostStack, checked {date}.',{radio:label,firmware,date:formatDate(saved.checked_at)});
    return saved.verified?t('{radio}: Zigbee coordinator firmware {firmware}, checked {date}.',{radio:label,firmware,date:formatDate(saved.checked_at)})
      :t('{radio}: not verified when checked {date}.',{radio:label,date:formatDate(saved.checked_at)});
  }
  // Records the MAC address or USB identity of a coordinator a search recognized by a reading,
  // so later searches recognize it wherever it is found.
  async function remember(item:Json) {
    const value=settings(current!.configuration),target=value.coordinators.find((c:Json)=>c.id===item.coordinator_id);
    if(!target)return;
    const usb=usbIdentity(item),candidate={...value,coordinators:replace(value.coordinators,{...target,...(item.mac?{mac:item.mac}:{}),...(usb?{usb}:{})})};
    setBusy(true);setError('');
    try {
      const checked=await api('configuration/networks/review',{method:'POST',body:JSON.stringify({settings:candidate,base_revision:current?.revision,base_fingerprint:current?.fingerprint})});
      if(!checked.valid){setError(checked.errors.map((issue:Json)=>issue.message).join(' '));return;}
      const receipt=await command({kind:'service',id:'daemon'},'configuration.networks.set',{settings:candidate},current?.revision);
      for(let attempt=0;;attempt++){
        const operation=await api(`operations/${receipt.operation_id}`);
        if(operation.status==='succeeded')break;
        if(!['queued','running'].includes(operation.status)){setError(operation.error?.message||t('Settings {status}.',{status:operation.status}));return;}
        if(attempt>=60){setError(t('The settings are still being saved. Check the coordinator again shortly.'));return;}
        await new Promise(resolve=>setTimeout(resolve,500));
      }
      setCurrent(await api('configuration'));setRemembered(old=>[...old,item.coordinator_id]);
    } catch(error){setError((error as Error).message)} finally{setBusy(false)}
  }
  // Each radio's firmware is read once, so its driver follows the firmware that answers. A radio
  // the adapter reports as an OpenThread RCP is asked as one first.
  async function identify(radios:Json[], reported:Record<string,Json>) {
    identifyAbort.current?.abort();
    const controller=new AbortController();identifyAbort.current=controller;
    setChecks({});
    for(const radio of radios){
      if(controller.signal.aborted)return;
      setChecks(old=>({...old,[radio.id]:{state:'checking'}}));
      const first=reported[radio.id]?.firmware==='thread_rcp'&&compiled('zhs')?'zhs':radio.backend==='emulator'?'':radio.backend;
      let result:Json;
      try {result=await api('configuration/coordinators/identify',{method:'POST',body:JSON.stringify({backend:first,transport:radio.transport,serial:radio.serial,tls:radio.tls,xbee:radio.xbee}),signal:controller.signal});}
      catch(error){if(controller.signal.aborted)return;result={state:'failed',message:(error as Error).message};}
      if(controller.signal.aborted)return;
      setChecks(old=>({...old,[radio.id]:result}));
      const driver=result.driver;
      // Only while the radio still has the settings that were read; a validation result is
      // cleared only when the driver changes.
      if(driver&&compiled(driver)&&driver!==radio.backend){setReview(null);setDraft((old:Json)=>old&&{...old,radios:old.radios.map((r:Json)=>r.id===radio.id&&r.transport===radio.transport&&r.backend===radio.backend?{...r,backend:driver,xbee:driver==='xbee'?r.xbee||{api_mode:2}:null}:r)});}
    }
  }
  // The firmware the adapter reports for a radio, in plain words, where it matters for the choice.
  const hostStackBuilt=compiled('zhs');
  function firmwareNote(report:Json):string {
    const chip=String(report.chip);
    switch(report.firmware){
      case 'router':return t('{chip} runs Zigbee router firmware, so it cannot be a coordinator. Flash Zigbee coordinator firmware onto it to run a network on it.',{chip});
      case 'thread_rcp':return !hostStackBuilt?t('{chip} runs OpenThread RCP firmware, which this build cannot run a Zigbee network on. Flash Zigbee coordinator firmware onto it.',{chip})
        :hostStackOn?t('{chip} runs OpenThread RCP firmware, so ZigbeeHostStack runs the Zigbee network on it.',{chip})
        :t('{chip} runs OpenThread RCP firmware. Choose ZigbeeHostStack as its driver to run a Zigbee network on it; saving turns ZigbeeHostStack on.',{chip});
      case 'thread_border_router':return t('{chip} runs a Thread border router on the adapter, so it serves no Zigbee network. Switch it to Zigbee coordinator firmware to use it here.',{chip});
      case 'other':return t('The adapter uses {chip} for another purpose, so it serves no Zigbee network.',{chip});
      default:return '';
    }
  }
  const radioLabel=(radio:Json)=>radio.name||t('This radio');
  // Software flow control takes XON and XOFF out of the byte stream, so only protocols whose
  // frames escape them can use it: EZSP, Spinel and XBee in API mode 2.
  const escapes=(radio:Json)=>['ezsp','ember','zhs'].includes(radio.backend)||(radio.backend==='xbee'&&radio.xbee?.api_mode===2);
  // A change that leaves a radio's protocol unable to use software flow control turns it off.
  const withoutSoftware=(radio:Json,change:Json)=>radio.serial?.flow_control==='software'&&!escapes({...radio,...change})?{serial:{...radio.serial,flow_control:'none'}}:{};
  // What reading a radio's firmware found, in plain words; where nothing answered, also what the
  // adapter reports.
  function checkNote(radio:Json):string {
    const check=checks[radio.id], report=reports[radio.id], label=radioLabel(radio);
    const reported=report?firmwareNote(report):'', also=(text:string)=>[text,reported].filter(Boolean).join(' ');
    if(!check)return reported;
    if(check.state==='checking')return t('{radio}: reading its firmware.',{radio:label});
    if(check.state==='failed')return also(t('{radio}: its firmware was not read. {error}',{radio:label,error:check.message}));
    const firmware=check.firmware_version||check.firmware||'';
    // An OpenThread RCP reads the same whether it was asked as ZigbeeHostStack's radio or found.
    const finding=check.driver==='zhs'?'thread_radio':check.finding;
    switch(finding){
      case 'zigbee_coordinator':case 'other_driver':
        return check.driver?t('{radio} answered with {firmware}, so its driver is {driver}.',{radio:label,firmware,driver:driverLabel(check.driver)})
          :t('{radio} answered with {firmware}, which needs the {driver} driver. This build does not include it.',{radio:label,firmware,driver:driverLabel(check.detected_driver==='ezsp'?'ember':check.detected_driver||radio.backend)});
      case 'thread_radio':
        return check.driver?t('{radio} runs OpenThread RCP firmware ({firmware}), so its driver is ZigbeeHostStack.',{radio:label,firmware})+(hostStackOn?'':' '+t('ZigbeeHostStack is off. Saving this coordinator turns it on; it runs only for radios that use it.'))
          :t('{chip} runs OpenThread RCP firmware, which this build cannot run a Zigbee network on. Flash Zigbee coordinator firmware onto it.',{chip:label});
      case 'unsupported_firmware':return t('{radio} answered with {firmware}, a version zeesm cannot run. Update its firmware.',{radio:label,firmware});
      case 'unreachable':return also(check.reason==='in_use_elsewhere'?t('{radio} is in use by another program, so its driver was not changed.',{radio:label}):t('{radio} could not be reached, so its driver was not changed.',{radio:label}));
      default:return also(t('{radio} gave no answer zeesm recognizes, so its driver was not changed.',{radio:label}));
    }
  }
  async function search(lookup?:string) {
    searchAbort.current?.abort();
    const controller=new AbortController();searchAbort.current=controller;
    setSearching(true);setSearchError('');
    try {
      const report=await api('configuration/coordinators/discover',{method:'POST',body:JSON.stringify(lookup?{address:lookup}:{}),signal:controller.signal});
      const saved=await api('radio-checks',{signal:controller.signal});
      setSavedChecks(Object.fromEntries(saved.items.map((item:Json)=>[item.radio_id,item])));
      // A new search stops reading the radios the last one found; a lookup adds to them.
      if(!lookup||!foundAbort.current||foundAbort.current.signal.aborted){foundAbort.current?.abort();foundAbort.current=new AbortController();}
      if(lookup)setLookup(report);else{setFound(report);setFoundChecks({});}
      void readFound(report.coordinators,unknownToo,foundAbort.current);
    } catch(error){if(!controller.signal.aborted)setSearchError((error as Error).message)}
    finally{if(!controller.signal.aborted)setSearching(false)}
  }
  useEffect(()=>()=>{searchAbort.current?.abort();identifyAbort.current?.abort();foundAbort.current?.abort();},[]);
  const shared=draft?.radios.every(network);
  function setHost(value:string) {
    update({radios:draft!.radios.map((r:Json)=>{const port=portOf(r.transport);return {...r,transport:`${protocolOf(r)}:${value}:${port}`};})});
  }
  function setProtocol(index:number, next:string) {
    const r=draft!.radios[index];
    updateRadio(index,{transport:next==='serial'?'serial:':`${next}:${network(r)?r.transport.slice(protocolOf(r).length+1):''}`,
      serial:next==='serial'?{baud:115200,flow_control:'none'}:null,
      tls:next==='tls'?{server_name:'',ca_file:'',client_identity:null}:null});
  }
  const preset=models.find(m=>m.id===draft?.model);
  function addRadio() {
    const named=draft!.radios.map((r:Json,i:number)=>({...r,name:r.name||preset?.radios[i]?.name||t('Radio {number}',{number:i+1})}));
    const first=named[0];
    update({radios:[...named,{id:crypto.randomUUID(),name:t('Radio {number}',{number:named.length+1}),backend:first.backend,transport:network(first)?`${protocolOf(first)}:${host(first.transport)}:`:'serial:',serial:network(first)?null:{baud:115200,flow_control:'none'},tls:null,xbee:null}]});
  }
  const assigned=(radio:Json)=>settings(current!.configuration).networks.find((n:Json)=>n.coordinator_id===radio.id);
  // ZigbeeHostStack is off until a radio uses it: saving such a radio turns it on.
  const hostStackOn=!!current?.configuration?.host_stack?.enabled;
  const needsHostStack=!hostStackOn && !!draft?.radios?.some((r:Json)=>r.backend==='zhs');
  const candidate=()=>{const value=settings(current!.configuration);return {...value,coordinators:replace(value.coordinators,draft!),...(needsHostStack?{host_stack:{enabled:true}}:{})};};
  const locked=busy || activating;
  const offered=[...(lookup?.coordinators||[]),...(found?.coordinators||[])].filter((item,index,all)=>all.findIndex(other=>foundKey(other)===foundKey(item))===index);
  const added=[...(lookup?.added||[]),...(found?.added||[])].filter((item,index,all)=>all.findIndex(other=>foundKey(other)===foundKey(item))===index);
  // Where a coordinator was found: host name and address, or the serial port.
  const whereFound=(item:Json,preset?:ModelPreset)=>item.connection==='network'?(item.host_name&&item.host_name.toLowerCase()!==item.host?`${item.host_name} · ${item.host}`:item.host)+(preset?'':`:${item.port}`):item.path;
  async function validate(event:Event) {
    event.preventDefault();setBusy(true);setError('');setReview(null);
    try {setReview(await api('configuration/networks/review',{method:'POST',body:JSON.stringify({settings:candidate(),base_revision:current?.revision,base_fingerprint:current?.fingerprint})}));}
    catch(error){setError((error as Error).message)}finally{setBusy(false)}
  }
  async function save() {
    if(!review?.valid)return;setBusy(true);setError('');
    try {setReceipt(await command({kind:'service',id:'daemon'},'configuration.networks.set',{settings:candidate()},current?.revision));}
    catch(error){setError((error as Error).message)}finally{setBusy(false)}
  }
  return <section class="panel coordinator-editor" aria-label={t('Coordinator settings')}>
    <div class="editor-heading"><div><p class="eyebrow">{t('Coordinator settings')}</p><h2 ref={heading} tabIndex={-1}>{coordinator ? t('Edit coordinator') : t('Add coordinator')}</h2></div><button onClick={close} disabled={locked}>{t('Close editor')}</button></div>
    <p>{t('A coordinator is the physical device. Some devices hold two or more radios; each radio can run its own Zigbee network.')}</p>
    {error && <p class="error" role="alert">{error}</p>}
    {!current ? <p role="status">{t('Loading coordinator settings.')}</p> : <form onSubmit={validate}>
      {!coordinator && <fieldset class="found-coordinators" disabled={locked} aria-busy={searching}><legend>{t('Found coordinators')}</legend>
        {!found && !searching && <p class="field-help">{t('Scan your local network and USB ports for coordinators that are ready to add. Nothing is scanned until you ask.')}</p>}
        {searching && <p role="status">{t('Searching your local network and USB ports for coordinators.')}</p>}
        {searchError && <p class="error" role="alert">{t('The coordinator search failed. {error}',{error:searchError})}</p>}
        {offered.length>0 && <ul role="list" class="found-list" aria-label={t('Found coordinators')}>
          {offered.map((item:Json)=>{const key=foundKey(item),preset=presetFor(item),label=preset?`${preset.vendor} ${preset.name}`:item.name||item.model||t('USB serial device');return <li key={key} class={picked===key?'picked':''}>
            <div><strong>{label}</strong>
            <span>{whereFound(item,preset)}</span>
            {(item.chips?.length>0||(!preset&&item.backend))&&<span>{[item.chips?.length?t('Radio chips: {chips}.',{chips:item.chips.join(', ')}):'',!preset&&item.backend?t('Driver: {driver}',{driver:driverLabel(item.backend)}):''].filter(Boolean).join(' ')}</span>}
            {(foundChecks[key]||[]).map((check:Json,index:number)=><Fragment key={index}><span class="found-check" data-state={checkState(check)} role="status"><i aria-hidden="true"/>{foundNote(check)}</span>{check.state==='checking'&&check.step&&<SweepStep check={check}/>}{check.state!=='checking'&&check.state!=='failed'&&<CheckedSettings check={check} serial={check.serial} transport={check.transport}/>}</Fragment>)}
            {unknownUsb(item)&&!foundChecks[key]?.length&&<span class="muted">{t('A USB device of unknown kind: its firmware is read only when you turn that on below.')}</span>}</div>
            <button type="button" aria-label={t('Use {name}',{name:label})} aria-pressed={picked===key} onClick={()=>use(item)}>{t('Use this coordinator')}</button></li>})}
        </ul>}
        {found && !searching && !offered.length && <p>{t('No new coordinators were found.')}</p>}
        {found && <label class="check"><input type="checkbox" checked={unknownToo} onChange={e=>askUnknown(e.currentTarget.checked)}/>{t('Also read the firmware of USB devices of unknown kind')}</label>}
        {found && <p class="field-help">{t('Each found radio is asked which firmware it runs, the most likely kind first. A USB radio is asked at its usual speed first, then at 115,200, 230,400, 460,800 and 921,600 baud with each flow control its protocol can use, then the other kinds its chip may run, and last whether a bootloader or a command line answers. A USB device of unknown kind is asked for every kind in turn, the most common first; a device that is no coordinator, such as a modem, receives those requests too.')}</p>}
        {added.length>0 && <ul role="list" class="found-list" aria-label={t('Coordinators already added')}>
          {added.map((item:Json)=>{
            const key=foundKey(item),target=settings(current.configuration).coordinators.find((c:Json)=>c.id===item.coordinator_id);
            const transports:string[]=(target?.radios||[]).map((r:Json)=>r.transport);
            const moved=item.connection==='network'?!transports.some(tr=>[item.host,item.host_name].filter(Boolean).map((h:string)=>h.toLowerCase()).includes(host(tr).toLowerCase())):!transports.includes(`serial:${item.path}`);
            const usb=usbIdentity(item),record=!!target&&!remembered.includes(item.coordinator_id)&&((!!item.mac&&!target.mac)||(!!usb&&!target.usb));
            return <li key={`added ${key}`}><div><strong>{t('{name}: already added',{name:item.coordinator_name})}</strong>
              <span>{whereFound(item,presetFor(item))}</span>
              {moved&&<span>{t('Found here; its settings use {configured}.',{configured:transports.map(host).filter((h,i,all)=>all.indexOf(h)===i).join(', ')})}</span>}
              {(target?.radios||[]).map((radio:Json)=>{const saved=savedChecks[radio.id]?.check;return <Fragment key={radio.id}><span class="found-check" data-state={saved?(saved.verified?'ok':'bad'):'none'}><i aria-hidden="true"/>{savedNote(radio.name||item.coordinator_name,saved)}</span>
                {saved&&<CheckedSettings check={saved} serial={radio.transport.startsWith('serial:')?radio.serial:undefined} transport={radio.transport}/>}</Fragment>})}
              {remembered.includes(item.coordinator_id)&&<span role="status">{t('Remembered: later searches recognize this device wherever it is found.')}</span>}
            </div>{record&&<button type="button" disabled={locked} onClick={()=>void remember(item)}>{t('Remember this device')}</button>}</li>})}
        </ul>}
        {found?.container && <p class="field-help">{t('zeesm runs in a container. It finds network coordinators only when the container uses the host network, and USB coordinators only when they are passed to the container.')}</p>}
        {found?.network==='unavailable' && <p class="field-help">{t('The local network search could not run on this system.')}</p>}
        {found?.usb==='unsupported' && <p class="field-help">{t('USB search is not available on this system.')}</p>}
        {lookup && !lookup.coordinators.length && <p role="status">{lookup.already_added?t('The coordinator at {address} is already added.',{address:lookup.address}):t('No coordinator information was found at {address}. Choose your coordinator below and enter its address.',{address:lookup.address})}</p>}
        <div class="coordinator-fields found-lookup">
          <label>{t('Coordinator address')}<input maxLength={253} placeholder="192.168.1.20" value={address} onInput={e=>setAddress(e.currentTarget.value)} onKeyDown={e=>{if(e.key==='Enter'){e.preventDefault();if(address.trim())void search(address.trim());}}}/></label>
          <div class="actions"><button type="button" disabled={searching||!address.trim()} onClick={()=>void search(address.trim())}>{t('Look up')}</button><button type="button" disabled={searching} onClick={()=>{setLookup(null);void search();}}>{found?t('Search again'):t('Scan for coordinators')}</button></div>
        </div>
        <p class="field-help">{t('Not in the list? Coordinators behind a router, VPN or another network cannot be found automatically. Enter the address to look it up.')}</p>
      </fieldset>}
      {!coordinator && <fieldset disabled={locked}><legend>{t('Coordinator type')}</legend><div class="coordinator-fields">
        <label>{t('Your coordinator')}<select value={draft?(draft.model||(network(draft.radios[0])?'network':'serial')):''} onChange={e=>choose(e.currentTarget.value)}>
          <option value="">{t('Choose a coordinator')}</option>
          {families.map(family=><optgroup key={family} label={family}>{models.filter(m=>`${m.vendor} ${m.family}`===family).map(m=><option key={m.id} value={m.id}>{`${m.vendor} ${m.name}`}</option>)}</optgroup>)}
          <optgroup label={t('Other devices')}><option value="network">{t('Other coordinator on the local network')}</option><option value="serial">{t('Other USB or serial coordinator')}</option></optgroup>
        </select></label>
      </div><p class="field-help">{t('A known model fills in its radios and ports from the manufacturer settings. This does not mean the model has been tested with zeesm.')}</p></fieldset>}
      {draft && <>
      <fieldset disabled={locked}><legend>{t('Coordinator identity')}</legend><div class="coordinator-fields">
        <label>{t('Coordinator name')}<input required maxLength={512} value={draft.name} onInput={e=>update({name:e.currentTarget.value})}/></label>
        {shared && <label>{preset?t('IP address or host name'):draft.radios.length>1?t('IP address or host name'):t('Coordinator IP address and port')}<input required maxLength={4000} placeholder={preset||draft.radios.length>1?'192.168.1.20':'192.168.1.20:6638'} value={preset||draft.radios.length>1?host(draft.radios[0].transport):draft.radios[0].transport.slice(protocolOf(draft.radios[0]).length+1)} onInput={e=>preset||draft.radios.length>1?setHost(e.currentTarget.value):updateRadio(0,{transport:protocolOf(draft.radios[0])+':'+e.currentTarget.value})}/></label>}
        {!shared && draft.radios.length===1 && <label>{t('Serial device path')}<input required maxLength={4000} placeholder="/dev/serial/by-id/…" value={draft.radios[0].transport.slice(7)} onInput={e=>updateRadio(0,{transport:'serial:'+e.currentTarget.value})}/></label>}
      </div>
      {picked && <p class="field-help" role="status">{t('Filled in from the found coordinator. Check the settings, then validate and save.')}</p>}
      {preset && <p class="field-help">{preset.radios.length>1&&t('{model} has {count} radios. Each one can run its own Zigbee network.',{model:`${preset.vendor} ${preset.name}`,count:preset.radios.length})+' '}{t('Radio chips: {chips}.',{chips:preset.radios.map(r=>r.soc).join(', ')})} {hostStackBuilt?t('Each radio needs Zigbee coordinator firmware, or OpenThread RCP firmware for ZigbeeHostStack.'):t('Each radio needs Zigbee coordinator firmware.')}</p>}
      {draft.radios.some((r:Json)=>checks[r.id]?.state==='checking')&&<p class="field-help" role="status">{t('Reading the firmware of each radio to choose its driver. A program using a radio now may lose its connection for a moment.')}</p>}
      {draft.radios.map((radio:Json)=>{const note=checkNote(radio);return note?<p key={radio.id} class="field-help" role="note">{note}</p>:null;})}
      </fieldset>
      <details open={!preset} class="radio-settings"><summary>{preset?t('Advanced radio settings'):t('Radio settings')}</summary>
      {draft.radios.map((radio:Json,index:number)=>{const protocol=protocolOf(radio),owner=assigned(radio);return <fieldset key={radio.id} disabled={locked} aria-label={draft.radios.length>1?t('Radio {name}',{name:radio.name||index+1}):t('Radio')}>
        <legend>{draft.radios.length>1?t('Radio {name}',{name:radio.name||index+1}):t('Radio')}{owner?' · '+t('used by {network}',{network:owner.name}):''}</legend>
        <div class="coordinator-fields">
        {draft.radios.length>1 && <label>{t('Radio name')}<input required maxLength={128} value={radio.name} onInput={e=>updateRadio(index,{name:e.currentTarget.value})}/></label>}
        <label>{t('Radio driver')}<select value={radio.backend} onChange={e=>{const backend=e.currentTarget.value;updateRadio(index,{backend,xbee:backend==='xbee'?{api_mode:2}:null,...withoutSoftware(radio,{backend,xbee:backend==='xbee'?{api_mode:2}:null}),...(backend==='emulator'?{transport:`tcp:${host(radio.transport)}:${portOf(radio.transport)}`,serial:null,tls:null}:{})})}}>
          {current.network_options.drivers.map((driver:Json)=><option key={driver.id} value={driver.id} disabled={!driver.compiled}>{!driver.compiled?t('{driver} (not in this build)',{driver:driverLabel(driver.id)}):driver.id==='zhs'&&!hostStackOn?t('{driver} (off)',{driver:driverLabel(driver.id)}):driverLabel(driver.id)}</option>)}
        </select></label>
        <label>{t('Connection type')}<select value={protocol} onChange={e=>setProtocol(index,e.currentTarget.value)}>
          <option value="tcp">{t('TCP over IP')}</option><option value="tls" disabled={radio.backend==='emulator'}>{t('TCP with TLS')}</option><option value="serial" disabled={radio.backend==='emulator'||!current.network_options.serial_available}>{t('Serial port')}</option>
        </select></label>
        {protocol==='serial'
          ? draft.radios.length>1 && <label>{t('Serial device path')}<input required maxLength={4000} placeholder="/dev/serial/by-id/…" value={radio.transport.slice(7)} onInput={e=>updateRadio(index,{transport:'serial:'+e.currentTarget.value})}/></label>
          : (shared && (preset||draft.radios.length>1)) ? <label>{t('Port')}<input required inputMode="numeric" maxLength={5} value={portOf(radio.transport)} onInput={e=>updateRadio(index,{transport:`${protocol}:${host(radio.transport)}:${e.currentTarget.value}`})}/></label>
          : !shared && <label>{t('Coordinator IP address and port')}<input required maxLength={4000} placeholder="192.168.1.20:6638" value={radio.transport.slice(protocol.length+1)} onInput={e=>updateRadio(index,{transport:protocol+':'+e.currentTarget.value})}/></label>}
        {protocol==='serial' && <><label>{t('Baud rate')}<select value={radio.serial?.baud} onChange={e=>updateRadio(index,{serial:{...radio.serial,baud:Number(e.currentTarget.value)}})}>{current.network_options.baud_rates.map((baud:number)=><option key={baud} value={baud}>{baud}</option>)}</select></label>
        <label>{t('Flow control')}<select value={radio.serial?.flow_control} onChange={e=>updateRadio(index,{serial:{...radio.serial,flow_control:e.currentTarget.value}})}><option value="none">{t('None')}</option>{escapes(radio)&&<option value="software">{t('Software (XON/XOFF)')}</option>}<option value="hardware">{t('Hardware (RTS/CTS)')}</option></select></label></>}
        {radio.backend==='xbee' && <label>{t('XBee API framing')}<select value={radio.xbee?.api_mode||2} onChange={e=>{const xbee={api_mode:Number(e.currentTarget.value)};updateRadio(index,{xbee,...withoutSoftware(radio,{xbee})});}}><option value={1}>{t('API mode 1')}</option><option value={2}>{t('Escaped API mode 2')}</option></select></label>}
        </div>
        {radio.backend==='zhs' && !hostStackOn && <p class="field-help" role="note">{t('ZigbeeHostStack is off. Saving this coordinator turns it on; it runs only for radios that use it.')}</p>}
        {protocol==='tls' && <div class="coordinator-fields">
          <label>{t('TLS server name')}<input required value={radio.tls?.server_name||''} onInput={e=>updateRadio(index,{tls:{...radio.tls,server_name:e.currentTarget.value}})}/></label>
          <label>{t('CA certificate file')}<input required placeholder="/etc/zeesm/coordinator-ca.pem" value={radio.tls?.ca_file||''} onInput={e=>updateRadio(index,{tls:{...radio.tls,ca_file:e.currentTarget.value}})}/></label>
          <label class="check-label"><input type="checkbox" checked={!!radio.tls?.client_identity} onChange={e=>updateRadio(index,{tls:{...radio.tls,client_identity:e.currentTarget.checked?{certificate_file:'',private_key_file:''}:null}})}/>{t('Client certificate authentication')}</label>
          {radio.tls?.client_identity && <><label>{t('Client certificate file')}<input required value={radio.tls.client_identity.certificate_file} onInput={e=>updateRadio(index,{tls:{...radio.tls,client_identity:{...radio.tls.client_identity,certificate_file:e.currentTarget.value}}})}/></label>
          <label>{t('Client private-key file')}<input required value={radio.tls.client_identity.private_key_file} onInput={e=>updateRadio(index,{tls:{...radio.tls,client_identity:{...radio.tls.client_identity,private_key_file:e.currentTarget.value}}})}/></label></>}
        </div>}
        {draft.radios.length>1 && <div class="actions"><button type="button" disabled={!!owner} title={owner?t('Assign {network} to another radio first.',{network:owner.name}):undefined} onClick={()=>update({radios:draft.radios.filter((_:Json,i:number)=>i!==index)})}>{t('Remove radio')}</button></div>}
      </fieldset>})}
      {draft.radios.length<4 && <div class="actions"><button type="button" disabled={locked} onClick={addRadio}>{t('Add radio')}</button></div>}
      <p class="field-help">{draft.radios.some((r:Json)=>r.backend==='emulator')?t('The emulator accepts loopback TCP addresses only.'):t('Attach to an existing network using matching coordinator firmware.')} {t('TLS fields reference files on the daemon host; no secret contents are entered here.')}</p>
      </details>
      <div class="actions"><button class="primary" disabled={locked}>{t('Validate settings')}</button></div>
      </>}
    </form>}
    {operation && <p role="status">{t('Settings {status}.',{status:operation.status})}{operation.error?.message && ' '+operation.error.message}</p>}
    {saved && <p role="status">{t('Coordinator settings saved. Other running networks remain connected.')}</p>}
    {review && <section aria-label={t('Coordinator validation result')}><h3>{review.valid?t('Settings ready to save'):t('Settings need changes')}</h3>
      {review.errors.length>0 && <ul>{review.errors.map((issue:Json,index:number)=><li key={index}>{issue.message}</li>)}</ul>}
      {review.valid && <p>{t('Saving updates the coordinator registry without restarting the gateway. Unassigned radios stay disconnected.')}</p>}
      {review.valid && current?.apply_available && <button class="primary" onClick={save} disabled={locked}>{t('Save coordinator')}</button>}
    </section>}
  </section>;
}
