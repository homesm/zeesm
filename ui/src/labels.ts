import {t} from './i18n';
import type {Json} from './api';

// Display labels for status values the gateway reports. The value itself stays the
// API contract; unknown values are shown as received.
export function statusLabel(value: string): string {
  const labels: Record<string, string> = {
    online: t('online'), offline: t('offline'), unavailable: t('unavailable'), unknown: t('unknown'),
    ready: t('ready'), stopped: t('stopped'), startup: t('starting'), recovering: t('recovering'), degraded: t('degraded'), disconnected: t('disconnected'),
    queued: t('queued'), running: t('running'), succeeded: t('succeeded'), failed: t('failed'), cancelled: t('cancelled'), expired: t('expired'),
    pending: t('pending'), confirmed: t('confirmed'), unconfirmed: t('unconfirmed'), removed: t('removed'), orphaned: t('orphaned'), not_transmitted: t('not transmitted'),
    partial: t('partial'), drifted: t('lost on the device'), reapplying: t('putting back'), reapplied: t('put back'), left_on_device: t('left on a removed device'),
    installed: t('installed'), available: t('available'), removing: t('removing'),
  };
  return labels[value] ?? value;
}

/** The change or check sent on this group, scene or binding that has not finished yet. The gateway
 * refuses another one meanwhile, so its card says what runs and offers no other change until the
 * gateway reports the outcome. */
export function pendingWork(operations: Json[], kind: string, id: string): Json | undefined {
  return operations.find(operation => operation.target?.kind === kind && operation.target?.id === id && ['queued', 'running'].includes(operation.status) && !/\.(switch|level|color)\.|\.recall$/.test(String(operation.action)));
}

// The Zigbee generation a network runs as. The gateway derives it from the coordinator
// firmware, so it is unknown before the radio was reached and for firmware that does not
// establish it.
export function zigbeeVersionLabel(network: Json): string {
  // Zigbee 4.0 as well where the radio firmware or zeesm's own stack runs its key negotiation.
  if (network.zigbee_version === '3.0') return network.zigbee4_keys ? t('Zigbee 3.0, Zigbee 4.0') : t('Zigbee 3.0');
  if (network.zigbee_version === 'pre-3.0') return t('Zigbee PRO, before Zigbee 3.0');
  return network.firmware ? t('Not determined for this firmware') : t('Unknown');
}

// The Zigbee generation of a device's stack, from the stack compliance revision in its node
// descriptor: revision 23 is Zigbee PRO 2023, the stack of Zigbee 4.0 devices; 21 and 22 are
// the Zigbee 3.0 stacks; stacks before revision 21 report 0.
export function deviceZigbeeLabel(node: {stack_revision: number} | undefined): string {
  if (!node) return t('Unknown. Re-interview the device to read it.');
  const revision = node.stack_revision;
  if (revision === 23) return t('Zigbee 4.0 (Zigbee PRO 2023)');
  if (revision === 22) return t('Zigbee 3.0 (Zigbee PRO 2017)');
  if (revision === 21) return t('Zigbee 3.0 (Zigbee PRO 2015)');
  if (revision === 0) return t('Not reported, usually a stack older than Zigbee 3.0');
  return t('Zigbee PRO revision {revision}', {revision});
}

// Network states in plain words: "ready" means zeesm holds the coordinator session and
// the network is operating; the value itself stays the API contract.
export function networkStateLabel(value: string): string {
  const labels: Record<string, string> = {
    ready: t('Running'), stopping: t('Stopping'), stopped: t('Stopped'), startup: t('Starting'), recovering: t('Resuming'),
    disconnected: t('Coordinator unreachable'), degraded: t('Needs attention'),
  };
  return labels[value] ?? value;
}

// Status badge colours shared by every page: success is green, warning amber (work in
// progress), danger red (failed or unreachable), and no tone neutral grey. The status class
// adds a dot in the badge's colour; the colours come from the style variables.
export type Tone = 'success' | 'warning' | 'danger' | '';
export const statusClass = (tone: Tone) => tone ? `badge status ${tone}` : 'badge status';

// Running is green; starting, stopping and resuming amber; stopped grey. An unreachable
// coordinator, and a network that lost coordinator input or found another coordinator, is red.
export function networkStateTone(value: string): Tone {
  if (value === 'ready') return 'success';
  if (value === 'startup' || value === 'stopping' || value === 'recovering') return 'warning';
  if (value === 'disconnected' || value === 'degraded') return 'danger';
  return '';
}
