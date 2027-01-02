import type {Json} from './api';
import {t} from './i18n';
/** The channels the gateway's networks other than `id` run on, for a new network's default. */
const radioOf=(c:Json,id:string,name='')=>({id,name,backend:c.backend,transport:c.transport,serial:c.serial??null,tls:c.tls??null,xbee:c.xbee??null});
// Coordinators are physical devices with one or more radios; networks are assigned to a radio.
// One-radio coordinators saved inline and radios configured on a network are read as devices.
export function settings(value:Json):Json {
  // A recorded MAC address or USB identity stays with the coordinator through every edit.
  const coordinators:Json[]=(value.coordinators||[]).map((c:Json)=>({id:c.id,name:c.name,model:c.model??null,...(c.mac?{mac:c.mac}:{}),...(c.usb?{usb:c.usb}:{}),radios:c.radios?c.radios.map((r:Json)=>({...r,name:r.name||''})):[radioOf(c,c.id)]}));
  const networks:Json[]=(value.networks||[]).map((n:Json)=>{
    if(n.coordinator_id || !n.backend)return {...n};
    coordinators.push({id:n.id,name:t('{name} radio',{name:n.name}),model:null,radios:[radioOf(n,n.id)]});
    return {id:n.id,name:n.name,coordinator_id:n.id,mode:n.mode,autostart:n.autostart!==false,recovery:n.recovery||'restore_blank',reconnect:n.reconnect!==false,reconnect_limit_seconds:n.reconnect_limit_seconds??600,transmit_power_dbm:n.transmit_power_dbm,...(n.traffic_statistics?{traffic_statistics:true}:{})};
  });
  return {networks,coordinators};
}
export function replace(items:Json[], item:Json) {
  return items.some(i=>i.id===item.id)?items.map(i=>i.id===item.id?item:i):[...items,item];
}
/** Every radio with its coordinator and display label, in registry order. */
export function radios(coordinators:Json[]):{coordinator:Json;radio:Json;label:string}[] {
  return coordinators.flatMap(c=>c.radios.map((radio:Json)=>({coordinator:c,radio,label:c.radios.length>1&&radio.name?`${c.name} · ${radio.name}`:c.name})));
}
/** Host of a TCP or TLS transport, or the serial device path. */
export function host(transport:string) {
  const value=transport.slice(transport.indexOf(':')+1);
  return transport.startsWith('serial:')?value:value.replace(/:\d*$/,'');
}
