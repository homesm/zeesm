import {lazy, Suspense} from 'preact/compat';
import {useEffect, useState} from 'preact/hooks';
import {api, setCsrf, type Json} from './api';
import {appearanceStyles, setAppearance, type Mode} from './appearance';
import {t} from './i18n';
import {CATEGORIES, NOTIFY_DEVICES, NOTIFY_NETWORKS, useSettings, type Category, type Level, type NotificationSettings, type Presentation} from './appSettings';
import {openAccessWarning, signInError} from './SignIn';

const Credentials = lazy(() => import('./Credentials')), Updates = lazy(() => import('./Updates'));

function BrowserAccess({onAccess}: {onAccess: (open: boolean) => void}) {
  const [open, setOpen] = useState<boolean | null>(null), [makeOpen, setMakeOpen] = useState(false);
  const [current, setCurrent] = useState(''), [next, setNext] = useState(''), [confirm, setConfirm] = useState('');
  const [busy, setBusy] = useState(false), [error, setError] = useState(''), [notice, setNotice] = useState('');
  useEffect(() => { api('session/setup').then(value => setOpen(!!value.open_access)).catch(e => setError(e.message)); }, []);
  async function change(event: Event) {
    event.preventDefault(); setError(''); setNotice('');
    if (!makeOpen && next !== confirm) { setError(t('The passwords do not match.')); return; }
    setBusy(true);
    try {
      const body = {...(open ? {} : {current_password: current}), ...(makeOpen ? {open_access: true} : {new_password: next})};
      const session = await api('session/password/change', {method: 'POST', body: JSON.stringify(body)});
      // This browser keeps a fresh session; other browser sessions end.
      if (session?.csrf_token) setCsrf(session.csrf_token);
      setCurrent(''); setNext(''); setConfirm(''); setMakeOpen(false); setOpen(makeOpen); onAccess(makeOpen);
      setNotice(makeOpen ? t('Open access is on. Anyone who can reach this gateway has full control.') : open ? t('Password sign-in is on.') : t('Password changed. Other browser sessions that used the old password are signed out.'));
    } catch (error) { setError(signInError(error, 'password')); } finally { setBusy(false); }
  }
  if (open === null) return <section class="panel"><p role="status">{error || t('Loading…')}</p></section>;
  return <section class="panel" aria-labelledby="password-heading">
    <h2 id="password-heading">{t('Administrator password')}</h2>
    {open ? <p class="warning">{t('Password sign-in is off. Anyone who can reach this gateway has full control.')}</p>
      : <p>{t('The administrator signs in to this web UI with this password. If it is lost, run {command} on the gateway host to choose a new one.', {command: 'zeesm admin setup-code'})}</p>}
    <form class="management-form access-form" onSubmit={change}><fieldset disabled={busy}>
      <input type="text" name="username" value="admin" autoComplete="username" hidden readOnly/>
      {!open && <label>{t('Current password')}<input type="password" value={current} onInput={event => setCurrent(event.currentTarget.value)} autoComplete="current-password" maxLength={128} required/></label>}
      {!makeOpen && <>
        <label>{t('New password')}<input type="password" value={next} onInput={event => setNext(event.currentTarget.value)} autoComplete="new-password" minLength={10} maxLength={128} required/></label>
        <label>{t('Confirm password')}<input type="password" value={confirm} onInput={event => setConfirm(event.currentTarget.value)} autoComplete="new-password" minLength={10} maxLength={128} required/></label>
        <p class="hint">{t('Use {min} to {max} characters.', {min: 10, max: 128})}</p>
      </>}
      {!open && <label class="check open-access"><input type="checkbox" checked={makeOpen} onChange={event => setMakeOpen(event.currentTarget.checked)}/>{t('Turn off password sign-in')}</label>}
      {makeOpen && <p class="warning" role="note">{openAccessWarning()}</p>}
      <button class="primary">{busy ? t('Saving…') : open ? t('Turn on password sign-in') : makeOpen ? t('Turn on open access') : t('Change password')}</button>
    </fieldset></form>
    {error && <p class="error" role="alert">{error}</p>}{notice && <p role="status">{notice}</p>}
  </section>;
}

