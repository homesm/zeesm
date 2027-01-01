import {useEffect, useLayoutEffect, useRef, useState} from 'preact/hooks';
import {api, type Json} from './api';
import {cacheBytes} from './cache';
import {followLogs, type LogLine} from './gateway';
import {useSettings, type LogSettings} from './appSettings';
import {formatDate, t, tn} from './i18n';
import {useVirtualRows} from './virtual';

// Recent daemon log lines: the newest page when the view opens or a filter changes, then new
// lines over the live connection while "Follow live" is on. Nothing is polled. The browser
// keeps at most LINES lines and BYTES bytes; the gateway itself keeps its newest 1,024 lines.
// The level, network and following are the signed-in person's settings, kept on the gateway and
// read before the first page loads. A network that no longer exists shows every line, and a live
// connection that fails stops following on this page only.
const LINES = 1000, BYTES = 1024 * 1024, ROW = 52;
type Row = LogLine | {gap: string};
const isGap = (row: Row): row is {gap: string} => 'gap' in row;
const levels = () => [['error', t('Errors only')], ['warn', t('Warnings and errors')], ['info', t('Information and above')], ['debug', t('Debug and above')], ['trace', t('Everything')]];
const levelLabel = (level: string) => ({error: t('Error'), warn: t('Warning'), info: t('Info'), debug: t('Debug'), trace: t('Trace')} as Record<string, string>)[level] ?? level;

