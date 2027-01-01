import {useEffect, useMemo, useState} from 'preact/hooks';
import type {Api, Json} from './api';
import {formatDate, formatNumber, t, tn} from './i18n';
import {NetworkSwitch} from './DeviceNetworks';

// Battery planner. The gateway estimates each battery from that device's own daily
// readings and lists the soonest replacement first. The view reads it when opened and
// on Refresh; nothing polls in the background.
const PAGE = 250, MAX_ITEMS = 1000;
/** Matches the gateway's estimate rule: 7 daily readings spanning 14 days, with a measurable fall. */
const MIN_SAMPLES = 7;
type Order = 'soonest' | 'level' | 'name' | 'network';
/** Timeline stops: show batteries due within this many days; the last stop shows every device. */
const HORIZONS = [14, 30, 91, 182, 365, null] as const;
const horizonLabel = (days: number | null) => days === null ? t('Any time') : days === 14 ? t('2 weeks') : days === 30 ? t('1 month') : days === 91 ? t('3 months') : days === 182 ? t('6 months') : t('1 year');
/** Due within `days`: an estimate that runs out by then, or a battery already due. */
const dueWithin = (item: Json, days: number) => item.status === 'replace_soon' || item.status === 'estimate' && item.days_left != null && item.days_left <= days;

/** Why a battery has no estimate yet, in plain words. */
export function historyNote(item: Json): string {
  if (item.status !== 'not_enough_history') return '';
  const samples = Number(item.samples ?? 0);
  return samples < MIN_SAMPLES
    ? tn(samples, '{count} daily reading so far; an estimate needs at least {needed} over two weeks.', '{count} daily readings so far; an estimate needs at least {needed} over two weeks.', {needed: MIN_SAMPLES})
    : t('The level has not dropped measurably yet, or the readings span less than two weeks. The estimate appears once it falls.');
}

/** Plain wording for how soon a battery needs replacing. */
export function remaining(item: Json): string {
  const days: number | null = item.days_left;
  if (item.status === 'replace_soon') return t('Replace soon ({percent}%)', {percent: Math.round(item.battery)});
  if (item.status === 'not_enough_history') return t('Not enough history yet');
  if (item.status !== 'estimate' || days == null) return t('No battery reading yet');
  if (days === 0) return t('Replace now');
  if (days < 14) return tn(days, 'About {count} day left', 'About {count} days left');
  if (days < 60) return tn(Math.round(days / 7), 'About {count} week left', 'About {count} weeks left');
  if (days < 730) return tn(Math.round(days / 30.44), 'About {count} month left', 'About {count} months left');
  return tn(Math.round(days / 365.25), 'About {count} year left', 'About {count} years left');
}

