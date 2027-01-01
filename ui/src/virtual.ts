import {useEffect, useRef, useState} from 'preact/hooks';

/** A window over a scrolled list of fixed-height rows: only the rows in view, plus `overscan`
 * on each side, render. `first`/`end` are the rows in view; `start`/`stop` the rows to render. */
export function useVirtualRows(rowHeight: number, count: number, overscan = 3) {
  const root = useRef<HTMLDivElement>(null);
  const [position, setPosition] = useState({top: 0, height: 600});
  useEffect(() => {
    const element = root.current!;
    let frame = 0;
    const measure = () => { cancelAnimationFrame(frame); frame = requestAnimationFrame(() => setPosition({top: element.scrollTop, height: element.clientHeight})); };
    const observer = new ResizeObserver(measure); observer.observe(element);
    element.addEventListener('scroll', measure, {passive: true}); measure();
    return () => { observer.disconnect(); element.removeEventListener('scroll', measure); cancelAnimationFrame(frame); };
  }, []);
  const first = Math.max(0, Math.min(count - 1, Math.floor(position.top / rowHeight)));
  const end = Math.min(count, first + Math.ceil(position.height / rowHeight) + 1);
  const start = Math.max(0, first - overscan), stop = Math.min(count, end + overscan);
  return {root, setPosition, first, end, start, stop};
}
