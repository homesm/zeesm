import {useEffect, useRef, useState} from 'preact/hooks';
import type {ComponentChildren, RefObject} from 'preact';
import {labels, readingText, SwitchControl} from './DeviceValues';
import {batteryReading, eventComponents, lastReport, latestAction, mainReading, mainReadings, switches, type Reading} from './deviceSummary';
import type {Json} from './api';
import {useSettings, type DeviceView} from './appSettings';
import type {Seen} from './gateway';
import {formatDate, formatRelative, t} from './i18n';
import {statusLabel} from './labels';
import {Reinterview,interviewNotice} from './Reinterview';
import {DeviceLeft} from './DeviceLeft';
import {useVirtualRows} from './virtual';
type Props = {items: Json[]; initialId?: string; observations: Json; actions: Json; seen: Record<string, Seen>; movedTo?: Map<string, Json>; networks: Map<string, Json>; showNetwork: boolean; onVisible: (ids: string[]) => void; onSelect: (id: string) => void; act: (target: Json, action: string, args: Json, revision?: string) => Promise<boolean>; api: (path: string, options?: RequestInit) => Promise<any>; canManage: boolean};
/** A device that left this network and joined another: where it is now, with a link to it. */
function MovedNotice({moved, networks, onSelect}: {moved?: Json; networks: Map<string, Json>; onSelect: (id: string) => void}) {
  if (!moved) return null;
  const network = networks.get(moved.network_id)?.name ?? moved.network_id;
  return <p class="moved-notice" role="note"><span class="badge tip">{t('Now on {network}', {network})}</span> {t('It joined the “{network}” Zigbee network as {name}.', {network, name: moved.name})} <button class="link" onClick={() => onSelect(moved.id)}>{t('Open {name}', {name: moved.name})}</button></p>;
}
/** The same in a compact card or a list row: the badge opens the device where it is now. */
function MovedLink({moved, networks, onSelect}: {moved?: Json; networks: Map<string, Json>; onSelect: (id: string) => void}) {
  if (!moved) return null;
  const network = networks.get(moved.network_id)?.name ?? moved.network_id;
  return <button class="link moved-link" title={t('Open {name}', {name: moved.name})} onClick={() => onSelect(moved.id)}>{t('Now on {network}', {network})}</button>;
}
const signalLabel = (quality?: string) => ({exceptional: t('exceptional'), good: t('good'), fair: t('fair'), weak: t('weak')} as Record<string, string>)[quality ?? ''] ?? t('unknown');
const signalTitle = t('Reception of the last frame on its last hop to the gateway. A device that reaches the gateway through another device shows that final link.');
const leftNote = (resource: Json) => t('This device left the network on {date}. zeesm keeps its name, groups and settings in case it joins again.', {date: formatDate(resource.left_at)});
const interviewBadge = (status: string) => status === 'failed' ? t('Interview failed') : status === 'incomplete' ? t('Interview incomplete') : '';
/** What an action value says, in plain words: "single", "on", "double press" and so on. */
const actionText = (action: Json) => String(action.action ?? action.event).replaceAll('_', ' ');
/** A saved network's devices are read from storage; their values return when the network loads. */
const savedNetwork = (networks: Map<string, Json>, resource: Json) => !!networks.get(resource.network_id)?.saved;
function ReadingRow({reading, resource, observations, first}: {reading: Reading; resource: Json; observations: Json; first: boolean}) {
  const observation = observations[`${reading.component.id}/${reading.property}`];
  return <div class={first ? 'device-reading' : 'device-reading secondary'} aria-label={t('{property} reading for {name}', {property: reading.property, name: resource.name})}><span>{labels()[reading.property] || reading.schema.label || reading.property}</span><strong>{readingText(reading.property, reading.schema, observation)}</strong>{observation?.stale && <small>{t('stale')}</small>}</div>;
}
/** What every view shows of one device: its switches, readings, latest action, battery, when it was
 * last heard and how well. A stopped network's devices show none of them. */
