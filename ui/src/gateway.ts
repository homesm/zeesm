import {useEffect, useRef, useState} from 'preact/hooks';
import {collection, submittedHere, type Json} from './api';
import {BoundedMap, cacheBytes} from './cache';
import {t} from './i18n';

export type Filter = {kinds: string[]; resources?: string[]; networks?: string[]};
type ChannelName = 'inventory' | 'readings' | 'activity' | 'notifications';
const collections = ['resources', 'networks', 'groups', 'bindings', 'scenes', 'operations'] as const;
type Collection = typeof collections[number];
/** When a device was last heard, and the last-hop reception of a frame (from the snapshot). */
export type Seen = {at: string; lqi?: number | null; rssi?: number | null; quality?: string};
/** One entry of the Activity view: a compact copy of a change, or a marker where activity is missing. */
export type ActivityRow = {id: string; at: string; kind: 'state' | 'event' | 'operation' | 'network' | 'gap'; target: string; data: Json};
/** What the Activity view shows: kinds of change, optionally one network or one device, and whether it is paused. */
export type ActivitySettings = {kinds: string[]; network: string; device: string; paused: boolean};
type View = Record<Collection, Json[]> & {observations: Json; actions: Json; seen: Record<string, Seen>; deviceEvents: Json[]; eventGap: boolean; activity: ActivityRow[]; tab: string; ready: boolean; connection: string; error: string; notice: string};
type Snapshot = Record<string, any>;
type Channel = {desired: Filter | null; signature: string; requested: string; pending?: string; sid?: string; snapshot?: Snapshot; bytes: number; timeout?: number};
const empty = (): View => ({resources: [], networks: [], groups: [], bindings: [], scenes: [], operations: [], observations: {}, actions: {}, seen: {}, deviceEvents: [], eventGap: false, activity: [], tab: '', ready: false, connection: 'Disconnected', error: '', notice: ''});
/** The Activity view keeps at most this many entries and bytes in the browser, newest last. */
export const ACTIVITY_ROWS = 500, ACTIVITY_BYTES = 512 * 1024;
/** The kinds of change the Activity view can show: reports, events, commands and network status. */
export const ACTIVITY_KINDS = ['state', 'event', 'operation', 'network'];
type LogRequest = {after: string; epoch: string; level: string; network?: string};
/** One daemon log line as the gateway serves it. */
export type LogLine = {seq: string; at: string; level: string; target: string; network: string | null; message: string; truncated: boolean};
export type LogUpdate = {items: LogLine[]; gap: boolean; dropped: string; network_dropped: string | null} | {error: string};
type LogFollow = {request: LogRequest; handler: (update: LogUpdate) => void; pending?: string; sid?: string};

export function viewFilter(tab: string): Filter {
  const kinds = ['network', 'network.removed', 'operation']; // The shell displays readiness and command outcomes.
  // Activity names devices from the inventory; its own changes come on a separate live channel.
  // Traffic counts the chosen network's devices for its memory estimate.
  if (['Devices', 'Left network', 'Interview failed', 'Groups', 'Bindings', 'Scenes', 'Activity', 'Traffic'].includes(tab)) kinds.push('resource.upsert', 'resource.removed');
  if (['Groups', 'Bindings', 'Scenes'].includes(tab)) kinds.push('group.upsert', 'group.removed');
  if (tab === 'Bindings') kinds.push('binding.upsert', 'binding.removed');
  if (tab === 'Scenes') kinds.push('scene.upsert', 'scene.removed');
  if (tab === 'Networks') kinds.push('radio_check'); // Firmware check progress on the Coordinators view.
  return {kinds};
}

/** The live activity filter: only on the Activity view, never with a snapshot. */
export function activityFilter(tab: string, settings: ActivitySettings): Filter | null {
  if (tab !== 'Activity' || settings.paused || !settings.kinds.length) return null;
  return {kinds: [...settings.kinds].sort(), ...(settings.network ? {networks: [settings.network]} : {}), ...(settings.device ? {resources: [settings.device]} : {})};
}

