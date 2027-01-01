// Vite plugin for UI styles: each ui/styles/<id>.css becomes its own hashed asset, loaded only
// when a browser selects it, and styles/boot.js becomes a small blocking script that applies the
// saved light/dark choice and style before the first paint. No inline script or style is used,
// so the strict Content Security Policy stays unchanged.
import {readFileSync, readdirSync} from 'node:fs';
import {createHash} from 'node:crypto';
import {join} from 'node:path';
import {transformWithEsbuild} from 'vite';

const dir = new URL('../styles/', import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, '$1');
const STYLE_BYTES = 64 * 1024, STYLES = 16;
const hash = bytes => createHash('sha256').update(bytes).digest('hex').slice(0, 8);

function styles() {
  const found = readdirSync(dir).filter(name => name.endsWith('.css')).sort().map(name => {
    const id = name.slice(0, -4);
    if (!/^[a-z0-9][a-z0-9-]{0,30}$/.test(id) || id === 'classic') throw Error(`styles/${name}: use a lower-case name other than classic`);
    const css = readFileSync(join(dir, name));
    if (!css.length || css.length > STYLE_BYTES) throw Error(`styles/${name}: a style must be 1 byte to 64 KiB`);
    if (/@import|url\s*\(/i.test(css.toString('utf8'))) throw Error(`styles/${name}: a style cannot load other files`);
    return {id, css, file: ''};
  });
  if (found.length > STYLES) throw Error(`at most ${STYLES} styles fit in a UI package`);
  return found;
}
function boot(list, url) {
  const files = Object.fromEntries([['classic', ''], ...list.map(style => [style.id, url(style)])]);
  return readFileSync(join(dir, 'boot.js'), 'utf8').replace('__ZEESM_STYLES__', JSON.stringify(files));
}

export default function appearance() {
  let script = '', serve = false;
  return {
    name: 'zeesm-appearance',
    configResolved(config) { serve = config.command === 'serve'; },
    async buildStart() {
      if (serve) return;
      const list = styles();
      for (const style of list) {
        const css = (await transformWithEsbuild(style.css.toString('utf8'), style.id + '.css', {loader: 'css', minify: true})).code;
        style.file = `assets/style-${style.id}-${hash(css)}.css`;
        this.emitFile({type: 'asset', fileName: style.file, source: css});
      }
      const source = (await transformWithEsbuild(boot(list, style => '/' + style.file), 'boot.js', {minify: true, target: 'es2015'})).code;
      script = `/assets/appearance-${hash(source)}.js`;
      this.emitFile({type: 'asset', fileName: script.slice(1), source});
    },
    configureServer(server) {
      server.middlewares.use((request, response, next) => {
        const path = (request.url || '').split('?')[0];
        if (path === '/@zeesm/appearance.js') {
          response.setHeader('content-type', 'text/javascript');
          response.end(boot(styles(), style => `/@zeesm/styles/${style.id}.css`)); return;
        }
        const style = path.startsWith('/@zeesm/styles/') && styles().find(item => path === `/@zeesm/styles/${item.id}.css`);
        if (style) { response.setHeader('content-type', 'text/css'); response.end(style.css); return; }
        next();
      });
    },
    transformIndexHtml: {
      order: 'post',
      handler: (_html, context) => [{tag: 'script', attrs: {src: context.server ? '/@zeesm/appearance.js' : script}, injectTo: 'head'}],
    },
  };
}
