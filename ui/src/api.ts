import {cacheBytes} from './cache';
import {t} from './i18n';
export type Json = Record<string, any>;
export type Api = (path: string, options?: RequestInit) => Promise<any>;
let csrf = '';
type PendingCommand = {body: string; uncertain?: boolean; promise?: Promise<Json>};
const pendingCommands = new Map<string, PendingCommand>();
export function setCsrf(value: string) {
  if (csrf !== value) pendingCommands.clear();
  csrf = value;
}
export class ApiError extends Error {
  constructor(public status: number, message: string, public code?: string) { super(message); }
}
export const api: Api = async (path, options = {}) => {
  const response = await fetch(`/api/v1/${path}`, {
    ...options,
    headers: {'Content-Type': 'application/json', ...(csrf ? {'X-CSRF-Token': csrf} : {}), ...options.headers},
  });
  if (!response.ok) {
    if (response.status === 401 && csrf) window.dispatchEvent(new Event('zeesm-session-expired'));
    const value = await response.json().catch(() => ({message: response.statusText}));
    throw new ApiError(response.status, value.message || String(response.status), value.code);
  }
  return response.status === 204 ? null : response.json();
};

/** The objects of a newline-delimited JSON answer, each as soon as its line arrives. */
export async function* lines(path: string, options: RequestInit = {}): AsyncGenerator<Json> {
  const response = await fetch(`/api/v1/${path}`, {
    ...options,
    headers: {'Content-Type': 'application/json', ...(csrf ? {'X-CSRF-Token': csrf} : {}), ...options.headers},
  });
  if (!response.ok) {
    if (response.status === 401 && csrf) window.dispatchEvent(new Event('zeesm-session-expired'));
    const value = await response.json().catch(() => ({message: response.statusText}));
    throw new ApiError(response.status, value.message || String(response.status), value.code);
  }
  if (!response.body) return;
  const reader = response.body.pipeThrough(new TextDecoderStream()).getReader();
  let text = '';
  for (;;) {
    const {value, done} = await reader.read();
    if (value) text += value;
    let end;
    while ((end = text.indexOf('\n')) >= 0) {
      const line = text.slice(0, end).trim();
      text = text.slice(end + 1);
      if (line) yield JSON.parse(line);
    }
    if (done) break;
  }
  if (text.trim()) yield JSON.parse(text);
}

// Finish each pagination lease, keeping only the most recent 250 operations.
// Fetch on navigation, never on a timer or for a background screen.
export async function collection(path: 'operations' | 'profiles', signal: AbortSignal): Promise<Json[]> {
  let items: Json[] = [], cursor: string | null = null;
  do {
    const page = await api(`${path}?limit=250${cursor ? `&cursor=${encodeURIComponent(cursor)}` : ''}`, {signal});
    items.push(...page.items);
    if (path === 'operations') items = items.sort((a, b) => b.updated_at.localeCompare(a.updated_at)).slice(0, 250);
    let bytes = 0;
    items = items.filter(item => {
      bytes += cacheBytes(item);
      if (path === 'profiles' && bytes > 16 * 1024 * 1024) throw Error(t('The profile view exceeds the browser data budget.'));
      return path !== 'operations' || bytes <= 4 * 1024 * 1024;
    });
    if (items.length > 10000) throw Error(t('This view exceeds the browser inventory limit. Narrow the API query.'));
    cursor = page.next_cursor;
    if (cursor) await new Promise<void>((resolve, reject) => {
      const abort = () => { clearTimeout(timer); reject(signal.reason); };
      const timer = window.setTimeout(() => { signal.removeEventListener('abort', abort); resolve(); }, 75);
      signal.addEventListener('abort', abort, {once: true});
      if (signal.aborted) abort();
    });
  } while (cursor);
  return items;
}

/** Follows an accepted operation to its outcome: reads its record until it is no longer queued
 * or running, for at most its deadline and five seconds more. */
export async function settled(receipt: Json, timeout_ms: number, signal?: AbortSignal): Promise<Json> {
  const until = Date.now() + timeout_ms + 5000;
  let operation = receipt;
  while (['queued', 'running'].includes(operation.status)) {
    if (Date.now() >= until) throw Error(t('The operation remains pending. Check Operations before sending it again.'));
    await new Promise(resolve => setTimeout(resolve, 300));
    operation = await api(`operations/${receipt.operation_id}`, {signal});
  }
  return operation;
}

