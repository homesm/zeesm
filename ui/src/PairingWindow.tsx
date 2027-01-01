import {useEffect, useState} from 'preact/hooks';
import {api, type Json} from './api';
import {t, formatDate} from './i18n';

/** Seconds left of a network's pairing window by this browser's clock; 0 when it is closed. */
export const pairingLeft = (network: Json, now: number) => network.permit_join_until ? Math.max(0, Math.ceil((Date.parse(network.permit_join_until) - now) / 1000)) : 0;
/** Seconds as minutes and seconds, such as 3:07. */
export const pairingClock = (seconds: number) => `${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, '0')}`;

/** The pairing window in plain words: where it is open, until when and the time left, which
 * counts down once a second while it is open. */
export default function PairingWindow({network}: {network: Json}) {
  const via = network.permit_join_scope === 'router' ? network.permit_join_via : null;
  const [name, setName] = useState('');
  const [now, setNow] = useState(Date.now());
  useEffect(() => {
    const controller = new AbortController();
    setName('');
    if (via) api(`resources/${encodeURIComponent(via)}`, {signal: controller.signal}).then(r => setName(String(r?.name || ''))).catch(() => undefined);
    return () => controller.abort();
  }, [via]);
  const until = network.permit_join_until;
  const seconds = pairingLeft(network, now);
  useEffect(() => {
    if (!until) return;
    setNow(Date.now());
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, [until]);
  if (!until || seconds <= 0) return <>{t('Closed')}</>;
  const time = formatDate(until, 'time');
  const where = network.permit_join_scope === 'router' ? (name ? t('Open through {name} until {time}', {name, time}) : t('Open through the chosen device until {time}', {time}))
    : network.permit_join_scope === 'coordinator' ? t('Open on the coordinator only until {time}', {time})
    : t('Open on the whole network until {time}', {time});
  return <>{where} <span class="pairing-left" role="timer">{t('({time} left)', {time: pairingClock(seconds)})}</span></>;
}
