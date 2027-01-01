import {useEffect, useMemo, useState} from 'preact/hooks';
import {api, type Json} from './api';
import {t} from './i18n';

type Candidate = {id: string; name: string; router: boolean};

/** Mains-powered devices of this network that may let a new device join: the network map's
 * end devices and battery devices cannot, and devices the map saw as routers come first. */
export function candidates(records: Json[]): Candidate[] {
  const roles = new Map<string, number>();
  for (const record of records) if (record.kind === 'neighbors') for (const n of record.observation.neighbors) {
    const ieee = String(n.ieee).toLowerCase();
    if (!roles.has(ieee)) roles.set(ieee, n.device_type);
  }
  return records
    .filter(r => r.kind === 'node' && !r.battery_powered && roles.get(String(r.ieee).toLowerCase()) !== 2)
    .map(r => ({id: String(r.resource_id), name: String(r.name), router: roles.get(String(r.ieee).toLowerCase()) === 1}))
    .sort((a, b) => Number(b.router) - Number(a.router) || a.name.localeCompare(b.name));
}

export default function PairThrough({network, act, close}: {network: Json; act: (target: Json, action: string, args: Json) => Promise<boolean>; close: () => void}) {
  const [records, setRecords] = useState<Json[] | null>(null), [error, setError] = useState(''), [chosen, setChosen] = useState(''), [busy, setBusy] = useState(false);
  useEffect(() => {
    const controller = new AbortController();
    (async () => {
      let cursor: string | null = null;
      const items: Json[] = [];
      do {
        const page: Json = await api(`networks/${network.id}/topology?limit=250${cursor ? `&cursor=${encodeURIComponent(cursor)}` : ''}`, {signal: controller.signal});
        items.push(...page.items);
        if (items.length > 5097) throw Error(t('Map exceeds the browser observation limit.'));
        cursor = page.next_cursor;
      } while (cursor);
      setRecords(items);
    })().catch(e => { if (!controller.signal.aborted) setError((e as Error).message); });
    return () => controller.abort();
  }, [network.id]);
  const list = useMemo(() => records ? candidates(records) : [], [records]);
  const selected = list.find(c => c.id === chosen) || list[0];
  async function open() {
    if (!selected) return;
    setBusy(true);
    const accepted = await act({kind: 'network', id: network.id}, 'network.permit_join', {seconds: 60, via: selected.id});
    setBusy(false);
    if (accepted) close();
  }
  return <section class="management-form" aria-label={t('Pair through a specific device')}>
    <h3>{t('Pair through a specific device')}</h3>
    <p>{t('New devices join through the nearest powered device, such as a plug or a light. Choose one close to where the new device is.')}</p>
    {error && <p role="alert">{error}</p>}
    {!records && !error && <p role="status">{t('Loading devices.')}</p>}
    {records && !list.length && <p>{t('This network has no mains-powered device to pair through yet. Open pairing on the whole network instead.')}</p>}
    {list.length > 0 && <label>{t('Device to pair through')}<select value={selected?.id} onChange={e => setChosen(e.currentTarget.value)}>
      {list.map(c => <option key={c.id} value={c.id}>{c.router ? t('{name} (router in the last network map)', {name: c.name}) : c.name}</option>)}
    </select></label>}
    <div class="actions">
      <button class="primary" disabled={!selected || busy} onClick={() => void open()}>{t('Open pairing through this device for 60 seconds')}</button>
      <button disabled={busy} onClick={close}>{t('Cancel')}</button>
    </div>
  </section>;
}