const styleName = (id: string) => ({classic: t('Standard'), contrast: t('High contrast'), compact: t('Compact'), 'home-assistant': t('Home Assistant style'), zigbee2mqtt: t('Zigbee2MQTT style')} as Record<string, string>)[id] ?? id.replace(/-/g, ' ');
const styleHint = (id: string) => ({classic: t('The usual zeesm look.'), contrast: t('Stronger text, borders and focus outlines for easier reading.'), compact: t('Smaller text and spacing, so more fits on the screen.'), 'home-assistant': t('Rounded raised cards and light-blue accents, similar to Home Assistant.'), zigbee2mqtt: t('A dark navigation bar, bordered cards and blue buttons, similar to Zigbee2MQTT.')} as Record<string, string>)[id] ?? '';

/** Light or dark and a style, saved with the person's settings for every browser they use. */
function Appearance() {
  const {settings, update} = useSettings(), choice = settings.appearance;
  const styles = appearanceStyles();
  function change(mode: Mode, style: string) { setAppearance(mode, style); update(old => ({...old, appearance: {mode, style}})); }
  const modes: [Mode, string][] = [['system', t('Match this device')], ['light', t('Light')], ['dark', t('Dark')]];
  return <section class="panel appearance" aria-labelledby="appearance-heading">
    <h2 id="appearance-heading">{t('Appearance')}</h2>
    <p>{t('Choose how zeesm looks. Your choice is saved with your settings and applies in every browser you sign in to.')}</p>
    <fieldset class="appearance-modes"><legend>{t('Light or dark')}</legend>
      {modes.map(([mode, label]) => <label key={mode} class="check"><input type="radio" name="appearance-mode" value={mode} checked={choice.mode === mode} onChange={() => change(mode, choice.style)}/>{label}</label>)}
    </fieldset>
    <p class="hint">{t('Match this device follows the light or dark setting of your computer, phone or browser.')}</p>
    {styles.length > 1 && <label class="appearance-style">{t('Style')}<select value={choice.style} onChange={event => change(choice.mode, event.currentTarget.value)}>{styles.map(id => <option key={id} value={id}>{styleName(id)}</option>)}</select></label>}
    {styleHint(choice.style) && <p class="hint">{styleHint(choice.style)}</p>}
  </section>;
}

const presentationLabel = (value: Presentation) => ({mixed: t('Cards for important changes, highlights for the rest'), cards: t('Cards for every change'), panel: t('Live panel only'), highlights: t('Highlights only'), off: t('Off')} as Record<Presentation, string>)[value];
const presentationHint = (value: Presentation) => ({mixed: t('Important changes slide in as cards. Other changes light up the device where it is shown and add to the count on the bell.'), cards: t('Every change slides in as a card. In busy networks the cards are summed up as a count.'), panel: t('Changes collect in the live panel, which the bell opens. Nothing slides in.'), highlights: t('Changes light up the device where it is shown and add to the count on the bell. Nothing slides in.'), off: t('No notifications. This page does not follow device changes for them.')} as Record<Presentation, string>)[value];
const categoryLabel = (value: Category) => ({switches: t('Switches, plugs and lights'), buttons: t('Buttons and remotes'), doors_motion: t('Doors, motion and alarms'), sensors: t('Sensor readings'), command_failures: t('Commands that failed'), network: t('Network status')} as Record<Category, string>)[value];
const levelLabel = (value: Level) => ({important: t('Important'), normal: t('Normal'), off: t('Off')} as Record<Level, string>)[value];

