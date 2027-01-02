import {lazy, Suspense} from 'preact/compat';
import {useState} from 'preact/hooks';
import DeviceLifecycle from './DeviceLifecycle';
import {DeviceSettings} from './DeviceSettings';
import {Interview} from './Interview';
import {FirmwareUpdate} from './FirmwareUpdate';
import {DeviceValues, labels} from './DeviceValues';
import {DeviceSignal} from './DeviceSignal';
import {DeviceAvailability} from './DeviceAvailability';
import {KnownDevice} from './KnownDevice';
import {DeviceLeft} from './DeviceLeft';
import {DeviceReporting} from './Reporting';
import {interviewNotice} from './Reinterview';
import {colorDefinitions} from './ColorControls';
import {statusLabel} from './labels';
import {api, type Json} from './api';
import {t, formatDate} from './i18n';
import type {DeviceView} from './route';
import {useSupportBlock} from './supportState';
import type {Started} from './DeviceReplace';
type Act = (target: Json, action: string, args: Json, revision?: string) => Promise<boolean>;
const DeviceConsole = lazy(() => import('./DeviceConsole'));
// Collapsed until opened; the console code loads only then.
function AdvancedConsole({resource, observations}: {resource: Json; observations: Json}) {
  const [open, setOpen] = useState(false);
  return <section class="device-console" aria-label={t('Advanced: device settings console')}><h2>{t('Advanced: device settings console')}</h2><p class="warning">{t('Changing values here can change how the device behaves. Use it only for settings you understand.')}</p><button aria-expanded={open} onClick={() => setOpen(!open)}>{open ? t('Hide console') : t('Open console')}</button>{open && <Suspense fallback={<p role="status">{t('Loading view…')}</p>}><DeviceConsole resource={resource} observations={observations}/></Suspense>}</section>;
}
const DeviceSupport = lazy(() => import('./DeviceSupport'));
// Recording a device to add support for it; the code loads only when the view is shown.
function SupportView({resource, scopes}: {resource: Json; scopes: string[]}) {
  return <section class="device-support-view" aria-label={t('Device support')}><h2>{t('Device support')}</h2><p>{t('Record what this device does when something is missing, share the result and make it work with a profile of your own.')}</p><Suspense fallback={<p role="status">{t('Loading view…')}</p>}><DeviceSupport resource={resource} scopes={scopes}/></Suspense></section>;
}
const DirectControl = lazy(() => import('./DirectControl'));
const DeviceReplace = lazy(() => import('./DeviceReplace'));
// The replacement flow loads only when someone starts it.
function ReplaceSection({resource, canManage, onReplace}: {resource: Json; canManage: boolean; onReplace: (started: Started) => void}) {
  const [open, setOpen] = useState(false);
  return <section aria-label={t('Replace this device')}><h2>{t('Replace this device')}</h2><p>{t('Pair the new device first. It takes over this device’s name, groups, links and scenes.')}</p>
    {open ? <Suspense fallback={<p role="status">{t('Loading view…')}</p>}><DeviceReplace resource={resource} removed={false} canManage={canManage} onStarted={started => { setOpen(false); onReplace(started); }} onCancel={() => setOpen(false)}/></Suspense>
      : <button disabled={!canManage} onClick={() => setOpen(true)}>{t('Replace with a new device')}</button>}</section>;
}

// Reconciliation: the device's groups, bindings and stored scenes against the records.
function RecordsCheck({resource, canManage, act}: {resource: Json; canManage: boolean; act: Act}) {
  return <section aria-label={t('Groups, bindings and scenes on the device')}><h2>{t('Groups, bindings and scenes on the device')}</h2>
    <p>{t('zeesm checks them by itself when the device joins again or a check finds something missing, and puts back what the device lost.')}</p>
    <button disabled={!canManage} onClick={() => act({kind: 'resource', id: resource.id}, 'device.reconcile', {})}>{t('Check now')}</button></section>;
}

const viewLabel = (view: DeviceView) => ({overview: t('Overview'), settings: t('Settings'), maintenance: t('Maintenance'), advanced: t('Advanced'), support: t('Device support')})[view];
/** The page's views, switched like a section's views; each has its own address. A view listed in
 *  `unavailable` is shown but cannot be opened, with the reason as its description. */
