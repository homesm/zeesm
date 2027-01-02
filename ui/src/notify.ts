import {commandedHere, submittedHere, type Json} from './api';
import {labels, readingText} from './DeviceValues';
import {t} from './i18n';
import {networkStateLabel, statusLabel} from './labels';
import type {Category, NotificationSettings} from './appSettings';

/** One notification: what happened, to which device or network, and how much it matters. */
export type Note = {id: string; at: string; category: Category; level: 'important' | 'normal'; resource?: string; title: string; text: string; danger: boolean};
type Context = {owners: Map<string, Json>; networks: Map<string, Json>; networkStates: Map<string, string>; values: Map<string, string>};
/** Readings whose last value the page remembers, so a report that repeats a value is not news. */
export const VALUES = 8192;

// Contact, occupancy and alarm-like properties: something opened, moved or raised an alarm.
const ALERTS = new Set(['contact', 'open', 'occupancy', 'presence', 'vibration', 'alarm', 'smoke', 'water_leak', 'tamper', 'lock_state']);
// Light colour and brightness follow a switch change or a person at a control: not news.
const QUIET = new Set(['level', 'color_x', 'color_y', 'hue', 'saturation', 'color_mode', 'color_temperature_mired']);
// A device's change within this time of a command sent from this page is the person's own doing.
const OWN_MS = 15000;
// Commands a person or an automation gives a device; setup and maintenance work is left out.
const CONTROL = /^(switch|level|color|cover|lock)\.|^(scene\.recall|device\.identify|zcl\.write|tuya\.set|vendor\.set)$/;
const FAILED = new Set(['failed', 'unknown', 'expired']);
const TROUBLE = new Set(['failed', 'degraded', 'disconnected', 'recovering']);

function schemaOf(component: Json | undefined, property: string): Json {
  for (const capability of component?.capabilities || []) if (capability.properties?.[property]) return capability.properties[property];
  return {};
}
function level(settings: NotificationSettings, category: Category, owner: Json | undefined): Note['level'] | null {
  if (owner && settings.never.includes(owner.id)) return null;
  if (owner && settings.networks.length && !settings.networks.includes(owner.network_id)) return null;
  if (owner && settings.always.includes(owner.id)) return 'important';
  const chosen = settings.categories[category];
  return chosen === 'off' ? null : chosen;
}

/** The notifications one change of the live feed makes: at most one per device and category. */
export function classify(change: Json, context: Context, settings: NotificationSettings): Note[] {
  const data = change.data || {}, at = change.observed_at || new Date().toISOString();
  const id = (suffix: string) => `${change.cursor?.epoch ?? ''}:${change.cursor?.seq ?? ''}:${suffix}`;
  if (change.kind === 'state') {
    const found = new Map<string, {owner: Json; category: Category; texts: string[]}>();
    for (const item of data.changes || []) {
      const observation = item.observation;
      if (observation?.quality !== 'known' || observation.stale || observation.value === null) continue;
      // Devices repeat their values in periodic reports. Only a value that differs from the last
      // one this page saw is news; the first report of a reading after the page opened only
      // records its value.
      const value = JSON.stringify(observation.value), before = context.values.get(item.path);
      context.values.delete(item.path); context.values.set(item.path, value);
      if (context.values.size > VALUES) context.values.delete(context.values.keys().next().value!);
      if (before === undefined || before === value) continue;
      const [componentId, property] = String(item.path).split('/');
      const owner = context.owners.get(componentId);
      if (!owner || QUIET.has(property) || commandedHere(componentId, OWN_MS) || commandedHere(owner.id, OWN_MS)) continue;
      const component = owner.components.find((c: Json) => c.id === componentId);
      const schema = schemaOf(component, property);
      const category: Category = property === 'on' || property === 'position' ? 'switches' : ALERTS.has(property) ? 'doors_motion' : 'sensors';
      const text = property === 'on' && typeof observation.value === 'boolean' ? (observation.value ? t('Switched on') : t('Switched off'))
        : `${labels()[property] || schema.label || property.replaceAll('_', ' ')}: ${readingText(property, schema, observation)}`;
      const key = `${owner.id}/${category}`, entry = found.get(key) ?? {owner, category, texts: []};
      entry.texts.push(text); found.set(key, entry);
    }
    return [...found.values()].flatMap(({owner, category, texts}) => {
      const chosen = level(settings, category, owner);
      return chosen ? [{id: id(`${owner.id}/${category}`), at, category, level: chosen, resource: owner.id, title: owner.name, text: texts.join(' · '), danger: false}] : [];
    });
  }
  if (change.kind === 'event') {
    if (data.event === 'gap') return [];
    const owner = context.owners.get(data.resource_id ?? change.target?.id);
    const lock = data.capability === 'zeesm.lock', category: Category = lock ? 'doors_motion' : 'buttons';
    const chosen = level(settings, category, owner);
    if (!chosen || !owner) return [];
    const action = String(data.parameters?.action ?? data.event).replaceAll('_', ' ');
    return [{id: id('event'), at, category, level: chosen, resource: owner.id, title: owner.name, text: lock ? t('Lock: {action}', {action}) : t('Button: {action}', {action}), danger: false}];
  }
  if (change.kind === 'operation') {
    if (!FAILED.has(data.status) || !CONTROL.test(String(data.action)) || submittedHere(data.request_id)) return [];
    const target = data.target ?? {};
    const owner = target.kind === 'resource' ? context.owners.get(target.id) : target.kind === 'component' ? context.owners.get(target.id) : undefined;
    const chosen = level(settings, 'command_failures', owner);
    if (!chosen) return [];
    const said = data.status === 'unknown' ? t('Sent, but the device did not confirm it') : t('Command {status}', {status: statusLabel(data.status)});
    return [{id: id('operation'), at, category: 'command_failures', level: chosen, resource: owner?.id, title: owner?.name ?? t('A command'), text: data.error?.message ? `${said}: ${data.error.message}` : said, danger: true}];
  }
  if (change.kind === 'network') {
    const before = context.networkStates.get(data.id);
    context.networkStates.set(data.id, data.state);
    if (before === undefined || before === data.state) return [];
    if (settings.networks.length && !settings.networks.includes(data.id)) return [];
    const chosen = level(settings, 'network', undefined);
    if (!chosen) return [];
    return [{id: id('network'), at, category: 'network', level: chosen, title: data.name ?? context.networks.get(data.id)?.name ?? t('Network'), text: networkStateLabel(data.state), danger: TROUBLE.has(data.state)}];
  }
  return [];
}
