// Check WCAG contrast of the color variables for every style in light and dark.
//   node scripts/contrast.mjs   prints each style and mode, fails on any pair below its minimum
// Text needs 4.5:1. Focus outlines, status dots and map symbols need 3:1 against what they sit on.
// Field and button borders need 3:1 in the high-contrast style; other styles report them only.
import {readFileSync, readdirSync} from 'node:fs';
import {join} from 'node:path';

const root = new URL('..', import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, '$1');
function blocks(css) {
  const found = [];
  for (const match of css.replace(/\/\*[\s\S]*?\*\//g, '').matchAll(/([^{}]+)\{([^{}]*)\}/g)) {
    const vars = Object.fromEntries([...match[2].matchAll(/--([a-z0-9-]+)\s*:\s*([^;]+)/g)].map(m => [m[1], m[2].trim()]));
    for (const selector of match[1].split(',')) found.push({selector: selector.trim(), vars});
  }
  return found;
}
const base = blocks(readFileSync(join(root, 'src', 'tokens.css'), 'utf8'));
const styles = {standard: []};
for (const file of readdirSync(join(root, 'styles')).filter(name => name.endsWith('.css')).sort())
  styles[file.slice(0, -4)] = blocks(readFileSync(join(root, 'styles', file), 'utf8'));

function resolve(style, theme) {
  const wanted = [':root', `:root[data-theme=${theme}]`, `:root[data-style=${style}]`, `:root[data-style=${style}][data-theme=${theme}]`];
  const vars = {};
  for (const selector of wanted) for (const block of [...base, ...styles[style]]) if (block.selector === selector) Object.assign(vars, block.vars);
  // A style may recolor the navigation sidebar by redefining variables on aside.
  const side = {...vars};
  for (const selector of wanted) for (const block of [...base, ...styles[style]]) if (block.selector === selector + ' aside') Object.assign(side, block.vars);
  return {vars, side};
}
function luminance(hex) {
  const value = hex.replace('#', ''), full = value.length === 3 ? [...value].map(c => c + c).join('') : value;
  const [r, g, b] = [0, 2, 4].map(i => parseInt(full.slice(i, i + 2), 16) / 255).map(c => c <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4);
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}
const ratio = (a, b) => { const [x, y] = [luminance(a), luminance(b)].sort((p, q) => q - p); return (x + 0.05) / (y + 0.05); };

const surfaces = ['bg', 'bg-sidebar', 'surface', 'surface-raised', 'surface-sunken', 'field', 'row-hover', 'notice-bg', 'danger-surface', 'badge-bg'];
const rules = [
  ...['text', 'text-strong', 'text-secondary', 'text-muted', 'accent', 'accent-text', 'error', 'success', 'warning'].flatMap(fg => surfaces.map(bg => [fg, bg, 4.5, 'text'])),
  ...['text-strong', 'text-secondary'].flatMap(fg => ['control', 'control-hover', 'selected'].map(bg => [fg, bg, 4.5, 'text'])),
  ['accent-text', 'selected', 4.5, 'text'], ...['text-secondary', 'accent-text'].map(fg => [fg, 'bg-sidebar', 4.5, 'text']), // Navigation items at rest, hovered, selected, and fading between selected and rest (background transition).
  ...['text-secondary', 'accent-text'].flatMap(fg => ['bg-sidebar', 'control-hover', 'selected'].map(bg => [fg, bg, 4.5, 'side-text'])), ['accent-text', 'icon-bg', 4.5, 'text'],
  ['on-primary', 'primary', 4.5, 'text'], ['on-primary', 'primary-hover', 4.5, 'text'], ['on-primary', 'accent-text', 4.5, 'text'],
  ['on-danger', 'danger', 4.5, 'text'], ['on-danger', 'danger-hover', 4.5, 'text'],
  ['map-text', 'map-halo', 4.5, 'text'], ['map-text', 'map-bg', 4.5, 'text'], ['map-text', 'map-bg-edge', 4.5, 'text'],
  ...['bg', 'bg-sidebar', 'surface', 'surface-raised', 'field', 'control'].map(bg => ['accent', bg, 3, 'focus']),
  ...['status-ok', 'status-wait', 'warning-line'].flatMap(fg => ['bg-sidebar', 'surface'].map(bg => [fg, bg, 3, 'symbol'])),
  ...['map-coordinator', 'map-router', 'map-end-device', 'map-unknown', 'map-node', 'map-link-active'].flatMap(fg => ['map-bg', 'map-bg-edge'].map(bg => [fg, bg, 3, 'symbol'])),
  ['switch-knob', 'switch-off', 3, 'symbol'], ['switch-knob', 'switch-on', 3, 'symbol'], ['switch-on', 'surface', 3, 'symbol'],
  ...['field', 'surface', 'bg', 'control'].map(bg => ['border-strong', bg, 3, 'border']),
];

let failed = 0;
for (const style of Object.keys(styles)) for (const theme of ['dark', 'light']) {
  const {vars: main, side} = resolve(style, theme), problems = [], notes = [];
  let lowest = Infinity;
  for (const [fg, bg, min, kind] of rules) {
    const vars = bg === 'bg-sidebar' || kind === 'side-text' ? side : main;
    if (!vars[fg] || !vars[bg]) { problems.push(`missing --${vars[fg] ? bg : fg}`); continue; }
    const value = ratio(vars[fg], vars[bg]);
    if (kind.endsWith('text')) lowest = Math.min(lowest, value);
    if (value >= min) continue;
    const line = `--${fg} on --${bg}: ${value.toFixed(2)} (needs ${min})`;
    if (kind === 'border' && style !== 'contrast') notes.push(line); else problems.push(line);
  }
  console.log(`${style} ${theme}: lowest text contrast ${lowest.toFixed(2)}:1, ${problems.length ? problems.length + ' failing' : 'all pass'}`);
  for (const line of problems) console.log('  FAIL ' + line);
  for (const line of notes) console.log('  note ' + line);
  failed += problems.length;
}
if (failed) process.exit(1);
