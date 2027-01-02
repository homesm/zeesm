import {useEffect, useState} from 'preact/hooks';
import {api, command, type Json} from './api';
import {t, tn} from './i18n';
import {settings} from './networkSettings';

// ZigbeeHostStack: whether radios may use it, and the settings that apply to every network
// that runs on it. A radio's driver, connection, channel and power stay in Networks.

type Host = {enabled: boolean; require_install_codes: boolean; allow_unsecured_rejoins: boolean; max_direct_children: number; csma_backoffs: number; frame_retries: number; cca_threshold_dbm: number | null};
const DEFAULTS: Host = {enabled: false, require_install_codes: false, allow_unsecured_rejoins: false, max_direct_children: 64, csma_backoffs: 4, frame_retries: 3, cca_threshold_dbm: null};
const read = (value: Json | undefined): Host => ({...DEFAULTS, ...(value ?? {}), cca_threshold_dbm: value?.cca_threshold_dbm ?? null});
const same = (a: Host, b: Host) => JSON.stringify(a) === JSON.stringify(b);

function NumberField({label, help, value, min, max, onChange}: {label: string; help: string; value: number; min: number; max: number; onChange: (v: number) => void}) {
  return <div class="settings-field"><label>{label}<div class="settings-number"><input type="number" min={min} max={max} value={value} onInput={e => onChange(Number(e.currentTarget.value))}/><span>{t('Allowed {min} to {max}', {min, max})}</span></div></label><small>{help}</small></div>;
}

/** The two ways a network can run, in plain words. */
function Explainer() {
  return <div class="host-modes">
    <div class="host-mode"><h3>{t('Usual way: the network lives in the radio')}</h3>
      <p>{t('The radio’s own firmware (for example EmberZNet or Z-Stack) runs the Zigbee network: it remembers the devices and their keys and finds the way to each one. zeesm tells the radio what to do.')}</p>
      <p class="muted">{t('Works with most Zigbee coordinators. Nothing to change here.')}</p></div>
    <div class="host-mode chosen"><h3>{t('ZigbeeHostStack: the network lives in zeesm')}</h3>
      <p>{t('The radio only sends and receives, like an antenna. The Zigbee network itself runs in zeesm on this computer. The radio needs OpenThread RCP firmware for this, which many Zigbee sticks can be flashed with.')}</p>
      <ul>
        <li>{t('zeesm runs the whole network, so it improves with zeesm updates, not radio firmware updates.')}</li>
        <li>{t('The network’s tables are kept in this computer’s memory and on its disk instead of in the radio.')}</li>
        <li>{t('Keep the radio on USB or a wired network connection; a Wi-Fi link can drop frames.')}</li>
        <li>{t('When zeesm is stopped, the coordinator stops too. Routers keep passing messages among themselves.')}</li>
      </ul></div>
  </div>;
}