// One connection, replaceable subscriptions (inventory, the viewport's readings and, on the
// Activity view only, a live feed without a snapshot), normalized metadata, and only the
// current viewport's readings. Render notifications coalesce, outcomes do not.
class Gateway {
  private metadataBudget = {used: 0, limit: 16 * 1024 * 1024};
  private maps = Object.fromEntries(collections.map(key => [key, new BoundedMap(key === 'operations' ? {used: 0, limit: 4 * 1024 * 1024} : this.metadataBudget)])) as Record<Collection, BoundedMap>;
  private readings = new BoundedMap({used: 0, limit: 4 * 1024 * 1024});
  // Latest action of each event component in view: what a button or sensor last did, and when.
  private actions = new BoundedMap({used: 0, limit: 512 * 1024});
  // When each device in view was last heard: from the snapshot, then from every reading or action.
  private seen = new Map<string, Seen>();
  private view = empty();
  private dirty = new Set<Collection>();
  private stateDirty = false;
  private frame?: number;
  private socket?: WebSocket;
  private retry?: number;
  private disposed = false;
  private sequence = 0;
  private channels: Record<ChannelName, Channel> = {
    inventory: {desired: null, signature: '', requested: '', bytes: 0},
    readings: {desired: null, signature: '', requested: '', bytes: 0},
    activity: {desired: null, signature: '', requested: '', bytes: 0},
    notifications: {desired: null, signature: '', requested: '', bytes: 0},
  };
  // The feed's filter while it is shown, paused or not, and the last change it received: a
  // resumed or reconnected feed continues from there.
  private activityKey = '';
  private activityCursor?: Json;
  private activityBytes = 0;
  private activitySequence = 0;
  private logs?: LogFollow;
  // A follow request the view gave up before its reply: the gateway follows for it until it is
  // unfollowed, so its reply ends that subscription, and the next request waits for the reply.
  private logOrphan?: string;
  constructor(private publish: (view: View) => void) {}
  start() { document.addEventListener('visibilitychange', this.visibility); this.connect(); }
  stop() {
    this.disposed = true;
    document.removeEventListener('visibilitychange', this.visibility);
    clearTimeout(this.retry);
    cancelAnimationFrame(this.frame!);
    Object.values(this.channels).forEach(c => clearTimeout(c.timeout));
    this.socket?.close();
  }
  private visibility = () => {
    if (document.hidden) {
      clearTimeout(this.retry); this.socket?.close(); this.view.connection = 'Paused'; this.emit();
    } else this.connect();
  };
  configure(tab: string, resources: string[], activity: ActivitySettings, notifications: Filter | null) {
    this.view.tab = tab; this.emit();
    this.desire('inventory', viewFilter(tab));
    // Notifications follow every page; they start live after each (re)connection.
    this.desire('notifications', notifications);
    this.desire('readings', ['Devices', 'Left network'].includes(tab) && resources.length ? {kinds: ['state', 'event'], resources: [...new Set(resources)].sort()} : null);
    // Another filter or leaving the view starts the feed afresh; pausing keeps what it shows.
    const key = tab === 'Activity' ? JSON.stringify(activityFilter(tab, {...activity, paused: false})) : '';
    if (key !== this.activityKey) {
      this.activityKey = key; this.activityCursor = undefined; this.activityBytes = 0;
      this.view.activity = []; this.emit();
    }
    this.desire('activity', activityFilter(tab, activity));
  }
  /** Follow new daemon log lines on this connection; returns the function that stops it. */
  followLogs(request: LogRequest, handler: (update: LogUpdate) => void) {
    this.unfollowLogs();
    const entry: LogFollow = {request: {...request}, handler};
    this.logs = entry; this.sendLogFollow();
    return () => { if (this.logs === entry) this.unfollowLogs(); };
  }
  private sendLogFollow() {
    const logs = this.logs;
    if (!logs || this.socket?.readyState !== WebSocket.OPEN || logs.pending || logs.sid || this.logOrphan) return;
    logs.pending = `logs:${++this.sequence}`;
    this.send('logs.follow', logs.request, logs.pending);
  }
  private unfollowLogs() {
    const logs = this.logs; this.logs = undefined;
    if (logs?.pending) this.logOrphan = logs.pending;
    else if (logs?.sid && this.socket?.readyState === WebSocket.OPEN) this.send('logs.unfollow', {subscription_id: logs.sid}, `logs:${++this.sequence}`);
  }
  private desire(name: ChannelName, desired: Filter | null) {
    const channel = this.channels[name], signature = JSON.stringify(desired);
    if (channel.signature === signature) return;
    channel.desired = desired; channel.signature = signature;
    if (name === 'inventory') {
      this.view.ready = false;
      for (const key of ['resources', 'groups', 'bindings', 'scenes'] as const) {
        if (!desired?.kinds.includes(`${key === 'resources' ? 'resource' : key.slice(0, -1)}.upsert`)) {
          this.maps[key].clear(); this.dirty.add(key);
        }
      }
    } else if (name === 'readings') {
      // Retain overlapping readings, discard everything leaving the viewport.
      const components = new Set(resourcesFor(this.maps.resources, desired?.resources || []).flatMap(r => r.components.map((c: Json) => c.id)));
      for (const path of this.readings.keys()) if (!components.has(path.split('/')[0])) this.readings.delete(path);
      for (const id of this.actions.keys()) if (!components.has(id)) this.actions.delete(id);
      const kept = new Set(desired?.resources || []);
      for (const id of this.seen.keys()) if (!kept.has(id)) this.seen.delete(id);
      this.view.deviceEvents = this.view.deviceEvents.filter(event => components.has(event.target.id));
      this.stateDirty = true;
    }
    this.emit(); this.reconcile(name);
  }
  private connect() {
    if (this.disposed || this.socket && this.socket.readyState < WebSocket.CLOSING) return;
    // A page opened in a hidden tab waits for the tab to be shown, as a hidden page does.
    if (document.hidden) { this.view.connection = 'Paused'; this.emit(); return; }
    clearTimeout(this.retry);
    // A reconnection keeps the view's last inventory on screen, with the questions and drafts
    // open in it, until the new snapshot replaces its records; only a first connection and
    // another view's filter (`desire`) wait for a snapshot.
    this.view.connection = 'Connecting'; this.emit();
    const socket = new WebSocket(`${location.protocol === 'https:' ? 'wss' : 'ws'}://${location.host}/api/v1/ws`, 'zeesm.v1');
    this.socket = socket;
    for (const channel of Object.values(this.channels)) {
      clearTimeout(channel.timeout); channel.pending = undefined; channel.sid = undefined; channel.snapshot = undefined; channel.requested = '';
    }
    if (this.logs) { this.logs.pending = undefined; this.logs.sid = undefined; }
    this.logOrphan = undefined;
    socket.onopen = () => { if (this.socket === socket) { this.reconcile('inventory'); this.reconcile('readings'); this.reconcile('activity'); this.reconcile('notifications'); this.sendLogFollow(); } };
    socket.onmessage = ({data}) => {
      if (this.socket !== socket || this.disposed) return;
      try {
        if (typeof data !== 'string' || data.length > 256 * 1024) throw Error(t('The gateway exceeded its message budget.'));
        this.receive(JSON.parse(data), data.length);
      } catch (error) { this.view.error = String((error as Error).message); this.emit(); socket.close(); }
    };
    socket.onclose = () => {
      if (this.socket !== socket || this.disposed) return;
      this.socket = undefined;
      this.view.connection = document.hidden ? 'Paused' : 'Reconnecting';
      this.view.eventGap = true;
      for (const [path, value] of this.readings) this.readings.set(path, {...value, stale: true});
      this.stateDirty = true; this.emit();
      if (!document.hidden) this.retry = window.setTimeout(() => this.connect(), 1500);
    };
  }
  private send(method: string, params: Json, id: string) { this.socket!.send(JSON.stringify({jsonrpc: '2.0', id, method, params})); }
  private reconcile(name: ChannelName) {
    const channel = this.channels[name];
    if (this.socket?.readyState !== WebSocket.OPEN || channel.pending || channel.requested === channel.signature) return;
    if (channel.sid) this.send('stream.unsubscribe', {subscription_id: channel.sid}, `unsubscribe:${++this.sequence}`);
    channel.sid = undefined; channel.snapshot = undefined; channel.requested = channel.signature;
    if (!channel.desired) return;
    channel.pending = `${name}:${++this.sequence}`;
    // The feed takes no snapshot; it resumes from its last change when the gateway still holds it.
    const params = name === 'activity' ? {filter: channel.desired, snapshot: false, ...(this.activityCursor ? {after: this.activityCursor} : {})}
      : name === 'notifications' ? {filter: channel.desired, snapshot: false} : {filter: channel.desired};
    this.send('stream.subscribe', params, channel.pending);
    channel.timeout = window.setTimeout(() => { this.view.error = t('Gateway synchronization timed out.'); this.emit(); this.socket?.close(); }, 12000);
  }
  private receive(message: Json, bytes: number) {
    if (message.id && message.id === this.logOrphan) {
      this.logOrphan = undefined;
      if (message.result?.subscription_id) this.send('logs.unfollow', {subscription_id: message.result.subscription_id}, `logs:${++this.sequence}`);
      this.sendLogFollow();
      return;
    }
    const logs = this.logs;
    if (logs && (message.id ? message.id === logs.pending : message.method?.startsWith('logs.') && message.params?.subscription_id === logs.sid)) {
      if (message.id) {
        logs.pending = undefined;
        if (message.error) { this.logs = undefined; logs.handler({error: message.error.message || t('The gateway refused to follow its log.')}); }
        else logs.sid = message.result.subscription_id;
      } else if (message.method === 'logs.lines') {
        const items: LogLine[] = message.params.items;
        if (items.length) logs.request.after = items[items.length - 1].seq;
        logs.request.epoch = message.params.epoch;
        logs.handler({items, gap: message.params.gap, dropped: message.params.dropped, network_dropped: message.params.network_dropped ?? null});
      } else if (message.method === 'logs.closed') {
        this.logs = undefined; logs.handler({error: message.params.error?.message || t('The gateway stopped following its log.')});
      }
      return;
    }
    const entry = (Object.entries(this.channels) as [ChannelName, Channel][]).find(([, c]) => message.id ? c.pending === message.id : c.sid === message.params?.subscription_id);
    if (!entry) return;
    const [name, channel] = entry, current = channel.signature === channel.requested;
    if (message.id) {
      if (message.error) throw Error(message.error.message || t('Subscription refused.'));
      channel.sid = message.result.subscription_id;
      // A live feed has no snapshot to wait for.
      if (name === 'activity') {
        // A live start is where the feed continues from, even before its first change.
        if (message.result.mode === 'live' && current) this.activityCursor = message.result.at;
        clearTimeout(channel.timeout); channel.pending = undefined; this.reconcile(name);
      } else if (name === 'notifications') { clearTimeout(channel.timeout); channel.pending = undefined; this.reconcile(name); }
    } else if (message.method === 'stream.gap' && name === 'activity') {
      // History the feed resumed from was gone: mark the place, then continue live.
      // One marker for consecutive losses, such as an interrupted replay and the resumption after it.
      if (current && this.view.activity[this.view.activity.length - 1]?.kind !== 'gap') this.addActivity({id: `gap:${++this.activitySequence}`, at: new Date().toISOString(), kind: 'gap', target: '', data: {reason: message.params.reason}});
    } else if (message.method === 'stream.gap' && name === 'notifications') {
      // Notifications are news, not history: missed ones are not replayed.
    } else if (message.method === 'stream.gap') {
      throw Error(t('Connection history expired. Reconnecting for a fresh view.'));
    } else if (message.method === 'stream.snapshot.begin') {
      channel.bytes = 0; channel.snapshot = {resources: [], networks: [], groups: [], bindings: [], scenes: [], state: {}, actions: {}, seen: {}};
    } else if (message.method === 'stream.snapshot.page' && channel.snapshot) {
      channel.bytes += bytes;
      if (channel.bytes > (name === 'inventory' ? 16 : 4) * 1024 * 1024) throw Error(t('This view exceeds the browser snapshot budget.'));
      if (current) {
        for (const key of ['resources', 'networks', 'groups', 'bindings', 'scenes']) channel.snapshot[key].push(...message.params.data[key]);
        Object.assign(channel.snapshot.state, message.params.data.state);
        Object.assign(channel.snapshot.actions, message.params.data.actions || {});
        Object.assign(channel.snapshot.seen, message.params.data.seen || {});
      }
    } else if (message.method === 'stream.snapshot.end') {
      if (current && channel.snapshot) {
        if (name === 'inventory') {
          for (const key of ['resources', 'networks', 'groups', 'bindings', 'scenes'] as const) this.maps[key].clear();
          for (const key of ['resources', 'networks', 'groups', 'bindings', 'scenes'] as const) {
            for (const item of channel.snapshot[key]) this.maps[key].set(item.id, item);
            this.dirty.add(key);
          }
          this.view.ready = true; this.view.connection = 'Connected'; this.view.error = '';
        } else {
          this.readings.clear(); for (const [path, value] of Object.entries(channel.snapshot.state)) this.readings.set(path, value as Json);
          this.actions.clear(); for (const [id, value] of Object.entries(channel.snapshot.actions)) this.actions.set(id, value as Json);
          this.seen.clear(); for (const [id, value] of Object.entries(channel.snapshot.seen)) this.seen.set(id, value as Seen);
          this.stateDirty = true;
        }
        this.emit();
      }
      clearTimeout(channel.timeout); channel.pending = undefined; channel.snapshot = undefined;
      this.reconcile(name);
    } else if (message.method === 'stream.change' && current) {
      if (name === 'notifications') window.dispatchEvent(new CustomEvent('zeesm-notification', {detail: message.params.change}));
      else if (name === 'activity') this.activityChange(message.params.change); else this.change(message.params.change);
    }
  }
  // A compact copy of what each kind of change says, so the feed's budget holds entries, not records.
  private activityChange(change: Json) {
    this.activityCursor = change.cursor;
    const data = change.data, kind = change.kind;
    const compact = kind === 'state' ? {changes: (data.changes || []).slice(0, 4).map((item: Json) => ({path: item.path, value: item.observation?.value, quality: item.observation?.quality, stale: !!item.observation?.stale}))}
      : kind === 'event' ? {resource_id: data.resource_id, event: data.event, capability: data.capability, parameters: data.parameters}
      : kind === 'operation' ? {operation_id: data.operation_id, action: data.action, status: data.status, target: data.target, evidence: (data.evidence || []).map((item: Json) => ({kind: item.kind, confirmation: item.confirmation})), error: data.error?.message}
      : kind === 'network' ? {id: data.id, name: data.name, state: data.state} : null;
    if (!compact) return;
    this.addActivity({id: `${change.cursor.epoch}:${change.cursor.seq}`, at: change.observed_at || new Date().toISOString(), kind, target: change.target?.id || '', data: compact});
  }
  // Newest last; the oldest entries leave when either the entry or the byte bound is reached.
  private addActivity(row: ActivityRow) {
    const rows = [...this.view.activity, row];
    this.activityBytes += cacheBytes(row);
    while (rows.length > ACTIVITY_ROWS || this.activityBytes > ACTIVITY_BYTES) this.activityBytes -= cacheBytes(rows.shift());
    this.view.activity = rows; this.emit();
  }
  private change(change: Json) {
    const data = change.data;
    if (change.kind === 'state') {
      for (const item of data.changes) {
        this.readings.set(item.path, item.observation);
        const owner = this.componentOwner(item.path.split('/')[0]);
        if (owner && item.observation?.observed_at) this.heard(owner, item.observation.observed_at);
      }
      this.stateDirty = true;
    } else if (change.kind === 'event') {
      // Distinct sequence IDs preserve repeated presses even within one render.
      // The current view owns at most 100 events / 128 KiB; no persisted history.
      const events = [...this.view.deviceEvents, change].slice(-100);
      let bytes = 0, start = events.length;
      while (start > 0 && (bytes += cacheBytes(events[start - 1])) <= 128 * 1024) start--;
      this.view.deviceEvents = events.slice(start);
      if (data.event !== 'gap') {
        if (data.resource_id) this.heard(data.resource_id, change.observed_at || new Date().toISOString());
        const action = ['action', 'operation', 'state'].map(key => data.parameters?.[key]).find(value => typeof value === 'string');
        this.actions.set(change.target.id, {event: data.event, ...(action ? {action} : {}), observed_at: change.observed_at || new Date().toISOString()});
        this.stateDirty = true;
      }
    } else if (change.kind === 'operation') {
      this.operations([data]);
      // Loading a network from disk is part of opening it, not an outcome to report; a check
      // that changed nothing (`applied: false`) and a move awaiting review are shown in place.
      if (!['queued', 'running'].includes(data.status) && submittedHere(data.request_id) && data.action !== 'network.load' && data.result?.applied !== false && data.error?.code !== 'coordinator_not_blank' && data.error?.code !== 'radio_changed' && !(data.action === 'network.recover' && ['checkpoint_incomplete', 'firmware_changed', 'radio_type_changed'].includes(data.error?.code))) this.view.notice = outcomeText(data);
    } else if (change.kind === 'network') { this.maps.networks.set(data.id, data); this.dirty.add('networks'); }
    else if (change.kind === 'radio_check') { window.dispatchEvent(new CustomEvent('zeesm-radio-check', {detail: data})); return; }
    else if (change.kind === 'network.removed') {
      // Everything the network owned left with it; no per-record events follow.
      this.maps.networks.delete(data.id); this.dirty.add('networks');
      for (const key of ['resources', 'groups', 'bindings', 'scenes'] as const) {
        for (const [id, item] of [...this.maps[key]]) if (item.network_id === data.id) { this.maps[key].delete(id); this.dirty.add(key); }
      }
    }
    else {
      const [kind, verb] = change.kind.split('.'), key = `${kind}s` as Collection;
      if (!collections.includes(key)) return;
      if (verb === 'removed') this.maps[key].delete(data.id); else this.maps[key].set(data.id, data);
      this.dirty.add(key);
      if (kind === 'resource') {
        const components = new Set([...this.maps.resources.values()].flatMap(r => r.components.map((c: Json) => c.id)));
        for (const path of this.readings.keys()) if (!components.has(path.split('/')[0])) this.readings.delete(path);
        this.view.deviceEvents = this.view.deviceEvents.filter(event => components.has(event.target.id));
        this.stateDirty = true;
      }
    }
    this.emit();
  }
  // A reading or action moves the time; the reception stays the snapshot's until the next one.
  private heard(resource: string, at: string) {
    const old = this.seen.get(resource);
    if (!old || at > old.at) this.seen.set(resource, {...old, at});
  }
  private componentOwner(component: string): string | undefined {
    for (const id of this.channels.readings.desired?.resources || []) if (this.maps.resources.get(id)?.components.some((c: Json) => c.id === component)) return id;
    return undefined;
  }
  operations(items: Json[]) {
    const merged = new Map(this.maps.operations);
    for (const item of items) {
      const old = merged.get(item.operation_id);
      const rank = (status: string) => status === 'queued' ? 0 : status === 'running' ? 1 : 2;
      if (!old || old.updated_at < item.updated_at || old.updated_at === item.updated_at && rank(old.status) <= rank(item.status)) merged.set(item.operation_id, item);
    }
    const recent = [...merged.values()].sort((a, b) => b.updated_at.localeCompare(a.updated_at)).slice(0, 250);
    this.maps.operations.clear(); let bytes = 0;
    for (const item of recent) {
      bytes += cacheBytes(item, item.operation_id);
      if (bytes > 4 * 1024 * 1024) break;
      this.maps.operations.set(item.operation_id, item);
    }
    this.dirty.add('operations'); this.emit();
  }
  private emit() {
    if (this.disposed) return;
    // A hidden page gets no animation frames: publish at once, so it can show that it is paused.
    if (document.hidden) {
      if (this.frame) { cancelAnimationFrame(this.frame); this.frame = undefined; }
      this.flush(); return;
    }
    if (this.frame) return;
    this.frame = requestAnimationFrame(() => { this.frame = undefined; this.flush(); });
  }
  private flush() {
    for (const key of this.dirty) this.view[key] = [...this.maps[key].values()];
    this.dirty.clear();
    if (this.stateDirty) { this.view.observations = Object.fromEntries(this.readings); this.view.actions = Object.fromEntries(this.actions); this.view.seen = Object.fromEntries(this.seen); }
    this.stateDirty = false; this.publish({...this.view});
  }
}
// The outcome of a request sent from this page, in plain words; the screen that sent it says more.
function outcomeText(operation: Json): string {
  const said = operation.status === 'succeeded' ? t('Done.') : operation.status === 'cancelled' ? t('Cancelled.') : operation.status === 'expired' ? t('It expired before it ran.') : operation.status === 'unknown' ? t('Sent, but its outcome is unknown.') : t('It did not work.');
  return operation.error?.message ? `${said} ${operation.error.message}` : said;
}
function resourcesFor(resources: Map<string, Json>, ids: string[]) { return ids.flatMap(id => { const r = resources.get(id); return r ? [r] : []; }); }

