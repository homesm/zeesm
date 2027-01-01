import {useState} from 'preact/hooks';
import {api,type Json} from './api';
import {t,formatDate} from './i18n';
import {statusClass} from './labels';

// Plain explanation of a firmware check result; the driver names come from the caller.
function explain(check:Json,adapter:(backend:string)=>string):string {
  const driver=adapter(check.driver),detected=check.detected_driver?adapter(check.detected_driver):'';
  switch(check.finding){
    // ZigbeeHostStack runs the network itself on a radio co-processor, not coordinator firmware.
    case 'zigbee_coordinator':return check.driver==='zhs'
      ?check.source==='running_network'
        ?t('Zigbee network {network} is running on this radio with ZigbeeHostStack.',{network:check.network})
        :t('This radio runs OpenThread RCP firmware, which ZigbeeHostStack runs the Zigbee network on.')
      :check.source==='running_network'
        ?t('Zigbee network {network} is running on this radio, so its coordinator firmware works with {driver}.',{network:check.network,driver})
        :t('This radio runs Zigbee coordinator firmware for {driver}.',{driver});
    case 'unsupported_firmware':return t('This radio runs {driver} firmware that zeesm cannot use. Update it to current Zigbee coordinator firmware.',{driver});
    case 'other_driver':return t('This radio runs Zigbee coordinator firmware for {detected}, not {driver}. Edit the coordinator and choose the {detected} driver.',{detected,driver});
    case 'thread_radio':return t('This radio runs Thread (OpenThread) firmware, not Zigbee coordinator firmware. Reflash it with Zigbee coordinator firmware for {driver} to use it here.',{driver});
    case 'no_answer':return t('The radio did not answer as Zigbee coordinator firmware. Check the driver and serial speed, or reflash it with Zigbee coordinator firmware.');
    case 'unreachable':return check.reason==='in_use_elsewhere'
      ?t('Another program on this computer is using the radio. Close it and check again.')
      :t('Could not connect to the radio. Check that it is powered and that the address or port is right.');
    case 'in_use':return t('Zigbee network {network} is starting on this radio. Check again once it is running or stopped.',{network:check.network});
    default:return t('Unknown result.');
  }
}
export function RadioCheck({radio,state,adapter,refresh}:{radio:Json,state?:Json,adapter:(backend:string)=>string,refresh:()=>void}) {
  const [running,setRunning]=useState(false),[error,setError]=useState('');
  if(radio.backend==='emulator')return null;
  const check=state?.check,checking=running||!!state?.checking;
  async function run(){setRunning(true);setError('');try{await api(`radio-checks/${radio.id}`,{method:'POST'})}catch(e){setError((e as Error).message)}finally{setRunning(false);refresh()}}
  return <div class="radio-check" role="group" aria-label={t('Firmware check')}>
    {checking?<p role="status"><span class={statusClass('warning')}>{t('Checking')}</span> {t('Checking the radio firmware.')}</p>
    :!check?<p><span class={statusClass('')}>{t('Not checked')}</span> {t('The firmware has not been checked yet.')}</p>
    :<>
      <p><span class={statusClass(check.verified?'success':check.finding==='in_use'?'warning':'danger')}>{check.verified?t('Verified'):t('Not verified')}</span> {t('Checked {date}',{date:formatDate(check.checked_at)})}</p>
      <p role={check.verified?undefined:'alert'}>{explain(check,adapter)}</p>
      {!check.current&&<p class="muted">{t('The connection settings changed after this check.')}</p>}
      {(check.firmware||check.ieee||check.chip)&&<dl>
        {check.firmware&&<><dt>{t('Firmware')}</dt><dd>{check.firmware_version||check.firmware}</dd></>}
        {check.chip&&<><dt>{t('Chip')}</dt><dd>{check.chip}</dd></>}
        {check.ieee&&<><dt>{t('IEEE address')}</dt><dd>{check.ieee}</dd></>}
      </dl>}
      {!check.hardware_tested&&<p class="muted">{t('This check has not yet been tested with real {driver} hardware.',{driver:adapter(check.driver)})}</p>}
    </>}
    {error&&<p role="alert">{error}</p>}
    <button disabled={checking} onClick={()=>void run()}>{check?t('Check again'):t('Check firmware')}</button>
  </div>
}