function summary(resource: Json, {observations, actions, seen, networks}: Pick<Props, 'observations' | 'actions' | 'seen' | 'networks'>) {
  const saved = savedNetwork(networks, resource), toggles = saved ? [] : switches(resource), readings = saved ? [] : mainReadings(resource), battery = saved ? undefined : batteryReading(resource);
  const action = latestAction(resource, actions), events = !saved && eventComponents(resource).length > 0;
  const batteryValue = battery && observations[`${battery.component.id}/battery`], readingTime = lastReport(resource, observations);
  // When the network last heard the device: any frame, a reading or an action.
  const reported = [seen[resource.id]?.at, readingTime, action?.observed_at].filter(Boolean).sort().pop() as string | undefined;
  return {saved, toggles, readings, battery, batteryValue, action, events, reported, signal: seen[resource.id], network: networks.get(resource.network_id)};
}
const hasSignal = (signal?: Seen): signal is Seen => !!signal && (signal.lqi != null || signal.rssi != null);
const signalNumber = (signal: Seen) => signal.lqi != null ? t('LQI {lqi}', {lqi: signal.lqi}) : t('{rssi} dBm', {rssi: signal.rssi!});
const subtitle = (resource: Json, network: Json | undefined, showNetwork: boolean) => [resource.manufacturer, resource.model, showNetwork && network ? network.name : ''].filter(Boolean).join(' · ');

export default function DeviceList(props: Props) {
  const view = useSettings().settings.layouts.devices;
  // Longer lists render only the rows in view; the compact cards and list rows are light enough
  // to draw more of them in full.
  const full = view === 'default' ? 24 : 100;
  if (props.items.length > full) return <VirtualDevices key={view} {...props} view={view}/>;
  return view === 'list' ? <DeviceTable {...props}/> : <DeviceCards {...props} compact={view === 'compact'}/>;
}
/** Reports which devices are on screen, so only their readings are followed. */
function useVisible(root: RefObject<HTMLElement>, items: Json[], onVisible: (ids: string[]) => void) {
  const order = items.map(item => item.id).join(',');
  useEffect(() => {
    const visible = new Set<string>();
    const observer = new IntersectionObserver(entries => {
      for (const entry of entries) {
        const id = (entry.target as HTMLElement).dataset.resource!;
        if (entry.isIntersecting) visible.add(id); else visible.delete(id);
      }
      onVisible([...visible]);
    }, {rootMargin: '160px'});
    root.current?.querySelectorAll('[data-resource]').forEach(element => observer.observe(element));
    return () => { observer.disconnect(); onVisible([]); };
  }, [order, onVisible]);
}
const retrying = (resource: Json, interviewing: string[]) => !resource.left_at && (resource.interview === 'failed' || resource.interview === 'incomplete' || interviewing.includes(resource.id));