export default function Logs({networks}: {networks: Json[]}) {
  const {settings, loaded: ready, update: changeSettings} = useSettings(), saved = settings.logs, level = saved.level;
  const network = saved.network && networks.some(item => item.id === saved.network) ? saved.network : '';
  const [stopped, setStopped] = useState(false), follow = saved.follow && !stopped;
  const choose = (change: Partial<LogSettings>) => changeSettings(current => ({...current, logs: {...current.logs, ...change}}));
  const [rows, setRows] = useState<Row[]>([]), [loaded, setLoaded] = useState(false), [error, setError] = useState(''), [dropped, setDropped] = useState('0'), [networkDropped, setNetworkDropped] = useState<string | null>(null);
  const [selected, setSelected] = useState<string | null>(null);
  const cursor = useRef<{after: string; epoch: string} | null>(null), bytes = useRef(0), gaps = useRef(0);
  const query = `level=${level}${network ? `&network=${encodeURIComponent(network)}` : ''}`;
  const names = new Map(networks.map(item => [item.id as string, item.name as string]));
  // Newest last; the oldest rows leave when either bound is reached.
  function append(old: Row[], added: Row[]) {
    const next = old.concat(added);
    let total = bytes.current, drop = 0;
    for (const row of added) total += cacheBytes(row);
    while (next.length - drop > LINES || total > BYTES) total -= cacheBytes(next[drop++]);
    bytes.current = total;
    return drop ? next.slice(drop) : next;
  }
  useEffect(() => {
    const controller = new AbortController();
    setLoaded(false); setError(''); setSelected(null); cursor.current = null;
    if (!ready) return;
    api(`logs?limit=250&${query}`, {signal: controller.signal}).then(page => {
      bytes.current = 0; cursor.current = {after: page.next_after, epoch: page.epoch};
      setRows(append([], page.items)); setDropped(page.dropped); setNetworkDropped(page.network_dropped); setLoaded(true);
    }).catch(cause => { if (!controller.signal.aborted) setError((cause as Error).message); });
    return () => controller.abort();
  }, [query, ready]);
  useEffect(() => {
    if (!follow || !loaded || !cursor.current) return;
    return followLogs({...cursor.current, level, ...(network ? {network} : {})}, update => {
      if ('error' in update) { setError(update.error); setStopped(true); return; }
      const last = update.items[update.items.length - 1];
      if (last) cursor.current = {after: last.seq, epoch: cursor.current!.epoch};
      setDropped(update.dropped); setNetworkDropped(update.network_dropped);
      const added: Row[] = update.gap ? [{gap: `gap-${++gaps.current}`}, ...update.items] : update.items;
      if (added.length) setRows(old => append(old, added));
    });
  }, [follow, loaded, query]);
  // While following, stay at the newest line unless the reader scrolled up.
  const {root, first, end, start, stop} = useVirtualRows(ROW, rows.length, 6);
  const atEnd = useRef(true);
  useEffect(() => {
    const element = root.current!;
    const track = () => { atEnd.current = element.scrollTop + element.clientHeight >= element.scrollHeight - ROW; };
    element.addEventListener('scroll', track, {passive: true});
    return () => element.removeEventListener('scroll', track);
  }, []);
  useLayoutEffect(() => {
    const element = root.current;
    if (element && follow && atEnd.current) element.scrollTop = element.scrollHeight;
  }, [rows, follow]);
  const chosen = rows.find((row): row is LogLine => !isGap(row) && row.seq === selected);
  const lines = rows.filter(row => !isGap(row)).length;
  return <section class="panel logs" aria-label={t('Daemon log')}>
    <div class="log-controls">
      <label>{t('Level')}<select value={level} onChange={event => choose({level: event.currentTarget.value as LogSettings['level']})}>{levels().map(([value, label]) => <option key={value} value={value}>{label}</option>)}</select></label>
      <label>{t('Zigbee network')}<select value={network} onChange={event => choose({network: event.currentTarget.value || null})}><option value="">{t('All lines')}</option>{networks.map(item => <option key={item.id} value={item.id}>{item.name}</option>)}</select></label>
      <label class="check"><input type="checkbox" checked={follow} onChange={event => { setStopped(false); choose({follow: event.currentTarget.checked}); }}/>{t('Follow live')}</label>
      <a class="download-link" href={`/api/v1/logs?format=text&${query}`} download>{t('Download')}</a>
    </div>
    <p class="muted">{t('The gateway keeps its newest 1,024 log lines in memory, up to 256 KiB; older lines are discarded. Values that look like secrets are hidden, and the first-start setup code is never shown here.')}</p>
    {error && <p class="error" role="alert">{error}</p>}
    <p class="muted" role="status">{!loaded ? t('Loading…') : follow ? tn(lines, 'Showing {count} line, following new lines.', 'Showing {count} lines, following new lines.') : tn(lines, 'Showing {count} line. Following is off.', 'Showing {count} lines. Following is off.')}{networkDropped !== null ? networkDropped !== '0' && ` ${tn(Number(networkDropped), 'This network dropped {count} verbose line at its limit of 200 lines per second since the gateway started.', 'This network dropped {count} verbose lines at its limit of 200 lines per second since the gateway started.')}` : dropped !== '0' && ` ${tn(Number(dropped), '{count} verbose network line was dropped by the per-network limit since the gateway started.', '{count} verbose network lines were dropped by the per-network limit since the gateway started.')}`}</p>
    <div class="log-lines" role="list" aria-label={t('Log lines')} ref={root}>
      <div aria-hidden="true" style={{height: start * ROW}}/>
      {rows.slice(start, stop).map((row, offset) => isGap(row)
        ? <div key={row.gap} class="log-row log-gap" role="listitem" style={{height: ROW}}>{t('Some lines are missing here: the gateway discarded them before this page received them.')}</div>
        : <div key={row.seq} class={`log-row level-${row.level}`} role="listitem" aria-posinset={start + offset + 1} aria-setsize={rows.length} style={{height: ROW}}>
          <button class={selected === row.seq ? 'log-line selected' : 'log-line'} aria-pressed={selected === row.seq} onClick={() => setSelected(selected === row.seq ? null : row.seq)}>
            <span class="log-meta"><time dateTime={row.at}>{formatDate(row.at, 'time')}</time> <strong>{levelLabel(row.level)}</strong> {row.network ? names.get(row.network) ?? row.network : t('Gateway')} · {row.target}</span>
            <span class="log-message">{row.message}{row.truncated ? ' …' : ''}</span>
          </button>
        </div>)}
      <div aria-hidden="true" style={{height: (rows.length - stop) * ROW}}/>
    </div>
    {loaded && !rows.length && <p class="empty">{t('No log lines match these filters yet.')}</p>}
    {rows.length > 0 && <p class="muted">{t('Showing {first}–{last} of {total}', {first: first + 1, last: end, total: rows.length})}</p>}
    {chosen && <div class="log-detail" aria-label={t('Selected log line')}>
      <p>{formatDate(chosen.at)} · {levelLabel(chosen.level)} · {chosen.target}{chosen.network ? ` · ${names.get(chosen.network) ?? chosen.network}` : ''}</p>
      <pre>{chosen.message}{chosen.truncated ? `\n${t('(Cut at 1 KiB.)')}` : ''}</pre>
    </div>}
  </section>;
}
