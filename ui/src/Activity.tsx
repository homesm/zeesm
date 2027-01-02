import {useMemo} from 'preact/hooks';
import type {Json} from './api';
import {ACTIVITY_KINDS, ACTIVITY_ROWS, type ActivityRow, type ActivitySettings} from './gateway';
import {formatDate, formatNumber, t, tn} from './i18n';
import {networkStateLabel, statusLabel} from './labels';
import {useVirtualRows} from './virtual';

// The live activity feed: device reports, button and lock events, commands with their outcome
// and evidence, and network status, newest first. It subscribes only while shown, takes no
// snapshot, keeps a bounded number of entries in the browser and marks where history is missing.
const ROW = 58;
const kindLabel = (kind: string) => ({state: t('Reports'), event: t('Events'), operation: t('Commands'), network: t('Network status')} as Record<string, string>)[kind] ?? kind;
const badge = (kind: string) => ({state: t('Report'), event: t('Event'), operation: t('Command'), network: t('Network'), gap: t('Missing')} as Record<string, string>)[kind] ?? kind;
const evidenceLabel = (item: Json) => item.kind === 'observed_state'
  ? ({matched: t('State matches request'), conflicting: t('State differs from request'), partial: t('Some requested values observed'), observed: t('State read')} as Record<string, string>)[item.confirmation] ?? t('State observed')
  : ({transmitted: t('Sent to coordinator'), transport_ack: t('Transport acknowledged'), protocol_response: t('Device response'), durable_local_commit: t('Saved locally')} as Record<string, string>)[item.kind] ?? item.kind;
function value(item: Json) {
  if (item.quality !== 'known') return t('unknown');
  const text = typeof item.value === 'number' ? formatNumber(item.value) : typeof item.value === 'string' ? item.value : JSON.stringify(item.value);
  return item.stale ? `${text} ${t('(stale)')}` : text;
}
function describe(row: ActivityRow): string {
  const data = row.data;
  if (row.kind === 'state') return data.changes.map((item: Json) => {
    const property = String(item.path).split('/')[1] ?? item.path;
    return property === 'on' && item.quality === 'known' && typeof item.value === 'boolean' ? (item.value ? t('Turned on') : t('Turned off')) : `${property}: ${value(item)}`;
  }).join(' · ');
  if (row.kind === 'event') return data.event === 'gap' ? t('Events may be missing: {reason}', {reason: String(data.parameters?.reason ?? '')}) : t('Event: {event}', {event: String(data.parameters?.action ?? data.event).replaceAll('_', ' ')});
  if (row.kind === 'operation') return [`${data.action}: ${statusLabel(data.status)}`, ...data.evidence.map(evidenceLabel), ...(data.error ? [data.error] : [])].join(' · ');
  if (row.kind === 'network') return networkStateLabel(data.state);
  return t('Activity may be missing here: the gateway no longer held its history when this view continued.');
}