function DeviceViews({name, views, view, unavailable, onView}: {name: string; views: DeviceView[]; view: DeviceView; unavailable: Partial<Record<DeviceView, string>>; onView: (view: DeviceView) => void}) {
  return <div class="section-view-groups device-views" role="group" aria-label={t('Views of {device}', {device: name})}><div class="view-switch section-views">{views.map(key => <button key={key} type="button" aria-current={view === key ? 'page' : undefined} class={view === key ? 'active' : ''} disabled={key in unavailable} title={unavailable[key] || undefined} onClick={() => onView(key)}>{viewLabel(key)}</button>)}</div></div>;
}

// Capabilities with readings or controls for everyday use. Generic cluster access is under
// Advanced and button actions under Recent device events.
const everyday = (capability: Json) => !capability.id.startsWith('zeesm.zcl.') && capability.id !== 'zeesm.button';
const hasValues = (component: Json) => component.capabilities.some((capability: Json) => everyday(capability) && (Object.keys(capability.properties || {}).length > 0 || Object.keys(capability.commands || {}).length > 0));
const capabilityTitle = (id: string): string | undefined => ({'zeesm.switch': t('Switch'), 'zeesm.level': t('Brightness'), 'zeesm.color_xy': t('XY color'), 'zeesm.color_hs': t('Hue and saturation'), 'zeesm.color_temperature': t('Color temperature'), 'zeesm.color_mode': t('Active color mode'), 'zeesm.temperature': t('Temperature'), 'zeesm.humidity': t('Humidity'), 'zeesm.battery': t('Battery'), 'zeesm.illuminance': t('Illuminance'), 'zeesm.occupancy': t('Occupancy'), 'zeesm.power': t('Power')} as Record<string, string>)[id.replace(/@\d+$/, '')];
/** The light's color picker sits in the first color component of its endpoint, as ColorControls places it. */
function hostsPicker(component: Json, resource: Json) {
  const colorful = (c: Json) => c.capabilities.some((capability: Json) => colorDefinitions[capability.id]);
  return resource.components.filter((c: Json) => c.endpoint === component.endpoint).find(colorful)?.id === component.id;
}
/** A component in words: the light, the capability it carries, that capability's own label or its
 *  first reading. Its key stays under Advanced. */
function partTitle(component: Json, resource: Json): string {
  if (hostsPicker(component, resource)) return t('Light color');
  const capabilities: Json[] = component.capabilities.filter(everyday);
  for (const capability of capabilities) { const title = capabilityTitle(capability.id); if (title) return title; }
  const labelled = capabilities.find(capability => capability.label);
  if (labelled) return labelled.label;
  const reading = capabilities.flatMap(capability => Object.entries(capability.properties || {}) as [string, Json][])[0];
  if (reading) return labels()[reading[0]] || reading[1].label || reading[0].replaceAll('_', ' ');
  return capabilities.flatMap(capability => Object.values(capability.commands || {}) as Json[])[0].summary;
}
/** Components with everyday values and their titles; components sharing a title are numbered in device order. */
function overviewParts(resource: Json): {component: Json; title: string}[] {
  const parts: {component: Json; title: string}[] = resource.components.filter(hasValues).map((component: Json) => ({component, title: partTitle(component, resource)}));
  return parts.map(part => {
    const same = parts.filter(other => other.title === part.title);
    return same.length > 1 ? {...part, title: t('{part} {number}', {part: part.title, number: same.indexOf(part) + 1})} : part;
  });
}
// Brightness, the color picker and device commands take the full width; readings and on/off sit side by side.
const wide = (component: Json, resource: Json) => hostsPicker(component, resource) || component.capabilities.some((capability: Json) => capability.id === 'zeesm.level' || (everyday(capability) && capability.id !== 'zeesm.switch' && !capability.id.startsWith('zeesm.color') && Object.keys(capability.commands || {}).length > 0));