// The connection the Logs view follows the daemon log on; one per signed-in page.
let active: Gateway | undefined;
/** Follow new daemon log lines from `request.after`; returns the function that stops following. */
export function followLogs(request: LogRequest, handler: (update: LogUpdate) => void): () => void {
  if (!active) { handler({error: t('Live updates are not connected.')}); return () => {}; }
  return active.followLogs(request, handler);
}

export function useGateway(enabled: boolean, tab: string, visible: string[], activity: ActivitySettings, notifications: Filter | null) {
  const [view, setView] = useState<View>(empty), gateway = useRef<Gateway>();
  const signature = [...visible].sort().join(','), feed = JSON.stringify(activity), notify = JSON.stringify(notifications);
  useEffect(() => {
    if (!enabled) { setView(empty()); return; }
    const client = new Gateway(setView); gateway.current = client; active = client; client.configure(tab, visible, activity, notifications); client.start();
    return () => { client.stop(); gateway.current = undefined; if (active === client) active = undefined; };
  }, [enabled]);
  useEffect(() => {
    // Coalesce scroll, resize and search changes before requesting a snapshot.
    const timer = window.setTimeout(() => gateway.current?.configure(tab, signature ? signature.split(',') : [], JSON.parse(feed), JSON.parse(notify)), 100);
    return () => clearTimeout(timer);
  }, [enabled, tab, signature, feed, notify]);
  useEffect(() => {
    if (!enabled || tab !== 'Operations' || view.connection !== 'Connected') return;
    const controller = new AbortController();
    collection('operations', controller.signal).then(items => { if (!controller.signal.aborted) gateway.current?.operations(items); }).catch(error => {
      if (!controller.signal.aborted) setView(old => ({...old, error: error.message}));
    });
    return () => controller.abort();
  }, [enabled, tab, view.connection]);
  return view;
}
