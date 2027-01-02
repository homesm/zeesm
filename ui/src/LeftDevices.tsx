import type {ComponentChildren} from 'preact';
import type {Json} from './api';
import {t, tn} from './i18n';
import {NetworkSwitch} from './DeviceNetworks';
import {DeviceViewSwitch} from './DeviceViewSwitch';

/** Devices that left their network: kept with their name, groups and settings so they are known
 * when they join again, and listed apart from the network's current devices. */
export default function LeftDevices({networks, items, total, network, onNetwork, search, onSearch, filters, children}: {networks: Json[]; items: Json[]; total: Json[]; network: string; onNetwork: (network: string) => void; search: string; onSearch: (value: string) => void; filters?: ComponentChildren; children: ComponentChildren}) {
  const counts = new Map<string, number>();
  for (const resource of total) counts.set(resource.network_id, (counts.get(resource.network_id) ?? 0) + 1);
  return <>
    <p class="muted">{t('These devices left their network. zeesm keeps their name, groups and settings, so a device that joins again is back as it was, without pairing it as new.')}</p>
    <div class="network-overview"><NetworkSwitch networks={networks} counts={counts} total={total.length} value={network} onChange={onNetwork} label={t('Show devices that left')}/>{filters}</div>
    <div class="toolbar"><input aria-label={t('Search devices')} placeholder={t('Search devices, models or manufacturers')} value={search} onInput={event => onSearch(event.currentTarget.value)}/><div class="toolbar-end"><span>{tn(items.length, '{count} device', '{count} devices')}</span><DeviceViewSwitch/></div></div>
    {children}
    {!items.length && <p class="empty">{total.length ? t('No device left this network.') : t('No device has left a network.')}</p>}
  </>;
}
