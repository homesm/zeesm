import {createPortal} from 'preact/compat';
import {useEffect, useMemo, useRef, useState} from 'preact/hooks';
import {api, type Json} from './api';
import {formatRelative, t, tn} from './i18n';
import {classify, type Note} from './notify';
import {useSettings} from './appSettings';

// Live notifications from the gateway's feed, in the browser only. Important ones slide in as
// cards on the right, a few at a time and at a steady pace; a newer change of the same device
// replaces the one still waiting, and what does not fit is counted in one summary card. Failures
// go ahead of the others and stay until dismissed. Every
// notification also lights up its device where it is shown and stays in the live panel, which
// the bell opens. Nothing is kept after the page closes.
const VISIBLE = 4, WAITING = 12, URGENT = 8, HISTORY = 200, PACE_MS = 450, SHOWN_MS = 5000, SUMMARY_MS = 6000, FLUSH_MS = 250;
type Card = Note & {expires: number | null; summary?: number};
// Device names and reading units, read in compact form from the paginated device list once, and again
// (at most every 30 s) when a change names a device the page does not know. Views keep loading only
// the records they show.
const DEVICES = 10000, PAGE = 250, RELOAD_MS = 30000, UNNAMED = 64;
// Below this width (a phone, or a desktop at high zoom) cards would cover the page: they go to the bell.
const NARROW = '(max-width: 699px)';
function compact(resource: Json): Json {
  const schema = (value: Json) => ({...(value.unit ? {unit: value.unit} : {}), ...(value.label ? {label: value.label} : {})});
  return {id: resource.id, name: resource.name, network_id: resource.network_id, components: (resource.components || []).map((component: Json) => ({id: component.id,
    capabilities: (component.capabilities || []).map((capability: Json) => ({properties: Object.fromEntries(Object.entries(capability.properties || {}).map(([property, value]) => [property, schema(value as Json)]))}))}))};
}
async function deviceNames(signal: AbortSignal): Promise<Map<string, Json>> {
  const names = new Map<string, Json>();
  let cursor: string | null = null, devices = 0;
  do {
    const page = await api(`resources?limit=${PAGE}${cursor ? `&cursor=${encodeURIComponent(cursor)}` : ''}`, {signal});
    for (const resource of page.items) {
      const item = compact(resource);
      names.set(item.id, item); for (const component of item.components) names.set(component.id, item);
    }
    devices += page.items.length; cursor = page.next_cursor;
  } while (cursor && devices < DEVICES);
  return names;
}
/** Device and component IDs a change names. */
function named(change: Json): string[] {
  if (change.kind === 'state') return (change.data?.changes || []).map((item: Json) => String(item.path).split('/')[0]);
  if (change.kind === 'event') return [change.data?.resource_id ?? change.target?.id];
  if (change.kind === 'operation' && ['resource', 'component'].includes(change.data?.target?.kind)) return [change.data.target.id];
  return [];
}
type Props = {resources: Json[]; networks: Json[]; onOpenDevice: (id: string) => void; onOpenActivity: () => void; onOpenSettings: () => void};

function highlight(resource: string, last: Map<string, number>) {
  const now = Date.now();
  if ((last.get(resource) ?? 0) > now - 600) return;
  last.set(resource, now);
  if (last.size > 512) last.delete(last.keys().next().value!);
  const color = getComputedStyle(document.documentElement).getPropertyValue('--notify-highlight').trim();
  document.querySelectorAll(`[data-resource="${CSS.escape(resource)}"]`).forEach(element => {
    element.animate?.([{backgroundColor: color}, {backgroundColor: 'transparent'}], {duration: 1800, easing: 'ease-out'});
  });
}

