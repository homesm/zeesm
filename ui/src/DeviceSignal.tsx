import {useEffect, useRef, useState} from 'preact/hooks';
import {api, type Json} from './api';
import {formatDate, formatRelative, t} from './i18n';
import {rejoinText, ruleText} from './DeviceAvailability';

const ratings = (): Record<string, string> => ({exceptional: t('Exceptional'), good: t('Good'), fair: t('Fair'), weak: t('Weak'), unknown: t('Unknown')});

// Read when the page opens and when Refresh is pressed; no timer polls the gateway.
export function DeviceSignal({resource, act}: {resource: Json; act: (target: Json, action: string, args: Json) => Promise<boolean>}) {
  const [signal, setSignal] = useState<Json | null>(null), [identify, setIdentify] = useState<Json | null>(null);
  const [busy, setBusy] = useState(false), [sending, setSending] = useState(false), [error, setError] = useState('');
  const current = useRef<AbortController | null>(null);
  async function load() {
    current.current?.abort();
    const controller = new AbortController(); current.current = controller;
    setBusy(true); setError('');
    try {
      const [value, actions] = await Promise.all([api(`resources/${resource.id}/signal`, {signal: controller.signal}), api(`actions?target_kind=resource&target_id=${resource.id}`, {signal: controller.signal})]);
      if (controller.signal.aborted) return;
      setSignal(value); setIdentify(actions.items.find((item: Json) => item.action === 'device.identify') || null);
    } catch (cause) { if (!controller.signal.aborted) setError((cause as Error).message); }
    finally { if (!controller.signal.aborted) setBusy(false); }
  }
  useEffect(() => { void load(); return () => current.current?.abort(); }, [resource.id]);
  async function sendIdentify() {
    setSending(true);
    try { await act({kind: 'resource', id: resource.id}, 'device.identify', {identify_time: 10}); }
    finally { setSending(false); }
  }
  const heard: string | null = signal?.last_heard_at ?? null, reported = signal?.reported_by_backend;
  const numbers = signal ? [typeof signal.lqi === 'number' ? t('LQI {lqi} of 255', {lqi: signal.lqi}) : '', typeof signal.rssi === 'number' ? t('RSSI {rssi} dBm', {rssi: signal.rssi}) : ''].filter(Boolean).join(' · ') : '';
  return <section class="device-signal" aria-label={t('Signal and last contact')}>
    <h2>{t('Signal and last contact')}</h2>
    {error && <p class="error" role="alert">{error}</p>}
    {!signal ? !error && <p role="status">{t('Loading signal…')}</p> : <dl>
      <dt>{t('Last heard')}</dt>
      <dd>{heard ? <time dateTime={heard} title={formatDate(heard)}>{formatRelative(Math.min(Date.parse(heard), Date.now()))}</time> : t('Not heard since the gateway started')}</dd>
      <dt>{t('Signal')}</dt>
      <dd><span class={`signal-rating ${signal.quality}`}>{ratings()[signal.quality] ?? t('Unknown')}</span>{numbers && <small class="signal-numbers">{numbers}</small>}</dd>
      {signal.last_rejoin && <><dt>{t('Last rejoined')}</dt><dd><time dateTime={signal.last_rejoin.at} title={formatDate(signal.last_rejoin.at)}>{formatRelative(Math.min(Date.parse(signal.last_rejoin.at), Date.now()))}</time><small class="signal-numbers">{rejoinText(signal.last_rejoin.kind)}</small></dd></>}
      {signal.availability && <><dt>{t('Availability')}</dt><dd>{ruleText(signal.availability)}</dd></>}
    </dl>}
    {signal && !reported?.lqi && !reported?.rssi && <p class="hint">{t('This coordinator does not report signal strength.')}</p>}
    <p class="hint">{t('The signal shown is for the last step to the gateway. A device that reaches the gateway through another device shows the strength of that final link.')}</p>
    <div class="actions">
      <button disabled={busy} onClick={() => void load()}>{busy ? t('Refreshing…') : t('Refresh signal')}</button>
      {identify && <button disabled={sending || identify.available === false} onClick={() => void sendIdentify()}>{t('Identify')}</button>}
    </div>
    {identify && <p class="hint">{t('Makes the device blink or beep for 10 seconds so you can find it.')}</p>}
  </section>;
}