function RecentEvents({resource, events, eventGap}: {resource: Json; events: Json[]; eventGap: boolean}) {
  return <section aria-label={t('Recent device events')}><h2>{t('Recent device events')}</h2><p>{t('Live events received while this device is in view. Up to 100 events are kept in this browser view; older events are discarded.')}</p>{eventGap && <p role="status">{t('The connection was interrupted. Events during the interruption may be missing.')}</p>}<ol>{events.filter(event => event.data.resource_id === resource.id).slice().reverse().map(event => <li key={`${event.cursor.epoch}:${event.cursor.seq}`} data-event-id={`${event.cursor.epoch}:${event.cursor.seq}`}><time dateTime={event.observed_at}>{formatDate(event.observed_at, 'time')}</time> — {event.data.event === 'gap' ? t('Events may be missing: {reason}', {reason: event.data.parameters.reason}) :event.data.parameters.action}<pre>{JSON.stringify(event.data.parameters, null, 2)}</pre></li>)}</ol></section>;
}
/** Everyday information: notices, readings and controls in words, signal and recent actions. */
function Overview({resource, observations, events, eventGap, act, onView}: {resource: Json; observations: Json; events: Json[]; eventGap: boolean; act: Act; onView: (view: DeviceView) => void}) {
  const status = resource.interview || 'complete', parts = overviewParts(resource);
  return <>
    <DeviceLeft resource={resource}/>
    {interviewNotice(status) && <p class="interview-notice" role="note"><span class="badge warning">{status === 'failed' ? t('Interview failed') : t('Interview incomplete')}</span> {interviewNotice(status)} <button class="link" onClick={() => onView('maintenance')}>{t('Open Maintenance')}</button></p>}
    {parts.length > 0 && <div class="device-parts">{parts.map(({component, title}) => <section key={component.id} class={wide(component, resource) ? 'device-part wide' : 'device-part'}><h2>{title}</h2><DeviceValues component={component} title={title} resource={resource} observations={observations} act={act}/></section>)}</div>}
    {parts.length > 0 && <div class="actions device-refresh"><button disabled={resource.availability === 'unavailable' || Boolean(resource.left_at)} onClick={() => void act({kind: 'resource', id: resource.id}, 'device.refresh', {})}>{t('Refresh values')}</button><small class="hint">{t('Reads every value from the device now, as after a power cut. Nothing is read by itself.')}</small></div>}
    <DeviceSignal key={resource.id} resource={resource} act={act}/>
    {resource.components.some((component: Json) => component.capabilities.some((cap: Json) => cap.id === 'zeesm.button')) && <RecentEvents resource={resource} events={events} eventGap={eventGap}/>}
  </>;
}
function Identifiers({resource}: {resource: Json}) {
  return <section aria-label={t('Identifiers')}><h2>{t('Identifiers')}</h2><dl><dt>{t('Resource ID')}</dt><dd>{resource.id}</dd><dt>{t('IEEE address')}</dt><dd>{resource.external_ids.ieee}</dd><dt>{t('Profile')}</dt><dd>{resource.profile_id}</dd><dt>{t('Availability')}</dt><dd>{resource.availability}</dd></dl></section>;
}
/** Every component by its key with its capabilities and, while the network is loaded, its raw observed values. */
function DeviceParts({resource, live}: {resource: Json; live?: {observations: Json; act: Act}}) {
  return <section class="device-raw" aria-label={t('Device parts')}><h2>{t('Device parts')}</h2>{resource.components.map((component: Json) => <section key={component.id} aria-label={component.key}><h3>{component.key}</h3><p class="muted">{component.capabilities.map((cap: Json) => cap.id.replace(/^zeesm\./, '').replace(/@\d+$/, '')).join(' · ')}</p>
    {live && component.capabilities.some((cap: Json) => Object.keys(cap.properties || {}).length > 0) && <><button onClick={() => live.act({kind: 'component', id: component.id}, 'device.read', {})}>{t('Read current state')}</button><pre>{JSON.stringify(Object.fromEntries(Object.entries(live.observations).filter(([path]) => path.startsWith(`${component.id}/`))), null, 2)}</pre></>}</section>)}</section>;
}