// Request IDs this browser submitted. Completion notices are shown only for them, so
// automatic background work (setup, snapshots) cannot replace the outcome a person is
// waiting for; it stays visible in Operations. Bounded to the 64 most recent IDs.
const ownRequests = new Set<string>();
export function submittedHere(requestId: string) { return ownRequests.has(requestId); }
// Targets this browser sent a command to, and when: the change that follows is the person's own
// doing and needs no notification. Bounded to the 64 most recent targets.
const ownTargets = new Map<string, number>();
export function commandedHere(id: string, withinMs: number) { return (ownTargets.get(id) ?? 0) > Date.now() - withinMs; }
function commanded(id: string) {
  ownTargets.delete(id); ownTargets.set(id, Date.now());
  if (ownTargets.size > 64) ownTargets.delete(ownTargets.keys().next().value!);
}
function remember(requestId: string) {
  ownRequests.add(requestId);
  if (ownRequests.size > 64) ownRequests.delete(ownRequests.values().next().value!);
}

// Settings, catalog and network-removal changes wait while a network starts or stops, or while
// other settings are being saved; the form keeps its busy state and retries for a bounded time.
// Any request also waits while its network's backup or channel scan runs, and while a network
// stored on disk waits for other settings work to finish before it loads.
const settingsAction = (action: string) => action.startsWith('configuration.') || action.startsWith('catalog.') || action === 'network.remove';
const waitCodes = new Set(['network_transition_conflict', 'configuration_in_progress', 'network_maintenance', 'network_saved_busy']);
const anyAction = new Set(['network_maintenance', 'network_saved_busy']);
export async function command(target: Json, action: string, args: Json, revision?: string, timeout_ms = 30000): Promise<Json> {
  const until = Date.now() + 30000;
  for (;;) {
    try { return await send(target, action, args, revision, timeout_ms); }
    catch (error) {
      if (!(error instanceof ApiError) || !waitCodes.has(error.code || '') || !settingsAction(action) && !anyAction.has(error.code || '')) throw error;
      if (Date.now() >= until) throw error.code === 'network_maintenance' ? error : Error(t('A network is still starting or stopping, or other settings are being saved. Try again when that has finished.'));
      await new Promise(resolve => setTimeout(resolve, 1000));
    }
  }
}
function send(target: Json, action: string, args: Json, revision?: string, timeout_ms = 30000): Promise<Json> {
  const intent = {target, action, arguments: args, timeout_ms,
    ...(revision ? {expected_revision: revision} : {})};
  const key = JSON.stringify(intent);
  let entry = pendingCommands.get(key);
  if (entry?.promise) return entry.promise;
  if (!entry) {
    const requestId = crypto.randomUUID(); remember(requestId); commanded(String(target.id));
    const body = JSON.stringify({request_id: requestId,
      admit_before: new Date(Date.now() + 30000).toISOString(), ...intent});
    // Retain only unresolved envelopes, with conservative string-byte accounting.
    const bytes = [...pendingCommands].reduce((sum, [key, value]) => sum + 3 * (key.length + value.body.length) + 256, 0);
    if (pendingCommands.size >= 8 || bytes + 3 * (key.length + body.length) + 256 > 1024 * 1024) {
      return Promise.reject(Error(t('The browser has reached its unresolved command limit. Retry unchanged requests or review Operations before reloading.')));
    }
    entry = {body}; pendingCommands.set(key, entry);
  }
  const current = entry;
  const remove = () => { if (pendingCommands.get(key) === current) pendingCommands.delete(key); };
  current.promise = api('operations', {method: 'POST', body: current.body, signal: AbortSignal.timeout(10000)})
    .then(accepted => { remove(); return accepted; })
    .catch(error => {
      if (error instanceof ApiError && error.status < 500 && error.status !== 408) {
        // A later denial cannot resolve an earlier missing receipt. Keep that
        // original identity even if authorization or availability changes.
        if (!current.uncertain) remove();
        throw error;
      }
      current.uncertain = true;
      throw Error(t('The gateway did not confirm receipt. Retry unchanged values to check the same request. Review Operations before changing values or reloading.'));
    })
    .finally(() => { current.promise = undefined; });
  return current.promise;
}