export default function HostStack({networks, operations, openNetworks, openCoordinators}: {networks: Json[]; operations: Json[]; openNetworks: () => void; openCoordinators: () => void}) {
  const [current, setCurrent] = useState<Json | null>(null), [draft, setDraft] = useState<Host>(DEFAULTS), [error, setError] = useState('');
  const [receipt, setReceipt] = useState<Json | null>(null), [busy, setBusy] = useState(false), [notice, setNotice] = useState('');
  // Read again whenever a settings change finishes.
  const revision = operations.filter(o => o.action.startsWith('configuration.') && o.status === 'succeeded').map(o => o.operation_id).join(',');
  useEffect(() => {
    const controller = new AbortController();
    api('configuration', {signal: controller.signal}).then(value => { setCurrent(value); setDraft(read(value.configuration.host_stack)); }).catch(e => { if (!controller.signal.aborted) setError(e.message); });
    return () => controller.abort();
  }, [revision]);
  const operation = receipt && (operations.find(o => o.operation_id === receipt.operation_id) || receipt);
  useEffect(() => {
    if (!operation || ['queued', 'running'].includes(operation.status)) return;
    setBusy(false); setReceipt(null);
    if (operation.status === 'succeeded') setNotice(t('Settings saved. They apply when a network on ZigbeeHostStack starts.'));
    else setError(operation.error?.message || t('The settings were not saved.'));
  }, [operation?.status]);
  if (!current) return <p role="status">{error || t('Loading…')}</p>;
  if (!current.network_options?.drivers?.some((d: Json) => d.id === 'zhs' && d.compiled)) return <section class="panel"><h2>{t('ZigbeeHostStack')}</h2><p>{t('This zeesm build does not include ZigbeeHostStack.')}</p></section>;
  const saved = read(current.configuration.host_stack), value = settings(current.configuration);
  // Radios that use the host stack, with the network each one runs.
  const radios = (value.coordinators as Json[]).flatMap(c => (c.radios as Json[]).filter(r => r.backend === 'zhs').map(r => ({
    name: c.radios.length > 1 && r.name ? `${c.name} · ${r.name}` : String(c.name),
    network: (value.networks as Json[]).find(n => n.coordinator_id === r.id),
  })));
  const records = networks.filter(n => radios.some(r => r.network?.id === n.id));
  const running = records.filter(n => n.state !== 'stopped');
  const noThreshold = records.filter(n => n.state === 'ready' && n.capabilities && n.capabilities.cca_threshold_dbm == null).map(n => n.name);
  const locked = running.length > 0 || busy;
  const set = (part: Partial<Host>) => { setDraft({...draft, ...part}); setNotice(''); setError(''); };

  async function save(patch: Partial<Host>) {
    setBusy(true); setError(''); setNotice('');
    try {
      const body = {settings: {...value, host_stack: patch}, base_revision: current!.revision, base_fingerprint: current!.fingerprint};
      const review = await api('configuration/networks/review', {method: 'POST', body: JSON.stringify(body)});
      if (!review.valid) throw new Error(review.errors.map((e: Json) => e.message).join(' '));
      setReceipt(await command({kind: 'service', id: 'daemon'}, 'configuration.networks.set', {settings: body.settings}, current!.revision));
    } catch (e) { setBusy(false); setError((e as Error).message); }
  }
  // Everything but the switch, which saves on its own.
  const {enabled: _enabled, ...patch} = draft;

  return <section class="host-stack" aria-label={t('Host stack')}>
    <div class="panel host-intro">
      <div class="host-heading"><h2>{t('ZigbeeHostStack')}</h2>
        <label class="check-label" title={saved.enabled && radios.length ? tn(radios.length, 'In use by {count} radio. Change its driver in Networks → Coordinators before turning it off.', 'In use by {count} radios. Change their driver in Networks → Coordinators before turning it off.') : undefined}>
          <input type="checkbox" role="switch" checked={saved.enabled} disabled={busy || saved.enabled && radios.length > 0} onChange={e => void save({enabled: e.currentTarget.checked})}/>{t('Allow ZigbeeHostStack')}</label></div>
      <p>{t('There are two ways to run a Zigbee network with zeesm. Most people use the usual way and never need this page.')}</p>
      <Explainer/>
      {saved.enabled ? <p class="host-used">{radios.length
        ? t('Used by {radios}.', {radios: radios.map(r => r.network ? t('{radio} (runs {network})', {radio: r.name, network: r.network.name}) : r.name).join(', ')})
        : t('No radio uses ZigbeeHostStack yet.')} <button type="button" class="link" onClick={openCoordinators}>{t('Add or change radios in Networks → Coordinators')}</button></p>
        : <p class="muted">{t('Turned off: radios cannot use ZigbeeHostStack, and it uses no memory or processing.')}</p>}
    </div>
    {saved.enabled && <section class="panel host-settings" aria-label={t('ZigbeeHostStack settings')}>
      <div class="host-heading"><h3>{t('ZigbeeHostStack settings')}</h3></div>
      {running.length > 0 && <div class="notice" role="note"><p>{tn(running.length, '{networks} runs on ZigbeeHostStack. Stop it in Networks to change these settings; they apply when it starts again.', '{networks} run on ZigbeeHostStack. Stop them in Networks to change these settings; they apply when they start again.', {networks: running.map(n => n.name).join(', ')})}</p>
        <button type="button" onClick={openNetworks}>{t('Open Networks')}</button></div>}
      <p class="field-help">{records.length
        ? t('These apply to every network that runs on ZigbeeHostStack ({networks}), when it starts. Each radio’s connection, channel and transmit power are set in Networks.', {networks: records.map(n => n.name).join(', ')})
        : t('These apply to every network that runs on ZigbeeHostStack, when it starts. Each radio’s connection, channel and transmit power are set in Networks.')}</p>
      <fieldset class="settings-section" disabled={locked}><legend>{t('Joining and security')}</legend>
        <label class="check-label"><input type="checkbox" checked={draft.require_install_codes} onChange={e => set({require_install_codes: e.currentTarget.checked})}/>{t('Require an install code for every new device')}</label>
        <small class="field-help">{t('Devices can join only with the code printed on them, entered in Pair with a code. Devices without a code cannot join. Devices already in the network stay.')}</small>
        <label class="check-label"><input type="checkbox" checked={draft.allow_unsecured_rejoins} onChange={e => set({allow_unsecured_rejoins: e.currentTarget.checked})}/>{t('Allow devices to rejoin without their own key')}</label>
        {draft.allow_unsecured_rejoins ? <small class="warning">{t('Less secure: during such a rejoin the network key is protected only by a publicly known key, so anyone listening nearby can read it. Turn it on only for old devices that lose their key.')}</small>
          : <small class="field-help">{t('Off: a device without its own key can rejoin this way only while pairing is open. Devices paired with an install code always can.')}</small>}
        <NumberField label={t('Most battery devices directly on a coordinator')} help={t('Per network; others connect through routers. Devices already connected keep their place.')} value={draft.max_direct_children} min={1} max={64} onChange={v => set({max_direct_children: v})}/>
      </fieldset>
      <details class="settings-section host-advanced"><summary>{t('Sending frames (advanced)')}</summary>
        <fieldset class="host-plain" disabled={locked}>
          <p class="field-help">{t('Change these only for a busy or noisy radio environment; the defaults suit most homes.')}</p>
          <NumberField label={t('Channel access attempts (CSMA backoffs)')} help={t('How often a radio waits and listens again when the channel is busy before giving up on a frame. Default 4.')} value={draft.csma_backoffs} min={0} max={5} onChange={v => set({csma_backoffs: v})}/>
          <NumberField label={t('Frame retries')} help={t('How often an unacknowledged frame is sent again. More retries deliver more on weak links but use more airtime. Default 3.')} value={draft.frame_retries} min={0} max={7} onChange={v => set({frame_retries: v})}/>
          <div class="settings-field"><label class="check-label"><input type="checkbox" checked={draft.cca_threshold_dbm !== null} onChange={e => set({cca_threshold_dbm: e.currentTarget.checked ? -75 : null})}/>{t('Set the busy-channel threshold (CCA)')}</label>
            <div class="settings-number"><input type="number" aria-label={t('Busy-channel threshold')} min={-110} max={-30} value={draft.cca_threshold_dbm ?? -75} disabled={draft.cca_threshold_dbm === null} onInput={e => set({cca_threshold_dbm: Number(e.currentTarget.value)})}/><span>dBm</span><span>{t('Allowed {min} to {max}', {min: -110, max: -30})}</span></div>
            <small>{t('A radio treats the channel as busy above this level. Raise it if frames fail with “channel access failure” in a noisy place. Off: each radio keeps its firmware’s own threshold.')}</small>
            {noThreshold.length > 0 && <small class="warning">{t('The radio firmware of {networks} reports no threshold; its own default applies there.', {networks: noThreshold.join(', ')})}</small>}</div>
        </fieldset>
      </details>
      <div class="actions"><button class="primary" disabled={locked || same({...draft, enabled: saved.enabled}, saved)} onClick={() => void save(patch)}>{t('Save settings')}</button>
        <button disabled={locked || same({...DEFAULTS, enabled: draft.enabled}, draft)} onClick={() => set({...DEFAULTS, enabled: draft.enabled})}>{t('Restore defaults')}</button></div>
      {busy && <p role="status">{t('Saving settings.')}</p>}
    </section>}
    {error && <p role="alert" class="error">{error}</p>}
    {notice && <p role="status">{notice}</p>}
  </section>;
}