type Props = {rows: ActivityRow[]; settings: ActivitySettings; onSettings: (settings: ActivitySettings) => void; resources: Json[]; networks: Json[]};
export default function Activity({rows, settings, onSettings, resources, networks}: Props) {
  const owners = useMemo(() => {
    const map = new Map<string, Json>();
    for (const resource of resources) {
      map.set(resource.id, resource);
      for (const component of resource.components) map.set(component.id, resource);
    }
    return map;
  }, [resources]);
  const networkNames = useMemo(() => new Map(networks.map(item => [item.id as string, item.name as string])), [networks]);
  const devices = useMemo(() => resources.filter(resource => !resource.left_at && (!settings.network || resource.network_id === settings.network)).sort((a, b) => a.name.localeCompare(b.name) || a.id.localeCompare(b.id)), [resources, settings.network]);
  const newest = useMemo(() => rows.slice().reverse(), [rows]);
  const {root, first, end, start, stop} = useVirtualRows(ROW, newest.length, 6);
  const subject = (row: ActivityRow) => {
    if (row.kind === 'network') return row.data.name ?? networkNames.get(row.data.id) ?? row.data.id;
    if (row.kind === 'operation') {
      const target = row.data.target ?? {};
      return target.kind === 'network' ? networkNames.get(target.id) ?? target.id : owners.get(target.id)?.name ?? (target.kind === 'service' ? t('Gateway') : target.id);
    }
    if (row.kind === 'gap') return '';
    return owners.get(row.data.resource_id ?? row.target)?.name ?? row.target;
  };
  const change = (next: Partial<ActivitySettings>) => onSettings({...settings, ...next});
  const toggle = (kind: string, on: boolean) => change({kinds: on ? [...settings.kinds, kind].filter((k, i, all) => all.indexOf(k) === i) : settings.kinds.filter(k => k !== kind)});
  return <section class="panel activity" aria-label={t('Activity')}>
    <div class="activity-controls">
      <label>{t('Zigbee network')}<select value={settings.network} onChange={event => { const network = event.currentTarget.value; change({network, device: settings.device && owners.get(settings.device)?.network_id !== network && network ? '' : settings.device}); }}><option value="">{t('All Zigbee networks')}</option>{networks.map(item => <option key={item.id} value={item.id}>{item.name}</option>)}</select></label>
      <label>{t('Device')}<select value={settings.device} onChange={event => change({device: event.currentTarget.value})}><option value="">{t('All devices')}</option>{devices.map(item => <option key={item.id} value={item.id}>{item.name}</option>)}</select></label>
      <fieldset class="activity-kinds"><legend>{t('Show')}</legend>{ACTIVITY_KINDS.map(kind => <label key={kind} class="check"><input type="checkbox" checked={settings.kinds.includes(kind)} onChange={event => toggle(kind, event.currentTarget.checked)}/>{kindLabel(kind)}</label>)}</fieldset>
      <button type="button" onClick={() => change({paused: !settings.paused})}>{settings.paused ? t('Resume') : t('Pause')}</button>
    </div>
    <p class="muted">{t('Commands appear for administrators and for the commands this credential sent. Availability checks and measurement polls that the gateway sends on its own are not commands and are not listed.')}</p>
    <p class="muted" role="status">{!settings.kinds.length ? t('Choose at least one kind of activity.') : settings.paused ? t('Paused. The gateway holds new activity for about a minute and shows it when you resume; anything older is marked as missing.') : tn(rows.length, 'Live, newest first: {count} entry. Up to {limit} are kept in this view.', 'Live, newest first: {count} entries. Up to {limit} are kept in this view.', {limit: formatNumber(ACTIVITY_ROWS)})}</p>
    <div class="activity-rows" role="list" aria-label={t('Activity entries')} ref={root}>
      <div aria-hidden="true" style={{height: start * ROW}}/>
      {newest.slice(start, stop).map((row, offset) => {
        const text = describe(row), name = subject(row);
        return <div key={row.id} class={`activity-row kind-${row.kind}`} role="listitem" aria-posinset={start + offset + 1} aria-setsize={newest.length} data-activity-id={row.id} style={{height: ROW}} title={text}>
          <span class="activity-meta"><time dateTime={row.at}>{formatDate(row.at, 'time')}</time><span class={row.kind === 'gap' ? 'badge warning' : row.kind === 'operation' && row.data.status === 'failed' ? 'badge danger' : 'badge'}>{badge(row.kind)}</span>{name && <strong>{name}</strong>}</span>
          <span class="activity-text">{text}</span>
        </div>;
      })}
      <div aria-hidden="true" style={{height: (newest.length - stop) * ROW}}/>
    </div>
    {!newest.length && settings.kinds.length > 0 && <p class="empty" role="status">{settings.paused ? t('Nothing was received before the pause.') : t('Waiting for activity…')}</p>}
    {newest.length > 0 && <p class="muted">{t('Showing {first}–{last} of {total}', {first: first + 1, last: end, total: newest.length})}</p>}
  </section>;
}
