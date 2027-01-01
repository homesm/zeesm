import {useEffect, useState} from 'preact/hooks';
import {api, type Json} from './api';
import {formatDate, formatRelative, t, tn} from './i18n';

type Act = (target: Json, action: string, args: Json, revision?: string) => Promise<boolean>;

/** A timeout in words: whole days or hours, otherwise its days, hours and minutes. */
export function timeoutText(seconds: number) {
  if (seconds % 86400 === 0) return tn(seconds / 86400, '{count} day', '{count} days');
  if (seconds % 3600 === 0) return tn(seconds / 3600, '{count} hour', '{count} hours');
  const [days, hours, minutes] = [Math.floor(seconds / 86400), Math.floor(seconds % 86400 / 3600), Math.round(seconds % 3600 / 60)];
  return [days ? tn(days, '{count} day', '{count} days') : '', hours ? tn(hours, '{count} hour', '{count} hours') : '',
    minutes || (!days && !hours) ? tn(minutes, '{count} minute', '{count} minutes') : ''].filter(Boolean).join(' ');
}
/** How a device last came back on the air. */
export const rejoinText = (kind: string) => ({
  announce: t('It announced itself again'),
  new_address: t('It announced itself with a new network address'),
  secured_rejoin: t('It rejoined with the network key it holds'),
  trust_center_rejoin: t('It rejoined and received the network key again'),
} as Record<string, string>)[kind] ?? kind;
/** The availability rule the device follows, in one sentence. */
export function ruleText(rule: Json) {
  if (!rule.tracked) return t('Never marked offline for being silent.');
  const after = timeoutText(rule.timeout_seconds);
  return rule.ping ? t('Offline after {time} without a frame; the gateway reads it once before then.', {time: after}) : t('Offline after {time} without a frame; the gateway does not read it.', {time: after});
}

/** The longest timeout of its own a device may have: 7 days. */
const LONGEST = 604800;
/** A timeout as days, hours and minutes, or empty fields when there is none. */
const parts = (seconds?: number): string[] => seconds == null ? ['', '', '']
  : [Math.floor(seconds / 86400), Math.floor(seconds % 86400 / 3600), Math.round(seconds % 3600 / 60)].map(String);
// The device's own availability settings; a setting left on "Gateway setting" follows the
// gateway's [availability] section. The rule in force is read from the signal record when the
// view opens and after each change.
export function DeviceAvailability({resource, canManage, canConfigure, act}: {resource: Json; canManage: boolean; canConfigure: boolean; act: Act}) {
  const own: Json = resource.availability_settings ?? {};
  const choice = (value: boolean | undefined) => value === undefined ? 'gateway' : value ? 'yes' : 'no';
  const [tracked, setTracked] = useState(choice(own.tracked)), [ping, setPing] = useState(choice(own.ping));
  const [custom, setCustom] = useState(own.timeout_seconds != null), [duration, setDuration] = useState(parts(own.timeout_seconds));
  const [rule, setRule] = useState<Json | null>(null), [busy, setBusy] = useState(false), [error, setError] = useState('');
  useEffect(() => {
    const own: Json = resource.availability_settings ?? {};
    setTracked(choice(own.tracked)); setPing(choice(own.ping)); setCustom(own.timeout_seconds != null);
    setDuration(parts(own.timeout_seconds as number | undefined));
    const controller = new AbortController();
    api(`resources/${resource.id}/signal`, {signal: controller.signal}).then(signal => setRule(signal)).catch(cause => { if (!controller.signal.aborted) setError((cause as Error).message); });
    return () => controller.abort();
  }, [resource.id, resource.revision]);
  // Days, hours and minutes add up to the timeout; an empty field counts as none. Each field is
  // held within what keeps the total at most 7 days, so the form never holds a longer one.
  const [days, hours, minutes] = duration.map(part => Number(part || 0));
  const seconds = days * 86400 + hours * 3600 + minutes * 60;
  const valid = !custom || (seconds >= 60 && seconds <= LONGEST);
  const most = [LONGEST / 86400, days >= LONGEST / 86400 ? 0 : 23, days >= LONGEST / 86400 ? 0 : 59];
  function change(index: number, text: string) {
    setDuration(old => {
      const next = [...old];
      next[index] = text === '' ? '' : String(Math.min(most[index], Math.max(0, Math.floor(Number(text) || 0))));
      // Seven days leave no room for hours or minutes.
      if (index === 0 && Number(next[0]) >= LONGEST / 86400) { next[1] = next[1] && '0'; next[2] = next[2] && '0'; }
      return next;
    });
  }
  const value = (selected: string) => selected === 'gateway' ? null : selected === 'yes';
  async function save(event: Event) {
    event.preventDefault(); setBusy(true);
    try { await act({kind: 'resource', id: resource.id}, 'device.availability.set', {tracked: value(tracked), timeout_seconds: custom ? seconds : null, ping: value(ping)}, resource.revision); }
    finally { setBusy(false); }
  }
  const effective = rule?.availability, rejoin = rule?.last_rejoin;
  return <section class="device-availability" aria-label={t('Availability')}>
    <h2>{t('Availability')}</h2>
    {error && <p class="error" role="alert">{error}</p>}
    {effective && <p role="status">{ruleText(effective)} {effective.own_settings ? t('This device has its own settings.') : t('This device follows the gateway setting.')}</p>}
    {rejoin && <p class="muted">{t('Last rejoined {time}: {how}.', {time: formatRelative(Math.min(Date.parse(rejoin.at), Date.now())), how: rejoinText(rejoin.kind)})} <time dateTime={rejoin.at}>{formatDate(rejoin.at)}</time></p>}
    {canManage && <form onSubmit={event => void save(event)}><fieldset disabled={busy}>
      <label>{t('Mark offline when silent')}<select value={tracked} onChange={event => setTracked(event.currentTarget.value)}>
        <option value="gateway">{t('Gateway setting')}</option><option value="yes">{t('Yes')}</option><option value="no">{t('No, never')}</option></select></label>
      {canConfigure && <a class="field-link" href="#/configuration?section=devices">{t('Change gateway settings')}</a>}
      <label class="check"><input type="checkbox" checked={custom} onChange={event => setCustom(event.currentTarget.checked)}/>{t('Use its own timeout')}</label>
      {custom && <div class="timeout-fields" role="group" aria-label={t('Offline after')}><span>{t('Offline after')}</span><div class="inline-fields">
        {[t('days'), t('hours'), t('minutes')].map((unit, index) => <label key={index}>{unit}<input type="number" min={0} max={most[index]} step={1} value={duration[index]} placeholder="0" onInput={event => change(index, event.currentTarget.value)}/></label>)}
      </div></div>}
      {custom && !valid && <p class="error" role="alert">{t('Choose from 1 minute to 7 days.')}</p>}
      <label>{t('Read the device before it times out')}<select value={ping} onChange={event => setPing(event.currentTarget.value)}>
        <option value="gateway">{t('Gateway setting (mains-powered devices only)')}</option><option value="yes">{t('Yes')}</option><option value="no">{t('No')}</option></select></label>
      <p class="hint">{t('A battery device sleeps and does not answer; choose Yes only for a device that listens all the time.')}</p>
      <button disabled={busy || !valid}>{busy ? t('Saving…') : t('Save availability')}</button>
    </fieldset></form>}
  </section>;
}