function DeviceCards(props: Props & {compact: boolean}) {
  const {items, observations, movedTo, networks, showNetwork, onVisible, onSelect, act, api, canManage, compact} = props;
  const root = useRef<HTMLDivElement>(null);
  // A re-interview started on a card stays there until it reports its outcome.
  const [interviewing, setInterviewing] = useState<string[]>([]);
  useVisible(root, items, onVisible);
  return <div class={compact ? 'devices device-grid compact' : 'devices device-grid'} ref={root}>{items.map(resource => {
    const {saved, toggles, readings, battery, batteryValue, action, events, reported, signal, network} = summary(resource, props);
    const retry = retrying(resource, interviewing);
    const reinterview = retry && <Reinterview compact key={resource.id} resource={resource.id} revision={resource.revision} api={api} enabled={canManage} onStart={() => setInterviewing(old => old.includes(resource.id) ? old : [...old, resource.id])} onComplete={async () => {}}/>;
    const values = <>
      {saved && <p class="device-saved" role="note">{t('{network} is stopped. Open the device to see its last values.', {network: network?.name ?? ''})}</p>}
      {readings.map((reading, index) => <ReadingRow key={`${reading.component.id}/${reading.property}`} reading={reading} resource={resource} observations={observations} first={index === 0}/>)}
      {events && <div class={readings.length ? 'device-reading secondary device-action' : 'device-reading device-action'} aria-label={t('Latest action of {name}', {name: resource.name})}><span>{t('Latest action')}</span>{action ? <><strong>{actionText(action)}</strong><small title={formatDate(action.observed_at)}>{formatRelative(action.observed_at)}</small></> : <strong class="muted">{t('None since the gateway started')}</strong>}</div>}
      {toggles.length > 0 && <div class="device-switches">{toggles.map(component => <SwitchControl key={component.id} component={component} resource={resource} observations={observations} act={act}/>)}</div>}
    </>;
    const batteryFact = battery && <span aria-label={t('{property} reading for {name}', {property: 'battery', name: resource.name})}>{t('Battery')}: <strong>{readingText('battery', battery.schema, batteryValue)}</strong></span>;
    if (compact) return <article key={resource.id} class="device compact" data-resource={resource.id}>
      <div class="device-heading">
        <div class="device-title"><button class="device-name" onClick={() => onSelect(resource.id)}>{resource.name}</button><p title={subtitle(resource, network, showNetwork)}>{subtitle(resource, network, showNetwork)}</p></div>
        <span class={`badge ${resource.availability === 'online' ? 'success' : ''}`}>{statusLabel(resource.availability)}</span>
      </div>
      {(interviewBadge(resource.interview) || resource.left_at || movedTo?.get(resource.id)) && <p class="device-badges">
        {interviewBadge(resource.interview) && <span class="badge warning" title={interviewNotice(resource.interview)}>{interviewBadge(resource.interview)}</span>}
        {resource.left_at && <span class="badge warning" title={leftNote(resource)}>{t('Left network')}</span>}
        <MovedLink moved={movedTo?.get(resource.id)} networks={networks} onSelect={onSelect}/>
      </p>}
      {values}
      <div class="device-facts">
        {batteryFact}
        {!saved && <span title={reported ? formatDate(reported) : undefined} aria-label={reported ? t('Last seen {time}', {time: formatRelative(reported)}) : undefined}>{reported ? formatRelative(reported) : t('Not seen since the gateway started')}</span>}
        {!saved && hasSignal(signal) && <span class={`device-signal ${signal.quality ?? ''}`} title={`${t('Signal: {quality}', {quality: signalLabel(signal.quality)})}. ${signalTitle}`}>{signalNumber(signal)}</span>}
      </div>
      {reinterview}
    </article>;
    return <article key={resource.id} class="device" data-resource={resource.id}>
      <div class="device-heading">
        <div class="device-icon" aria-hidden="true">{toggles.length ? '↯' : '°'}</div>
        <div class="device-title"><button class="device-name" onClick={() => onSelect(resource.id)}>{resource.name}</button><p>{[resource.manufacturer, resource.model].filter(Boolean).join(' · ')}{showNetwork && network && <><br/><span class="device-network">{t('Network: {network}', {network: network.name})}</span></>}</p></div>
        <span class={`badge ${resource.availability === 'online' ? 'success' : ''}`}>{statusLabel(resource.availability)}</span>
      </div>
      {interviewNotice(resource.interview) && <p class="interview-notice" role="note"><span class="badge warning">{interviewBadge(resource.interview)}</span> {interviewNotice(resource.interview)}</p>}
      <DeviceLeft resource={resource}/>
      <MovedNotice moved={movedTo?.get(resource.id)} networks={networks} onSelect={onSelect}/>
      {values}
      <div class="device-facts">
        {batteryFact}
        {!saved && <span title={reported ? formatDate(reported) : undefined}>{reported ? t('Last seen {time}', {time: formatRelative(reported)}) : t('Not seen since the gateway started')}</span>}
        {!saved && hasSignal(signal) && <span class={`device-signal ${signal.quality ?? ''}`} title={signalTitle}>{t('Signal: {quality}', {quality: signalLabel(signal.quality)})} · {signalNumber(signal)}</span>}
      </div>
      {reinterview}
      <button class="link device-open" onClick={() => onSelect(resource.id)} aria-label={t('Details and settings for {device}', {device: resource.name})}>{t('Details and settings')}</button>
    </article>;
  })}</div>;
}

/** The list view's column headings; narrow screens hide them and label each value instead. */
const ListHead = () => <div class="device-table-row head" role="row" aria-rowindex={1}>{[t('Device'), t('Status'), t('Value'), t('Battery'), t('Last seen'), t('Signal')].map(heading => <span key={heading} role="columnheader">{heading}</span>)}</div>;
function DeviceTable(props: Props) {
  const root = useRef<HTMLDivElement>(null);
  const [interviewing, setInterviewing] = useState<string[]>([]);
  useVisible(root, props.items, props.onVisible);
  return <div class="device-table" role="table" aria-label={t('Devices')} aria-rowcount={props.items.length + 1} ref={root}>
    <ListHead/>
    {props.items.map((resource, index) => <ListRow key={resource.id} {...props} resource={resource} rowIndex={index + 2} name={<button class="device-name" onClick={() => props.onSelect(resource.id)}>{resource.name}</button>}>
      {retrying(resource, interviewing) && <Reinterview compact resource={resource.id} revision={resource.revision} api={props.api} enabled={props.canManage} onStart={() => setInterviewing(old => old.includes(resource.id) ? old : [...old, resource.id])} onComplete={async () => {}}/>}
    </ListRow>)}
  </div>;
}
/** One device as a table row: name and model, state, readings or switches, battery, last heard, signal.
 * A scrolled row has a fixed height, so its value is the one summary the default view's rows show. */
