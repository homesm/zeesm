import type {Json} from './api';

// The Traffic view's one-hour trend, kept in this page only: each read of a network's traffic
// record is a sample of its cumulative counters, and the difference to the previous sample
// counts in the minute it was read. The gateway keeps no history for it. A gap in reading (a
// hidden page, another view) or a new counting window starts again from the next sample; the
// minutes in between show as not collected. At most MINUTES minutes stay, for the network
// totals and for the devices the record lists.
export const SAMPLE_MS = 30000, MINUTES = 60;
const GAP_MS = 2.5 * SAMPLE_MS, MINUTE_MS = 60000;
type Counts = {messages: number; failures: number};
// `complete`: the record listed every device it counted, so an unlisted one had no messages.
type Sample = Counts & {at: number; since: string; complete: boolean; devices: Map<string, Counts>};
type Store = {last: Sample | null; minutes: Map<number, Counts>; devices: Map<string, Map<number, number>>};
export type Slot = {minute: number; messages: number | null; failures: number | null};
export type Trend = {slots: Slot[]; devices: Map<string, (number | null)[]>; collected: number};
const stores = new Map<string, Store>();

const failed = (failures: Json | undefined) => Object.values(failures || {}).reduce((sum: number, count) => sum + (Number(count) || 0), 0);
const minuteOf = (at: number) => Math.floor(at / MINUTE_MS);

/** Takes one read of the network's traffic record as a sample; a record with counting off
 * forgets the network's trend. */
export function sample(network: string, record: Json, now = Date.now()) {
  if (!record.enabled) { stores.delete(network); return; }
  const store = stores.get(network) ?? {last: null, minutes: new Map(), devices: new Map()};
  stores.set(network, store);
  const next: Sample = {at: now, since: record.since, complete: record.devices_total === record.devices.length, messages: Number(record.totals?.messages) || 0, failures: failed(record.totals?.failures),
    devices: new Map((record.devices as Json[]).map(d => [d.id as string, {messages: Number(d.messages) || 0, failures: failed(d.failures)}]))};
  const last = store.last, minute = minuteOf(now);
  if (last && last.since === next.since && now > last.at && now - last.at <= GAP_MS && next.messages >= last.messages && next.failures >= last.failures) {
    // Every minute the interval touched was collected; its counts land in the minute of the read.
    for (let m = minuteOf(last.at); m <= minute; m++) if (!store.minutes.has(m)) store.minutes.set(m, {messages: 0, failures: 0});
    const slot = store.minutes.get(minute)!;
    slot.messages += next.messages - last.messages;
    slot.failures += next.failures - last.failures;
    for (const [id, counts] of next.devices) {
      const before = last.devices.get(id) ?? (last.complete ? {messages: 0, failures: 0} : undefined);
      if (!before || counts.messages < before.messages) continue;
      const series = store.devices.get(id) ?? new Map<number, number>();
      store.devices.set(id, series);
      for (let m = minuteOf(last.at); m <= minute; m++) if (!series.has(m)) series.set(m, 0);
      series.set(minute, series.get(minute)! + counts.messages - before.messages);
    }
  }
  store.last = next;
  // Only the last hour stays, and only for devices the record still lists.
  for (const m of store.minutes.keys()) if (m <= minute - MINUTES) store.minutes.delete(m);
  for (const [id, series] of store.devices) {
    if (!next.devices.has(id)) { store.devices.delete(id); continue; }
    for (const m of series.keys()) if (m <= minute - MINUTES) series.delete(m);
  }
}

/** The last hour of the network's trend, oldest minute first; null where nothing was collected. */
export function trend(network: string, now = Date.now()): Trend {
  const store = stores.get(network), current = minuteOf(now);
  const minutes = Array.from({length: MINUTES}, (_, i) => current - MINUTES + 1 + i);
  const slots = minutes.map(minute => {
    const counts = store?.minutes.get(minute);
    return {minute, messages: counts ? counts.messages : null, failures: counts ? counts.failures : null};
  });
  const devices = new Map<string, (number | null)[]>();
  for (const [id, series] of store?.devices ?? []) devices.set(id, minutes.map(minute => series.get(minute) ?? null));
  return {slots, devices, collected: slots.filter(slot => slot.messages !== null).length};
}
