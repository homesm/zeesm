import type {Json} from './api';

// What a compact device card or list row shows: the switches, one main reading, the
// battery and when the device last reported. Everything else stays on the device page.
export const switches = (resource: Json): Json[] => resource.components.filter((c: Json) => c.capabilities.some((cap: Json) => cap.id === 'zeesm.switch'));

// Readings people look for first, in order. Settings (writable properties), generic
// cluster attributes and health values never become the main reading.
const preferred = ['temperature', 'occupancy', 'contact', 'water_leak', 'smoke', 'alarm', 'humidity', 'illuminance', 'co2', 'pressure', 'power', 'position', 'lock_state', 'local_temperature', 'level'];
const health = new Set(['battery', 'voltage', 'battery_voltage', 'device_temperature', 'power_outage_count', 'linkquality', 'rssi', 'on']);
export type Reading = {component: Json; property: string; schema: Json};

function readable(resource: Json): Reading[] {
  const found: Reading[] = [];
  for (const component of resource.components)
    for (const capability of component.capabilities) {
      if (capability.id.startsWith('zeesm.zcl.')) continue;
      for (const [property, schema] of Object.entries(capability.properties || {}) as [string, Json][])
        if (!String(schema.access || 'read').includes('write')) found.push({component, property, schema});
    }
  return found;
}
export function mainReading(resource: Json): Reading | undefined {
  const candidates = readable(resource).filter(item => !health.has(item.property));
  for (const property of preferred) { const match = candidates.find(item => item.property === property); if (match) return match; }
  return candidates[0];
}
export const batteryReading = (resource: Json): Reading | undefined => readable(resource).find(item => item.property === 'battery');

/** Latest time any reading of this device was observed, from the readings loaded in this view. */
export function lastReport(resource: Json, observations: Json): string | null {
  let latest: string | null = null;
  for (const component of resource.components) {
    const prefix = `${component.id}/`;
    for (const key in observations)
      if (key.startsWith(prefix)) { const at = observations[key]?.observed_at; if (at && (!latest || at > latest)) latest = at; }
  }
  return latest;
}

/** Up to `limit` readings for an overview, one per property, in the order people look for them:
 * a temperature and humidity sensor shows both even when they are separate components. */
export function mainReadings(resource: Json, limit = 3): Reading[] {
  const candidates = readable(resource).filter(item => !health.has(item.property));
  const ordered = [...preferred.flatMap(property => candidates.filter(item => item.property === property)), ...candidates.filter(item => !preferred.includes(item.property))];
  const seen = new Set<string>();
  return ordered.filter(item => !seen.has(item.property) && seen.add(item.property)).slice(0, limit);
}

/** Components that report actions rather than readings: buttons, remotes, event sensors, locks. */
export const eventComponents = (resource: Json): Json[] => resource.components.filter((c: Json) => c.capabilities.some((cap: Json) => !cap.id.startsWith('zeesm.zcl.') && Object.keys(cap.events || {}).some(event => event !== 'gap')));

/** The most recent action of any of the device's event components in this view. */
export function latestAction(resource: Json, actions: Json): Json | null {
  let latest: Json | null = null;
  for (const component of eventComponents(resource)) {
    const action = actions[component.id];
    if (action && (!latest || action.observed_at > latest.observed_at)) latest = action;
  }
  return latest;
}
