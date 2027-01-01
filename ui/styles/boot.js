// Applies this browser's saved appearance before the first paint. The build inserts it as a
// blocking script at the top of <head> and fills in the hashed style file names.
(function () {
  var root = document.documentElement, files = __ZEESM_STYLES__;
  var media = window.matchMedia ? window.matchMedia('(prefers-color-scheme: light)') : null;
  var mode = 'system', style = 'classic';
  function read(key) { try { return localStorage.getItem(key); } catch (e) { return null; } }
  function write(key, value) { try { localStorage.setItem(key, value); } catch (e) { /* the choice still applies to this page */ } }
  function load() {
    mode = read('zeesm-appearance'); style = read('zeesm-style');
    if (mode !== 'light' && mode !== 'dark') mode = 'system';
    if (!Object.prototype.hasOwnProperty.call(files, style)) style = 'classic';
  }
  function theme() {
    var light = mode === 'system' ? !!(media && media.matches) : mode === 'light';
    root.setAttribute('data-theme', light ? 'light' : 'dark');
    var meta = document.querySelector('meta[name=theme-color]');
    if (meta) meta.setAttribute('content', light ? '#f3f5f9' : '#0b1220');
  }
  function drop(keep) {
    var links = document.querySelectorAll('link[data-zeesm-style]');
    for (var i = 0; i < links.length; i++) if (links[i] !== keep) links[i].remove();
  }
  function sheet() {
    if (style === 'classic') { root.removeAttribute('data-style'); drop(null); return; }
    var current = document.querySelector('link[data-zeesm-style="' + style + '"]');
    if (current) { root.setAttribute('data-style', style); drop(current); return; }
    var link = document.createElement('link'), chosen = style;
    link.rel = 'stylesheet'; link.href = files[style]; link.setAttribute('data-zeesm-style', style);
    // Keep the previous style until the new file has loaded, so a switch does not flash.
    link.onload = link.onerror = function () {
      if (style !== chosen) { link.remove(); return; }
      root.setAttribute('data-style', chosen); drop(link);
    };
    document.head.appendChild(link);
  }
  load(); theme();
  // A parser-inserted stylesheet blocks the first paint, so a saved style never flashes.
  if (style !== 'classic') {
    root.setAttribute('data-style', style);
    document.write('<link rel="stylesheet" href="' + files[style] + '" data-zeesm-style="' + style + '">');
  }
  if (media) {
    if (media.addEventListener) media.addEventListener('change', theme); else if (media.addListener) media.addListener(theme);
  }
  // Another tab of this browser changed the choice.
  window.addEventListener('storage', function (event) {
    if (event.key === 'zeesm-appearance' || event.key === 'zeesm-style' || event.key === null) { load(); theme(); sheet(); }
  });
  window.zeesmAppearance = {
    styles: ['classic'].concat(Object.keys(files).filter(function (id) { return id !== 'classic'; })),
    get: function () { return {mode: mode, style: style}; },
    set: function (nextMode, nextStyle) {
      mode = nextMode === 'light' || nextMode === 'dark' ? nextMode : 'system';
      style = Object.prototype.hasOwnProperty.call(files, nextStyle) ? nextStyle : 'classic';
      write('zeesm-appearance', mode); write('zeesm-style', style); theme(); sheet();
    }
  };
})();