function ListRow(props: Props & {resource: Json; rowIndex: number; name: ComponentChildren; brief?: boolean; style?: Json; children?: ComponentChildren}) {
  const {resource, observations, movedTo, networks, showNetwork, onSelect, act, rowIndex, name, brief, style, children} = props;
  const {saved, toggles, readings, battery, batteryValue, action, events, reported, signal, network} = summary(resource, props);
  const shown = readings.slice(0, 2);
  return <div class="device-table-row" role="row" aria-rowindex={rowIndex} data-resource={resource.id} style={style}>
    <div role="cell" class="cell-device">{name}<p title={subtitle(resource, network, showNetwork)}>{subtitle(resource, network, showNetwork)}</p></div>
    <div role="cell" class="cell-state">
      <span class={`badge ${resource.availability === 'online' ? 'success' : ''}`}>{statusLabel(resource.availability)}</span>
      {interviewBadge(resource.interview) && <span class="badge warning" title={interviewNotice(resource.interview)}>{interviewBadge(resource.interview)}</span>}
      {resource.left_at && <span class="badge warning" title={leftNote(resource)}>{t('Left network')}</span>}
      <MovedLink moved={movedTo?.get(resource.id)} networks={networks} onSelect={onSelect}/>
    </div>
    {brief ? <div role="cell" class="cell-value"><RowSummary {...props}/></div> : <div role="cell" class="cell-value">
      {saved && <span class="muted">{t('Network stopped')}</span>}
      {shown.map(reading => {
        const observation = observations[`${reading.component.id}/${reading.property}`];
        return <span key={`${reading.component.id}/${reading.property}`} class="list-reading" title={labels()[reading.property] || reading.schema.label || reading.property} aria-label={t('{property} reading for {name}', {property: reading.property, name: resource.name})}>{readingText(reading.property, reading.schema, observation)}{observation?.stale && <small> {t('stale')}</small>}</span>;
      })}
      {events && <span class="list-reading" aria-label={t('Latest action of {name}', {name: resource.name})}>{action ? <>{actionText(action)} <small title={formatDate(action.observed_at)}>{formatRelative(action.observed_at)}</small></> : <small>{t('None since the gateway started')}</small>}</span>}
      {toggles.map(component => <SwitchControl key={component.id} component={component} resource={resource} observations={observations} act={act}/>)}
      {children}
    </div>}
    <div role="cell">{battery && <><span class="cell-label">{t('Battery')}: </span><span aria-label={t('{property} reading for {name}', {property: 'battery', name: resource.name})}>{readingText('battery', battery.schema, batteryValue)}</span></>}</div>
    <div role="cell">{!saved && <><span class="cell-label">{t('Last seen')}: </span><span title={reported ? formatDate(reported) : undefined}>{reported ? formatRelative(reported) : t('Not seen since the gateway started')}</span></>}</div>
    <div role="cell">{!saved && hasSignal(signal) && <span class={`device-signal ${signal.quality ?? ''}`} title={signalTitle}><span class="cell-label">{t('Signal')}: </span>{signalLabel(signal.quality)} · {signalNumber(signal)}</span>}</div>
  </div>;
}