/** A short list of devices with a picker to add one more. */
function DeviceChoice({label, ids, resources, other, onChange}: {label: string; ids: string[]; resources: Json[]; other: string[]; onChange: (ids: string[]) => void}) {
  const names = new Map(resources.map(resource => [resource.id as string, resource.name as string]));
  const choices = resources.filter(resource => !ids.includes(resource.id) && !other.includes(resource.id)).sort((a, b) => a.name.localeCompare(b.name));
  return <div class="device-choice"><span>{label}</span>
    {ids.length > 0 && <ul class="chip-list">{ids.map(id => <li key={id}>{names.get(id) ?? t('Removed device')}<button type="button" class="notification-dismiss" aria-label={t('Remove {name}', {name: names.get(id) ?? id})} onClick={() => onChange(ids.filter(item => item !== id))}>×</button></li>)}</ul>}
    {ids.length < NOTIFY_DEVICES && choices.length > 0 && <select aria-label={label} value="" onChange={event => { const id = event.currentTarget.value; if (id) onChange([...ids, id]); }}><option value="">{t('Add a device…')}</option>{choices.map(resource => <option key={resource.id} value={resource.id}>{resource.name}</option>)}</select>}
  </div>;
}

/** What the live notifications show and how; saved with the person's settings. */
function Notifications({networks, resources}: {networks: Json[]; resources: Json[]}) {
  const {settings, update} = useSettings(), chosen = settings.notifications;
  const change = (next: Partial<NotificationSettings>) => update(old => ({...old, notifications: {...old.notifications, ...next}}));
  const presentations: Presentation[] = ['mixed', 'cards', 'panel', 'highlights', 'off'];
  return <section class="panel notification-settings" aria-labelledby="notifications-heading">
    <h2 id="notifications-heading">{t('Notifications')}</h2>
    <p>{t('While zeesm is open, it can tell you what your devices do. Notifications stay in this page and are not kept after it closes.')}</p>
    <fieldset><legend>{t('How to show them')}</legend>
      {presentations.map(value => <label key={value} class="check"><input type="radio" name="notification-presentation" value={value} checked={chosen.presentation === value} onChange={() => change({presentation: value})}/>{presentationLabel(value)}</label>)}
    </fieldset>
    <p class="hint">{presentationHint(chosen.presentation)}</p>
    {chosen.presentation !== 'off' && <>
      <fieldset class="notification-categories"><legend>{t('What to show')}</legend>
        {CATEGORIES.map(category => <label key={category}>{categoryLabel(category)}<select value={chosen.categories[category]} onChange={event => change({categories: {...chosen.categories, [category]: event.currentTarget.value as Level}})}>{(['important', 'normal', 'off'] as Level[]).map(level => <option key={level} value={level}>{levelLabel(level)}</option>)}</select></label>)}
      </fieldset>
      <p class="hint">{t('Important changes show as cards when cards are on. Normal changes light up the device and add to the count on the bell.')}</p>
      <DeviceChoice label={t('Always important')} ids={chosen.always} resources={resources} other={chosen.never} onChange={always => change({always})}/>
      <DeviceChoice label={t('Never notify about')} ids={chosen.never} resources={resources} other={chosen.always} onChange={never => change({never})}/>
      {networks.length > 1 && <fieldset><legend>{t('Networks')}</legend>
        <p class="hint">{t('With none chosen, every network notifies.')}</p>
        {networks.slice(0, NOTIFY_NETWORKS).map(network => <label key={network.id} class="check"><input type="checkbox" checked={chosen.networks.includes(network.id)} onChange={event => change({networks: event.currentTarget.checked ? [...chosen.networks, network.id] : chosen.networks.filter(id => id !== network.id)})}/>{network.name}</label>)}
      </fieldset>}
    </>}
  </section>;
}

export default function Settings({admin, reader, networks, resources, onAccess}: {admin: boolean; reader: boolean; networks: Json[]; resources: Json[]; onAccess: (open: boolean) => void}) {
  return <div class="settings">
    <Appearance/>
    {reader && <Notifications networks={networks} resources={resources}/>}
    {admin && <Suspense fallback={null}><Updates/></Suspense>}
    {admin && <BrowserAccess onAccess={onAccess}/>}
    {admin && <section aria-labelledby="integrations-heading">
      <h2 id="integrations-heading">{t('Integrations')}</h2>
      <p>{t('API credentials let scripts, MCP clients and other integrations use the gateway with only the access they need.')}</p>
      <Suspense fallback={<p role="status">{t('Loading view…')}</p>}><Credentials networks={networks}/></Suspense>
    </section>}
  </div>;
}
