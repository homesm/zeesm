import {t, tn} from './i18n';

/** Pairing windows offered, in minutes: 4 minutes stays within Zigbee's 254-second window. */
const MINUTES = [1, 2, 4];
/** The longest window offered, in seconds. */
export const LONGEST = MINUTES[MINUTES.length - 1] * 60;

/** "Open pairing" with one square button per window length; each opens pairing for that long.
 * With `network`, its name labels the buttons instead, where a heading already says Pairing. */
export default function OpenPairing({disabled, primary, open, network}: {disabled: boolean; primary: boolean; open: (seconds: number) => void; network?: string}) {
  return <span class="open-pairing" role="group" aria-label={network ? t('Open pairing on {network}', {network}) : t('Open pairing')}>
    <span class="open-pairing-label" aria-hidden="true">{network ?? t('Open pairing')}</span>
    {MINUTES.map(minutes => <button key={minutes} class={primary ? 'primary' : ''} disabled={disabled}
      aria-label={tn(minutes, 'Open pairing for {count} minute', 'Open pairing for {count} minutes')}
      onClick={() => open(minutes * 60)}>{t('{count}m', {count: minutes})}</button>)}
  </span>;
}