/** The summary a scrolled row shows: the latest action, a switch, or the main reading. */
function RowSummary({resource, observations, actions, networks, act}: Pick<Props, 'observations' | 'actions' | 'networks' | 'act'> & {resource: Json}) {
  const component = resource.components.find((c: Json) => c.capabilities.some((cap: Json) => cap.id === 'zeesm.switch'));
  const on = component && observations[`${component.id}/on`];
  const saved = savedNetwork(networks, resource), main = mainReading(resource), reading = main && observations[`${main.component.id}/${main.property}`], action = latestAction(resource, actions);
  return <div class="device-summary">{saved ? <span>{t('Network stopped')}</span> : action && !main ? <span title={formatDate(action.observed_at)}>{t('Latest action: {action}, {time}', {action: actionText(action), time: formatRelative(action.observed_at)})}</span> : component && on?.quality === 'known' && typeof on.value === 'boolean' ? <button disabled={resource.availability !== 'online'} aria-label={on.value ? t('Turn {device} off', {device: resource.name}) : t('Turn {device} on', {device: resource.name})} onClick={() => act({kind: 'component', id: component.id}, 'switch.set', {on: !on.value})}>{on.value ? t('Turn off') : t('Turn on')}</button> : <span>{main ? readingText(main.property, main.schema, reading) : t('Waiting for a report')}</span>}{reading?.stale && <small>{t('Stale')}</small>}</div>;
}
const rowHeights: Record<DeviceView, number> = {default: 116, compact: 64, list: 52}, overscan = 3;
function VirtualDevices(props: Props & {view: DeviceView}) {
  const {items, initialId, networks, showNetwork, onVisible, onSelect, view} = props;
  const rowHeight = rowHeights[view];
  const {root, setPosition, first, end, start, stop} = useVirtualRows(rowHeight, items.length, overscan);
  const [active, setActive] = useState(0);
  const rendered = items.slice(start, stop);
  const signature = rendered.map(r => r.id).join(',');
  const order = items.map(item => item.id).join(','), initial = useRef(true);
  useEffect(() => { onVisible(signature.split(',').filter(Boolean)); return () => onVisible([]); }, [signature, onVisible]);
  // Return to the opened device. Reading/availability updates never move a list.
  useEffect(() => {
    const index = initial.current ? Math.max(0, items.findIndex(item => item.id === initialId)) : 0;
    initial.current = false;
    root.current?.scrollTo({top: index * rowHeight});
    setPosition(old => ({...old, top: root.current?.scrollTop || 0})); setActive(index);
  }, [order]);
  function move(index: number, focus = false) {
    const next = Math.max(0, Math.min(items.length - 1, index)), element = root.current!;
    setActive(next);
    if (next * rowHeight < element.scrollTop) element.scrollTop = next * rowHeight;
    else if ((next + 1) * rowHeight > element.scrollTop + element.clientHeight) element.scrollTop = (next + 1) * rowHeight - element.clientHeight;
    setPosition({top: element.scrollTop, height: element.clientHeight});
    if (focus) requestAnimationFrame(() => element.querySelector<HTMLButtonElement>(`[data-index="${next}"]`)?.focus({preventScroll: true}));
  }
  function key(event: KeyboardEvent, index: number) {
    const moves: Record<string, number> = {ArrowDown: index + 1, ArrowUp: index - 1, Home: 0, End: items.length - 1, PageDown: index + Math.max(1, end - first - 1), PageUp: index - Math.max(1, end - first - 1)};
    if (event.key in moves) { event.preventDefault(); move(moves[event.key], true); }
  }
  const tabIndex = active >= start && active < stop ? active : first;
  const name = (resource: Json, index: number) => <button class="device-name" data-index={index} tabIndex={index === tabIndex ? 0 : -1} onFocus={() => setActive(index)} onKeyDown={event => key(event, index)} onClick={() => onSelect(resource.id)}>{resource.name}</button>;
  const spacer = (height: number) => <div aria-hidden="true" role={view === 'list' ? 'presentation' : undefined} style={{height}}/>;
  const rows = rendered.map((resource, offset) => {
    const index = start + offset;
    if (view === 'list') return <ListRow key={resource.id} {...props} resource={resource} rowIndex={index + 2} name={name(resource, index)} brief style={{height: rowHeight}}/>;
    return <div key={resource.id} class={view === 'compact' ? 'device-row compact' : 'device-row'} role="listitem" aria-posinset={index + 1} aria-setsize={items.length} style={{height: rowHeight}} data-resource={resource.id}>
      <div>{name(resource, index)}<p>{resource.manufacturer} · {resource.model}{showNetwork && networks.get(resource.network_id) ? ` · ${networks.get(resource.network_id)!.name}` : ''}</p><span class="badge">{statusLabel(resource.availability)}</span>{interviewBadge(resource.interview) && <> <span class="badge warning" title={interviewNotice(resource.interview)}>{interviewBadge(resource.interview)}</span></>}{resource.left_at && <> <span class="badge warning">{t('Left network')}</span></>}</div>
      <RowSummary {...props} resource={resource}/>
    </div>;
  });
  return <section aria-label={t('Device inventory')}>
    <div class="inventory-paging"><p id="inventory-keys">{t('Use ↑/↓, Home/End or Page Up/Down on a device name. Open a device for all controls.')}</p><span aria-live="polite">{t('Showing {first}–{last} of {total}', {first: first + 1, last: end, total: items.length})}</span><button disabled={first === 0} onClick={() => move(Math.max(0, first - Math.max(1, end - first - 1)))}>{t('Previous devices')}</button><button disabled={end === items.length} onClick={() => move(Math.min(items.length - 1, end + Math.max(1, end - first - 2)))}>{t('Next devices')}</button></div>
    {view === 'list' ? <div class="device-table" role="table" aria-label={t('Devices')} aria-describedby="inventory-keys" aria-rowcount={items.length + 1}>
      <ListHead/>
      <div class="virtual-devices" role="rowgroup" ref={root}>{spacer(start * rowHeight)}{rows}{spacer((items.length - stop) * rowHeight)}</div>
    </div> : <div class="virtual-devices" role="list" aria-label={t('Devices')} aria-describedby="inventory-keys" ref={root}>
      {spacer(start * rowHeight)}{rows}{spacer((items.length - stop) * rowHeight)}
    </div>}
  </section>;
}
