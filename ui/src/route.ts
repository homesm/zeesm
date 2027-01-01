// The view in the address bar, after `#`, so reload, back/forward and bookmarks work. It stays in
// the browser: the gateway never sees it, and following an address makes the same requests as
// clicking. Views add a history entry; filters replace the current one.

/** Views and their address paths; a device page is `devices/<id>`, its other views `devices/<id>/<view>`. */
const PATHS: Record<string, string> = {
  Devices: 'devices', Batteries: 'devices/batteries', 'Left network': 'devices/left', 'Interview failed': 'devices/interview-failed', 'Removed devices': 'devices/removed',
  Networks: 'networks', 'Host stack': 'host-stack', Groups: 'groups', Scenes: 'groups/scenes', Bindings: 'groups/direct-control',
  'Supported devices': 'supported', Profiles: 'supported/profiles',
  Diagnostics: 'diagnostics', Activity: 'diagnostics/live', Operations: 'diagnostics/operations', Logs: 'diagnostics/logs', Traffic: 'diagnostics/traffic', Configuration: 'configuration', Connectors: 'configuration/connectors', Settings: 'settings',
};
// Earlier addresses of views that moved into sections still open them.
const VIEWS: Record<string, string> = {...Object.fromEntries(Object.entries(PATHS).map(([view, path]) => [path, view])), activity: 'Activity', 'activity/operations': 'Operations', operations: 'Operations', scenes: 'Scenes', bindings: 'Bindings', connectors: 'Connectors'};
/** Inner views of Networks, addressed as `networks/<view>`; `setup` is the guided first network. */
const NETWORK_VIEWS = ['coordinators', 'channels', 'touchlink', 'setup'];
/** Views of a device page; Overview is the page's own address. */
export const DEVICE_VIEWS = ['overview', 'settings', 'maintenance', 'advanced', 'support'] as const;
export type DeviceView = typeof DEVICE_VIEWS[number];
// Device and network IDs are UUIDs (the mock uses short IDs); anything else is not a device page.
const ID = /^[A-Za-z0-9-]{1,64}$/;

export type Route = {tab: string; device: string | null; deviceView: DeviceView; networkView: string; params: URLSearchParams};

function split(hash = location.hash): {path: string; params: URLSearchParams} {
  const value = hash.replace(/^#\/?/, ''), mark = value.indexOf('?');
  return mark < 0 ? {path: value, params: new URLSearchParams()} : {path: value.slice(0, mark), params: new URLSearchParams(value.slice(mark + 1))};
}
/** The view the address names; an unknown address is All devices. */
export function readRoute(): Route {
  const {path, params} = split();
  const parts = path.split('/').filter(Boolean).map(decodeURIComponent);
  const exact = VIEWS[parts.join('/')];
  if (exact) return {tab: exact, device: null, deviceView: 'overview', networkView: 'networks', params};
  // A device page's unknown view is its Overview; `devices/left/…` and the like are not devices.
  if (parts[0] === 'devices' && (parts.length === 2 || parts.length === 3) && ID.test(parts[1]) && !VIEWS[`devices/${parts[1]}`])
    return {tab: 'Devices', device: parts[1], deviceView: DEVICE_VIEWS.find(view => view === parts[2]) ?? 'overview', networkView: 'networks', params};
  if (parts[0] === 'networks' && NETWORK_VIEWS.includes(parts[1])) return {tab: 'Networks', device: null, deviceView: 'overview', networkView: parts[1], params};
  return {tab: 'Devices', device: null, deviceView: 'overview', networkView: 'networks', params};
}
function hashOf(tab: string, device: string | null, deviceView: DeviceView, networkView: string, params: URLSearchParams) {
  let path = PATHS[tab] ?? 'devices';
  if (tab === 'Devices' && device) path = `devices/${encodeURIComponent(device)}${deviceView === 'overview' ? '' : `/${deviceView}`}`;
  if (tab === 'Networks' && NETWORK_VIEWS.includes(networkView)) path = `networks/${networkView}`;
  const query = params.toString();
  return `#/${path}${query ? `?${query}` : ''}`;
}
// The address this page last wrote or followed. A back or forward step changes the address before
// its popstate event arrives; until the page has followed that step it must not write the address,
// or it would push the view it is leaving and drop the forward entries.
let followed = location.hash;
/** The page now shows the view of the current address. */
export function addressFollowed() { followed = location.hash; }
/** The address moved by a history step the page has not followed yet. */
export const addressAhead = () => location.hash !== followed;
/** Show a view in the address: a new history entry when the view changes, filters kept only
 * when they belong to it (the caller passes them). */
export function showRoute(tab: string, device: string | null, deviceView: DeviceView, networkView: string, params: URLSearchParams = new URLSearchParams()) {
  const next = hashOf(tab, device, deviceView, networkView, params);
  if (next !== location.hash) history.pushState(null, '', next);
  followed = location.hash;
}
/** Change a view's filters in place, without a history entry. Empty values are dropped. */
export function setRouteParams(values: Record<string, string>) {
  const {path, params} = split();
  for (const [key, value] of Object.entries(values)) if (value) params.set(key, value); else params.delete(key);
  const query = params.toString(), next = `#/${path || 'devices'}${query ? `?${query}` : ''}`;
  if (next !== location.hash) history.replaceState(null, '', next);
  followed = location.hash;
}
/** One filter value from the address. */
export const routeParam = (name: string) => split().params.get(name) ?? '';