export default function Notifications({resources, networks, onOpenDevice, onOpenActivity, onOpenSettings}: Props) {
  const {settings} = useSettings(), chosen = settings.notifications, presentation = chosen.presentation;
  const [index, setIndex] = useState<Map<string, Json>>(new Map()), [indexError, setIndexError] = useState('');
  // Changes naming a device the page does not know wait (at most 64) until the names are read.
  const reload = useRef({at: 0, controller: undefined as AbortController | undefined}), unnamed = useRef<Json[]>([]);
  const readNames = () => {
    if (Date.now() - reload.current.at < RELOAD_MS) return;
    reload.current.controller?.abort();
    const controller = new AbortController(); reload.current = {at: Date.now(), controller};
    deviceNames(controller.signal).then(names => { setIndex(names); setIndexError(''); })
      .catch(cause => { if (!controller.signal.aborted) setIndexError(t('Device names could not be read: {reason}', {reason: (cause as Error).message})); });
  };
  useEffect(() => () => reload.current.controller?.abort(), []);
  const [narrow, setNarrow] = useState(() => window.matchMedia(NARROW).matches), narrowNow = useRef(narrow); narrowNow.current = narrow;
  useEffect(() => {
    const media = window.matchMedia(NARROW), changed = () => setNarrow(media.matches);
    media.addEventListener('change', changed);
    return () => media.removeEventListener('change', changed);
  }, []);
  // Records a view already holds are the freshest; the compact list names the rest.
  const owners = useMemo(() => {
    const map = new Map(index);
    for (const resource of resources) { map.set(resource.id, resource); for (const component of resource.components) map.set(component.id, resource); }
    return map;
  }, [index, resources]);
  const context = useRef({owners, networks: new Map<string, Json>(), networkStates: new Map<string, string>(), values: new Map<string, string>()});
  context.current.owners = owners;
  // Names arrived: the changes that waited for them are classified now.
  useEffect(() => {
    const waited = unnamed.current.filter(change => named(change).every(id => !id || owners.has(id)));
    if (!waited.length) return;
    unnamed.current = unnamed.current.filter(change => !waited.includes(change));
    for (const change of waited) window.dispatchEvent(new CustomEvent('zeesm-notification', {detail: change}));
  }, [owners]);
  useEffect(() => {
    context.current.networks = new Map(networks.map(network => [network.id as string, network]));
    // A network's first known state is where it starts; only later changes notify.
    for (const network of networks) if (!context.current.networkStates.has(network.id)) context.current.networkStates.set(network.id, network.state);
  }, [networks]);
  const current = useRef(chosen); current.current = chosen;
  const [cards, setCards] = useState<Card[]>([]), [history, setHistory] = useState<Note[]>([]), [unread, setUnread] = useState(0), [open, setOpen] = useState(presentation === 'panel');
  const waiting = useRef(new Map<string, Note>()), urgent = useRef<Note[]>([]), overflow = useRef(0), incoming = useRef<Note[]>([]), hovered = useRef(false), lit = useRef(new Map<string, number>());
  const openNow = useRef(open); openNow.current = open;

  // Changes arrive as fast as devices report; they are classified at once and shown in batches.
  useEffect(() => {
    const receive = (event: Event) => {
      const change = (event as CustomEvent).detail;
      if (named(change).some(id => id && !context.current.owners.has(id))) {
        if (unnamed.current.length < UNNAMED) unnamed.current.push(change);
        readNames(); return;
      }
      const notes = classify(change, context.current, current.current);
      incoming.current.push(...notes);
      if (incoming.current.length > HISTORY) incoming.current.splice(0, incoming.current.length - HISTORY);
    };
    const flush = window.setInterval(() => {
      const notes = incoming.current; if (!notes.length) return;
      incoming.current = [];
      const mode = current.current.presentation;
      let quiet = 0;
      for (const note of notes) {
        if (note.resource) highlight(note.resource, lit.current);
        const card = !narrowNow.current && (mode === 'cards' || mode === 'mixed' && note.level === 'important');
        if (card && note.danger) {
          if (urgent.current.length < URGENT) urgent.current.push(note); else overflow.current += 1;
        } else if (card) {
          const key = `${note.resource ?? note.id}/${note.category}`;
          if (waiting.current.has(key) || waiting.current.size < WAITING) { waiting.current.delete(key); waiting.current.set(key, note); }
          else overflow.current += 1;
        } else quiet += 1;
      }
      setHistory(old => [...notes.slice().reverse(), ...old].slice(0, HISTORY));
      if (quiet && !openNow.current) setUnread(old => old + quiet);
    }, FLUSH_MS);
    window.addEventListener('zeesm-notification', receive);
    return () => { window.removeEventListener('zeesm-notification', receive); clearInterval(flush); };
  }, []);

  // One card at a time, at most a few on screen; cards wait while the pointer or focus is on them.
  useEffect(() => {
    const pace = window.setInterval(() => {
      const now = Date.now();
      setCards(old => {
        if (hovered.current) return old;
        let next = old.filter(card => card.expires === null || card.expires > now);
        // What does not fit is counted in one summary card, kept current while a burst lasts; on a
        // full lane the oldest ordinary card gives up its place (it stays in the live panel).
        if (overflow.current) {
          const existing = next.find(card => card.summary);
          const summary: Card = {id: 'summary', at: new Date().toISOString(), category: 'sensors', level: 'normal', title: '', text: '', danger: false, expires: now + SUMMARY_MS, summary: (existing?.summary ?? 0) + overflow.current};
          const oldest = next.findIndex(card => !card.summary && !card.danger);
          if (existing) next = next.map(card => card.summary ? summary : card);
          else if (next.length < VISIBLE) next = [...next, summary];
          else if (oldest >= 0) next = [...next.filter((_, i) => i !== oldest), summary];
          if (next.some(card => card.summary)) overflow.current = 0;
        }
        // A failure takes the place of the oldest ordinary card when the lane is full.
        if (urgent.current.length) {
          const replace = next.length < VISIBLE ? -1 : next.findIndex(card => !card.danger && !card.summary);
          const fallback = replace < 0 && next.length >= VISIBLE ? next.findIndex(card => card.summary) : replace;
          if (next.length < VISIBLE || fallback >= 0) {
            const note = urgent.current.shift()!;
            next = [...next.filter((_, i) => i !== fallback), {...note, expires: null}];
          }
        }
        const first = waiting.current.entries().next();
        if (!first.done && next.length < VISIBLE) {
          const [key, note] = first.value; waiting.current.delete(key);
          next = [...next, {...note, expires: note.danger ? null : now + SHOWN_MS}];
        }
        return next.length === old.length && next.every((card, i) => card === old[i]) ? old : next;
      });
    }, PACE_MS);
    return () => clearInterval(pace);
  }, []);
  const hold = (on: boolean) => {
    hovered.current = on;
    if (!on) setCards(old => old.map(card => card.expires !== null && card.expires < Date.now() + 2000 ? {...card, expires: Date.now() + 2000} : card));
  };
  const dismiss = (id: string) => setCards(old => old.filter(card => card.id !== id));
  useEffect(() => { if (open) setUnread(0); }, [open]);
  useEffect(() => {
    if (!open) return;
    const close = (event: KeyboardEvent) => { if (event.key === 'Escape') setOpen(false); };
    document.addEventListener('keydown', close);
    return () => document.removeEventListener('keydown', close);
  }, [open]);
  const [slot, setSlot] = useState<Element | null>(null);
  useEffect(() => setSlot(document.getElementById('notification-bell')), []);
  const openDevice = (id: string) => { onOpenDevice(id); };

  const bell = <button type="button" class="notification-bell" aria-expanded={open} aria-controls="notification-panel" onClick={() => setOpen(!open)}
    aria-label={unread ? tn(unread, '{count} new notification', '{count} new notifications') : t('Notifications')} title={t('Notifications')}>
    <svg aria-hidden="true" viewBox="0 0 24 24" width="18" height="18"><path d="M6 8a6 6 0 1 1 12 0c0 7 3 9 3 9H3s3-2 3-9M10.3 21a1.94 1.94 0 0 0 3.4 0" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/></svg>
    {unread > 0 && <span class="notification-count">{unread > 99 ? '99+' : unread}</span>}
  </button>;
  return <>
    {slot && createPortal(bell, slot)}
    <div class="notification-lane" aria-live="polite" onMouseEnter={() => hold(true)} onMouseLeave={() => hold(false)} onFocusIn={() => hold(true)} onFocusOut={() => hold(false)}>
      {cards.map(card => card.summary ? <div key={card.id} class="notification-card summary">
        <strong>{tn(card.summary, '{count} more update', '{count} more updates')}</strong>
        <button type="button" class="link" onClick={() => { setOpen(true); dismiss(card.id); }}>{t('Show all')}</button>
      </div> : <div key={card.id} class={`notification-card${card.danger ? ' danger' : ''}`} role={card.danger ? 'alert' : undefined}>
        {card.resource ? <button type="button" class="notification-body" onClick={() => { openDevice(card.resource!); dismiss(card.id); }}><strong>{card.title}</strong><span>{card.text}</span></button>
          : <div class="notification-body"><strong>{card.title}</strong><span>{card.text}</span></div>}
        <button type="button" class="notification-dismiss" aria-label={t('Dismiss')} onClick={() => dismiss(card.id)}>×</button>
      </div>)}
    </div>
    {open && <aside id="notification-panel" class="notification-panel" aria-label={t('Live notifications')}>
      <header><h2>{t('Notifications')}</h2><button type="button" class="notification-dismiss" aria-label={t('Close')} onClick={() => setOpen(false)}>×</button></header>
      {indexError && <p class="error" role="alert">{indexError}</p>}
      <div class="notification-actions"><button type="button" class="link" onClick={() => setHistory([])} disabled={!history.length}>{t('Clear')}</button><button type="button" class="link" onClick={onOpenActivity}>{t('Live feed')}</button><button type="button" class="link" onClick={onOpenSettings}>{t('Settings')}</button></div>
      {history.length ? <ol class="notification-history">{history.map(note => <li key={note.id} class={note.danger ? 'danger' : ''}>
        {note.resource ? <button type="button" class="notification-body" onClick={() => openDevice(note.resource!)}><strong>{note.title}</strong><span>{note.text}</span></button>
          : <div class="notification-body"><strong>{note.title}</strong><span>{note.text}</span></div>}
        <time dateTime={note.at}>{formatRelative(note.at)}</time>
      </li>)}</ol> : <p class="muted">{t('Nothing new since this page opened. Changes appear here as devices report them.')}</p>}
    </aside>}
  </>;
}
