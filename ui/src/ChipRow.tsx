import {useLayoutEffect, useRef, useState} from 'preact/hooks';
import {t} from './i18n';
import type {Tone} from './labels';

export type Chip = {key: string; label: string; count?: string | number; tone?: Tone | 'none'; title?: string};

/** A row of filter switches where one is chosen. The row stays on one line; switches that do not
 * fit are behind "+N more" until it is expanded. The chosen switch is never hidden: choosing one
 * beyond the first line keeps the row expanded. `tone` adds a status dot ('none' a grey one). */
export default function ChipRow({items, value, onChange, label, heading, wrap = false, class: extra = ''}: {items: Chip[]; value: string; onChange: (key: string) => void; label: string; heading?: string; wrap?: boolean; class?: string}) {
  const row = useRef<HTMLDivElement>(null);
  const [expanded, setExpanded] = useState(false), [hidden, setHidden] = useState<string[]>([]), [line, setLine] = useState(0);
  const signature = items.map(item => `${item.key}:${item.label}:${item.count ?? ''}`).join('|');
  // Which switches wrap below the first line, and how tall that line is (a switch whose label
  // wraps on a narrow or zoomed screen makes it taller), measured whenever the width or content changes.
  useLayoutEffect(() => {
    const element = row.current;
    if (!element) return;
    const measure = () => {
      const buttons = Array.from(element.querySelectorAll<HTMLButtonElement>('button[data-chip]'));
      const top = buttons[0]?.offsetTop ?? 0;
      const next = buttons.filter(button => button.offsetTop > top + 2).map(button => button.dataset.chip!);
      const height = Math.max(0, ...buttons.filter(button => button.offsetTop <= top + 2).map(button => button.offsetTop - top + button.offsetHeight));
      setHidden(old => old.join('|') === next.join('|') ? old : next);
      setLine(height);
    };
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(element);
    return () => observer.disconnect();
  }, [signature]);
  // `wrap` rows (a few fixed choices) always show every switch.
  const open = wrap || expanded || hidden.includes(value);
  return <div class={`chip-row ${extra}`}>
    {heading && <span class="chip-heading" aria-hidden="true">{heading}</span>}
    <div ref={row} class={`chips${open ? '' : ' collapsed'}`} style={!open && line ? {maxHeight: `${line}px`} : undefined} role="group" aria-label={label}>
      {items.map(item => <button key={item.key} type="button" data-chip={item.key} class={value === item.key ? 'active' : ''} aria-pressed={value === item.key} onClick={() => onChange(item.key)} title={item.title} tabIndex={!open && hidden.includes(item.key) ? -1 : undefined}>
        {item.tone !== undefined && <i class={`state-dot ${item.tone === 'none' ? '' : item.tone}`} aria-hidden="true"/>}{item.label}{item.count !== undefined && <span>{item.count}</span>}
      </button>)}
    </div>
    {!wrap && hidden.length > 0 && !hidden.includes(value) && <button type="button" class="link chip-more" aria-expanded={open} onClick={() => setExpanded(!expanded)}>{open ? t('Show less') : t('+{count} more', {count: hidden.length})}</button>}
  </div>;
}
