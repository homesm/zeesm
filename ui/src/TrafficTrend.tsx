import {useState} from 'preact/hooks';
import {formatNumber,intl,t,tn} from './i18n';
import type {Slot} from './trafficHistory';

// One series a minute over the last hour, as columns on one axis: messages and failed commands
// are two charts, never two scales on one. Minutes this page did not collect are a muted band;
// hovering a column shows its minute and count, and the table holds every value. The plot
// stretches across the width at a fixed height; its labels are page text, so they keep their
// size at any width.
const W = 600, H = 100, GAP = 2;
type Series = 'messages' | 'failures';
// The top of the axis: the peak rounded up to 1, 2 or 5 times a power of ten.
function ceiling(peak: number) {
  if (peak <= 1) return 1;
  const power = 10 ** Math.floor(Math.log10(peak));
  return [1, 2, 5, 10].map(step => step * power).find(value => value >= peak)!;
}
// A column with its top corners rounded, standing on the baseline.
function column(x: number, width: number, height: number) {
  const r = Math.min(2, width / 2, height);
  return `M${x},${H}V${H - height + r}Q${x},${H - height} ${x + r},${H - height}H${x + width - r}Q${x + width},${H - height} ${x + width},${H - height + r}V${H}Z`;
}
const at = (minute: number) => new Intl.DateTimeFormat(intl(), {hour: 'numeric', minute: '2-digit'}).format(minute * 60000);
// Runs of minutes not collected, as [first slot, length], so each run is one band.
function gaps(values: (number | null)[]) {
  const runs: [number, number][] = [];
  values.forEach((value, i) => {
    if (value !== null) return;
    const last = runs[runs.length - 1];
    if (last && last[0] + last[1] === i) last[1]++;
    else runs.push([i, 1]);
  });
  return runs;
}

export function TrendChart({slots, series, title}: {slots: Slot[]; series: Series; title: string}) {
  const [hover, setHover] = useState<number | null>(null);
  const values = slots.map(slot => slot[series]);
  const peak = Math.max(0, ...values.map(v => v ?? 0)), top = ceiling(peak), total = values.reduce((sum: number, v) => sum + (v ?? 0), 0);
  const step = W / slots.length;
  const label = tn(total, '{title}: {count} in the minutes collected, up to {peak} a minute.', '{title}: {count} in the minutes collected, up to {peak} a minute.', {title, peak: formatNumber(peak)});
  const shown = hover === null ? null : slots[hover];
  function track(event: PointerEvent) {
    const box = (event.currentTarget as SVGSVGElement).getBoundingClientRect();
    setHover(Math.min(slots.length - 1, Math.max(0, Math.floor((event.clientX - box.left) / box.width * slots.length))));
  }
  return <figure class={`traffic-trend ${series}`}>
    <figcaption>{title}</figcaption>
    <div class="traffic-trend-frame">
      <span class="traffic-trend-top">{formatNumber(top)}</span>
      <span class="traffic-trend-zero">0</span>
      <div class="traffic-trend-plot">
        <svg viewBox={`0 0 ${W} ${H}`} preserveAspectRatio="none" role="img" aria-label={label} onPointerMove={track} onPointerLeave={() => setHover(null)}>
          {gaps(values).map(([first, length]) => <rect key={`gap${first}`} class="uncollected" x={first * step} y={0} width={length * step} height={H}/>)}
          <line class="grid" x1={0} x2={W} y1={0.5} y2={0.5}/>
          <line class="axis" x1={0} x2={W} y1={H - 0.5} y2={H - 0.5}/>
          {slots.map((slot, i) => {
            const value = slot[series];
            if (!value) return null;
            return <path key={i} class={hover === i ? 'bar hovered' : 'bar'} d={column(i * step + GAP / 2, step - GAP, Math.max(1, value / top * (H - 2)))}/>;
          })}
        </svg>
        {shown && <p class={`traffic-trend-tip ${hover! < slots.length / 3 ? 'start' : hover! >= slots.length * 2 / 3 ? 'end' : ''}`} role="presentation" style={{left: `${(hover! + 0.5) / slots.length * 100}%`}}>
          <strong>{at(shown.minute)}</strong> {shown[series] === null ? t('Not collected') : formatNumber(shown[series]!)}
        </p>}
      </div>
      <div class="traffic-trend-x"><span>{t('60 min ago')}</span><span>{t('30 min ago')}</span><span>{t('Now')}</span></div>
    </div>
  </figure>;
}

/** Every collected minute as a table: the chart's values without hovering. */
export function TrendTable({slots}: {slots: Slot[]}) {
  const rows = slots.filter(slot => slot.messages !== null).reverse();
  if (!rows.length) return null;
  return <details class="traffic-trend-table"><summary>{t('Show the last hour as a table')}</summary>
    <div class="table-scroll" tabIndex={0} role="region" aria-label={t('Messages and failed commands per minute')}><table>
      <thead><tr><th scope="col">{t('Minute')}</th><th scope="col">{t('Messages')}</th><th scope="col">{t('Failed commands')}</th></tr></thead>
      <tbody>{rows.map(slot => <tr key={slot.minute}><th scope="row">{at(slot.minute)}</th><td>{formatNumber(slot.messages!)}</td><td>{formatNumber(slot.failures!)}</td></tr>)}</tbody>
    </table></div>
  </details>;
}

/** One device's messages a minute over the collected minutes, as a small line. */
export function Sparkline({values}: {values: (number | null)[]}) {
  const points = values.map((value, i) => [i, value] as const).filter((point): point is readonly [number, number] => point[1] !== null);
  if (!points.length) return <span class="muted">–</span>;
  const peak = Math.max(...points.map(([, v]) => v)), scale = Math.max(1, peak), w = 64, h = 18;
  const x = (i: number) => i / (values.length - 1) * (w - 4) + 2, y = (v: number) => h - 2 - v / scale * (h - 4);
  const line = points.map(([i, v], n) => `${n ? 'L' : 'M'}${x(i).toFixed(1)},${y(v).toFixed(1)}`).join('');
  // A single collected minute is a dot; two or more are a line.
  return <svg class="traffic-sparkline" viewBox={`0 0 ${w} ${h}`} width={w} height={h} role="img" aria-label={t('Up to {peak} a minute in the last hour', {peak: formatNumber(peak)})}>
    {points.length > 1 ? <path d={line}/> : <circle cx={x(points[0][0])} cy={y(points[0][1])} r={2}/>}
  </svg>;
}