export default function Batteries({api, networks = [], network = '', onNetwork, onOpen}: {api: Api; networks?: Json[]; network?: string; onNetwork?: (network: string) => void; onOpen: (id: string) => void}) {
  const [items, setItems] = useState<Json[] | null>(null), [error, setError] = useState(''), [busy, setBusy] = useState(false);
  const [order, setOrder] = useState<Order>('soonest'), [horizon, setHorizon] = useState(HORIZONS.length - 1);
  const within = HORIZONS[horizon];
  const networkName = useMemo(() => new Map(networks.map(network => [network.id as string, String(network.name)])), [networks]);
  // One network's batteries, or all; the choice is shared with the device list.
  const inNetwork = useMemo(() => items && (network ? items.filter(item => item.network_id === network) : items), [items, network]);
  const shown = useMemo(() => inNetwork && (within === null ? inNetwork : inNetwork.filter(item => dueWithin(item, within))), [inNetwork, within]);
  const unestimated = inNetwork && within !== null ? inNetwork.filter(item => !['replace_soon', 'estimate'].includes(item.status)).length : 0;
  const counts = useMemo(() => {
    const counts = new Map<string, number>();
    for (const item of items ?? []) counts.set(item.network_id, (counts.get(item.network_id) ?? 0) + 1);
    return counts;
  }, [items]);
  // The gateway lists the soonest replacement first; the other orders are applied here.
  const sorted = useMemo(() => {
    const items = shown;
    if (!items || order === 'soonest') return items;
    const level = (item: Json) => item.battery ?? Infinity, name = (item: Json) => String(item.name);
    const compare: Record<Exclude<Order, 'soonest'>, (a: Json, b: Json) => number> = {
      level: (a, b) => level(a) - level(b) || name(a).localeCompare(name(b)),
      name: (a, b) => name(a).localeCompare(name(b)),
      network: (a, b) => (networkName.get(a.network_id) ?? '').localeCompare(networkName.get(b.network_id) ?? '') || name(a).localeCompare(name(b)),
    };
    return [...items].sort(compare[order]);
  }, [shown, order, networkName]);
  async function load() {
    setBusy(true); setError('');
    try {
      // Read every page of one estimate before its snapshot expires.
      const all: Json[] = [];
      let cursor: string | null = null;
      do {
        const page: Json = await api(`batteries?limit=${PAGE}${cursor ? `&cursor=${encodeURIComponent(cursor)}` : ''}`);
        all.push(...page.items);
        cursor = page.next_cursor;
      } while (cursor && all.length < MAX_ITEMS);
      setItems(all);
    } catch (cause) { setError((cause as Error).message); }
    finally { setBusy(false); }
  }
  useEffect(() => { void load(); }, []);
  return <section class="panel batteries" aria-label={t('Batteries')}>
    <h2>{t('Batteries')}</h2>
    <p>{t('Estimates use the battery readings each device sends on its own, at most one a day. An estimate needs about two weeks of readings and starts again when a battery is replaced.')}</p>
    <details class="battery-help"><summary>{t('How estimates work')}</summary><ul>
      <li><strong>{t('About … left')}</strong>: {t('a rough time until the battery reaches 10%, from the trend of its own daily readings since the battery was last changed. A slow device at 20% may last a year, a fast one only weeks.')}</li>
      <li><strong>{t('Replace soon')}</strong>: {t('the battery is at 10% or less, or at 20% or less with no trend yet to estimate from.')}</li>
      <li><strong>{t('Not enough history yet')}</strong>: {t('an estimate needs at least 7 daily readings over two weeks, and the level must have dropped. A new battery that stays at 100% has no estimate yet; this is normal.')}</li>
      <li><strong>{t('No battery reading yet')}</strong>: {t('the device has not reported its battery level since it joined.')}</li>
    </ul><p>{t('zeesm keeps the first battery reading each device sends per day and never asks devices for one. A rise of 20 points or more counts as a new battery and starts the history again.')}</p></details>
    {onNetwork && <NetworkSwitch networks={networks} counts={counts} total={items?.length ?? 0} value={network} onChange={onNetwork} label={t('Show batteries of')}/>}
    <div class="battery-horizon"><label for="battery-horizon">{t('Replace within')} <strong>{horizonLabel(within)}</strong></label>
      <input id="battery-horizon" type="range" min={0} max={HORIZONS.length - 1} step={1} value={horizon} aria-valuetext={horizonLabel(within)} onInput={event => setHorizon(Number(event.currentTarget.value))}/>
      <div class="battery-horizon-stops" aria-hidden="true">{HORIZONS.map((days, index) => <button type="button" tabIndex={-1} key={index} class={index === horizon ? 'active' : ''} onClick={() => setHorizon(index)}>{horizonLabel(days)}</button>)}</div>
      {unestimated > 0 && <small>{tn(unestimated, '{count} device without an estimate is not shown.', '{count} devices without an estimate are not shown.')}</small>}
    </div>
    <div class="toolbar"><span role="status">{shown ? tn(shown.length, '{count} battery-powered device', '{count} battery-powered devices') : busy ? t('Loading battery estimates…') : ''}</span>
      <div class="actions"><label class="battery-order">{t('Sort by')} <select value={order} onChange={event => setOrder(event.currentTarget.value as Order)}>
        <option value="soonest">{t('Soonest replacement')}</option><option value="level">{t('Lowest battery')}</option><option value="name">{t('Device name')}</option>{networks.length > 1 && <option value="network">{t('Network')}</option>}
      </select></label><button disabled={busy} onClick={() => void load()}>{t('Refresh')}</button></div></div>
    {error && <p class="error" role="alert">{error}</p>}
    {shown && !shown.length && <p class="empty">{within !== null && inNetwork?.length ? t('No battery needs replacing within {time}.', {time: horizonLabel(within)}) : items?.length ? t('No battery-powered devices on this network.') : t('No battery-powered devices yet.')}</p>}
    {sorted && sorted.length > 0 && <ul role="list" class="battery-list">{sorted.map(item => <li key={item.resource_id} class={`battery-item ${item.status}`}>
      <div class="battery-device">
        <button class="device-name" onClick={() => onOpen(item.resource_id)}>{item.name}</button>
        <small>{[networks.length > 1 && networkName.get(item.network_id), item.reported_at ? t('Last report {time}', {time: formatDate(item.reported_at)}) : t('No report yet')].filter(Boolean).join(' · ')}</small>
      </div>
      <div class="battery-state">
        <strong>{remaining(item)}</strong>
        {historyNote(item) && <small class="battery-note">{historyNote(item)}</small>}
        {item.battery != null && item.status !== 'replace_soon' && <span>{t('{value}%', {value: Math.round(item.battery)})}</span>}
      </div>
    </li>)}</ul>}
  </section>;
}