export default function DeviceDetails({resource, stored, loadNetwork, observations, events, eventGap, scopes, view, onView, act, back, onReplace}: {stored?: Json; loadNetwork?: () => void; resource: Json; observations: Json; events: Json[]; eventGap: boolean; scopes: string[]; view: DeviceView; onView: (view: DeviceView) => void; act: Act; back: () => void; onReplace: (started: Started) => void}) {
  const canManage = scopes.includes('network.manage');
  // A device of a network saved on disk shows its stored record only: live values, signal and
  // maintenance tools would need the gateway to load the network, which happens only when asked for.
  const views: DeviceView[] = stored ? ['overview', 'settings', 'advanced'] : ['overview', 'settings', 'maintenance', 'advanced', 'support'];
  // Device support is for devices the gateway does not support yet; a supported device shows it
  // unavailable, with the reason. It stays unavailable until the device index has been checked.
  const supportBlock = useSupportBlock(stored ? undefined : resource);
  const unavailable: Partial<Record<DeviceView, string>> = supportBlock === null ? {} : {support: supportBlock ?? ''};
  // An address naming a view this device does not have, or cannot open, shows its Overview.
  const pending = view === 'support' && views.includes(view) && supportBlock === undefined;
  const shown = pending || (views.includes(view) && !(view in unavailable)) ? view : 'overview', identity = [resource.manufacturer, resource.model].filter(Boolean).join(' · ');
  return <section class="panel device-page">
    <div class="device-page-heading"><button onClick={back}>{t('← All devices')}</button>{identity && <p>{identity}</p>}<span class={`badge ${resource.availability === 'online' ? 'success' : ''}`}>{statusLabel(resource.availability)}</span></div>
    <DeviceViews name={resource.name} views={views} view={shown} unavailable={unavailable} onView={onView}/>
    {shown === 'overview' && (stored ? <><DeviceLeft resource={resource}/><section class="stored-device" aria-label={t('Network stopped')}><p>{t('{network} is stopped and kept on disk. This page shows the device as stored; live values, signal and device tools need the network loaded. Changing a setting loads it too.', {network: stored.name})}</p>
      {scopes.includes('network.manage') && <button onClick={loadNetwork}>{t('Load network for live values and tools')}</button>}</section></>
      : <Overview resource={resource} observations={observations} events={events} eventGap={eventGap} act={act} onView={onView}/>)}
    {shown === 'settings' && <><DeviceSettings resource={{id: resource.id, revision: resource.revision, name: resource.name, ha_exposure: resource.ha_exposure}} act={act}/>
      {!stored && <><DeviceAvailability resource={resource} canManage={canManage} canConfigure={scopes.includes('configuration.manage')} act={act}/><DeviceReporting resource={resource.id} revision={resource.revision} status={resource.interview || 'complete'} api={api}/><Suspense fallback={null}><DirectControl key={resource.id} resourceId={resource.id} canManage={canManage}/></Suspense></>}</>}
    {shown === 'maintenance' && <><Interview canManage={canManage} resource={resource.id} revision={resource.revision} status={resource.interview || 'complete'} api={api} act={act}/>
      <FirmwareUpdate resource={resource.id} revision={resource.revision} canManage={canManage}/>
      <RecordsCheck resource={resource} canManage={canManage} act={act}/>
      <ReplaceSection key={resource.id} resource={resource} canManage={canManage} onReplace={onReplace}/>
      <DeviceLifecycle key={resource.id} id={resource.id} name={resource.name} revision={resource.revision} api={api} canManage={canManage}/></>}
    {shown === 'advanced' && <><Identifiers resource={resource}/><KnownDevice model={resource.model || ''} manufacturer={resource.manufacturer || ''}/>
      <DeviceParts resource={resource} live={stored ? undefined : {observations, act}}/>
      {!stored && <AdvancedConsole key={resource.id} resource={resource} observations={observations}/>}</>}
    {shown === 'support' && (pending ? <p role="status">{t('Loading view…')}</p> : <SupportView key={resource.id} resource={resource} scopes={scopes}/>)}
  </section>;
}
