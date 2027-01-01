import {useEffect, useState} from 'preact/hooks';
import type {Json} from './api';
import {t} from './i18n';
import OpenPairing, {LONGEST} from './OpenPairing';
import {pairingClock as clock, pairingLeft as left} from './PairingWindow';

type Act = (target: Json, action: string, args: Json, revision?: string) => Promise<boolean>;

/** Pairing on the device list, per created network: buttons that open it for 1, 2 or 4 minutes,
 * or, while it is open, the time left, a button that opens a fresh window of the length chosen
 * last (4 minutes when this page opened none) and a button that closes it. A window is never
 * opened again by itself. With one network chosen, only that network. Without permission to
 * manage networks, only open windows are shown. */
export default function NetworkPairing({networks, value, canManage, act}: {networks: Json[]; value: string; canManage: boolean; act: Act}) {
  const [now, setNow] = useState(Date.now());
  const [chosen, setChosen] = useState<Record<string, number>>({});
  const shown = networks.filter(network => network.coordinator_identity && (!value || network.id === value))
    .sort((a, b) => String(a.name).localeCompare(String(b.name)) || String(a.id).localeCompare(String(b.id)));
  const open = shown.some(network => left(network, now) > 0);
  // The countdown ticks once a second while a window is open, from the current time at once.
  useEffect(() => {
    if (!open) return;
    setNow(Date.now());
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, [open]);
  const listed = canManage ? shown : shown.filter(network => left(network, now) > 0);
  if (!listed.length) return null;
  const permit = (network: Json, seconds: number) => {
    if (seconds > 0) setChosen(previous => ({...previous, [network.id]: seconds}));
    return act({kind: 'network', id: network.id}, 'network.permit_join', {seconds});
  };
  return <div class="chip-row network-pairing">
    <span class="chip-heading" aria-hidden="true">{t('Pairing')}</span>
    <div class="pairing-list" role="group" aria-label={t('Pairing')}>
      {listed.map(network => {
        const seconds = left(network, now), name = String(network.name);
        return <div key={network.id} class="pairing-network">
          {seconds > 0 ? <>
            <span class="open-pairing-label">{name}</span>
            <span class="pairing-left" role="timer" aria-label={t('Pairing on {network} is open for {time} more', {network: name, time: clock(seconds)})}><i class="state-dot success" aria-hidden="true"/>{t('Open, {time} left', {time: clock(seconds)})}</span>
            {canManage && <button type="button" aria-label={t('Open pairing on {network} again', {network: name})} onClick={() => void permit(network, chosen[network.id] ?? LONGEST)}>{t('Open again')}</button>}
            {canManage && <button type="button" aria-label={t('Close pairing on {network}', {network: name})} onClick={() => void permit(network, 0)}>{t('Close')}</button>}
          </> : <OpenPairing network={name} primary={false} disabled={network.state !== 'ready'} open={seconds => void permit(network, seconds)}/>}
        </div>;
      })}
    </div>
  </div>;
}
