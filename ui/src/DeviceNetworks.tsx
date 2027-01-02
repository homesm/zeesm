import type {ComponentChildren} from 'preact';
import type {Json} from './api';
import {formatNumber, t, tn} from './i18n';
import {badge, badgeTone} from './NetworkReconnect';
import {statusLabel} from './labels';
import ChipRow from './ChipRow';

/** A switch per network, after "All networks", with a count each; hidden for a single network. */
export function NetworkSwitch({networks, counts, total, value, onChange, label}: {networks: Json[]; counts: Map<string, string | number>; total: number; value: string; onChange: (network: string) => void; label: string}) {
  // Every network switch row has the same heading, so rows on one page line up.
  if (networks.length < 2) return null;
  const sorted = [...networks].sort((a, b) => String(a.name).localeCompare(String(b.name)) || String(a.id).localeCompare(String(b.id)));
  return <ChipRow heading={t('Network')} label={label} value={value} onChange={onChange} items={[
    {key: '', label: t('All networks'), count: formatNumber(total)},
    ...sorted.map(network => ({key: network.id as string, label: String(network.name), count: counts.get(network.id) ?? 0, tone: badgeTone(network) || 'none' as const, title: badge(network)})),
  ]}/>;
}
/** Availability states the device list filters by, in the order people look for problems. */
const STATES = ['online', 'offline', 'unavailable', 'unknown'];
const stateLabel = (state: string) => ({online: t('Online'), offline: t('Offline'), unavailable: t('Unavailable'), unknown: t('Unknown')} as Record<string, string>)[state] ?? statusLabel(state);
/** Filter by availability: one switch per state that some device in view has, with counts. */
export function AvailabilitySwitch({resources, value, onChange}: {resources: Json[]; value: string; onChange: (state: string) => void}) {
  const counts = new Map<string, number>();
  for (const resource of resources) counts.set(resource.availability, (counts.get(resource.availability) ?? 0) + 1);
  const states = [...STATES.filter(state => counts.has(state) || state === value), ...[...counts.keys()].filter(state => !STATES.includes(state))];
  if (states.length < 2 && !value) return null;
  return <ChipRow class="availability-switch" heading={t('Status')} label={t('Show devices that are')} value={value} onChange={onChange} items={[
    {key: '', label: t('Any state'), count: formatNumber(resources.length)},
    ...states.map(state => ({key: state, label: stateLabel(state), count: formatNumber(counts.get(state) ?? 0), tone: state === 'online' ? 'success' as const : state === 'offline' ? 'danger' as const : 'none' as const})),
  ]}/>;
}
/** Devices per network: one line with how many devices are online and networks running, then
 * a switch per network that shows only its devices. A single network needs no switch. */
export default function DeviceNetworks({networks, resources, value, onChange, children}: {networks: Json[]; resources: Json[]; value: string; onChange: (network: string) => void; children?: ComponentChildren}) {
  const counts = new Map<string, {total: number; online: number}>();
  for (const resource of resources) {
    const count = counts.get(resource.network_id) ?? {total: 0, online: 0};
    count.total++; if (resource.availability === 'online') count.online++;
    counts.set(resource.network_id, count);
  }
  const chosen = networks.find(network => network.id === value);
  const shown = chosen ? counts.get(chosen.id) ?? {total: 0, online: 0} : {total: resources.length, online: resources.filter(resource => resource.availability === 'online').length};
  const running = networks.filter(network => network.state === 'ready').length;
  const labels = new Map(networks.map(network => {
    const count = counts.get(network.id) ?? {total: 0, online: 0};
    return [network.id as string, `${formatNumber(count.online)}/${formatNumber(count.total)}`];
  }));
  return <div class="network-overview">
    <p class="network-summary" role="status">
      <span><strong>{formatNumber(shown.online)}</strong> {tn(shown.total, 'of {count} device online', 'of {count} devices online')}</span>
      {chosen ? <span><i class={`state-dot ${badgeTone(chosen)}`}/> {badge(chosen)}</span> : <span><strong>{formatNumber(running)}</strong> {tn(networks.length, 'of {count} network running', 'of {count} networks running')}</span>}
    </p>
    <NetworkSwitch networks={networks} counts={labels} total={resources.length} value={value} onChange={onChange} label={t('Show devices of')}/>
    {children}
  </div>;
}
