import type {Json} from './api';
import {t, tn} from './i18n';

// The gateway describes its settings (kinds, limits, defaults, restart needs) at
// /configuration/form; this view renders that description and edits the JSON draft.
export type Field = {path: string; kind: string; activation: 'live' | 'restart'; default?: unknown; options?: string[]; min?: number; max?: number; max_items?: number; max_length?: number; optional?: boolean; absolute?: boolean; available?: boolean};
export type FormDescription = {sections: {id: string; optional_group?: string; fields: Field[]}[]; elsewhere: {id: string; paths: string[]; available?: boolean}[]; fixed: string[]};

const sectionText = (id: string) => ({
  general: [t('General'), t('Basic settings for this gateway.')],
  devices: [t('Devices'), t('How zeesm notices offline devices and sets up new ones.')],
  backup: [t('Backups'), t('Automatic coordinator backups and encrypted backup exports.')],
  catalog: [t('Device support updates'), t('Where zeesm gets updates to its device support catalog.')],
} as Record<string, string[]>)[id] ?? [id, ''];
// Fields the gateway adds later still render, under their setting name.
export const fieldText = (path: string) => ({
  data_dir: [t('Data folder'), t('Folder on the gateway that holds the zeesm database. Change it only after moving the data there yourself.')],
  'availability.enabled': [t('Track device availability'), t('Show devices as offline when they stop responding.')],
  'availability.ping': [t('Check on mains-powered devices'), t('Send a short check to a quiet mains-powered device before showing it as offline. Battery devices are never woken.')],
  'availability.active_timeout_seconds': [t('Offline after (mains-powered)'), t('How long a mains-powered device can stay silent before it is shown as offline.')],
  'availability.passive_timeout_seconds': [t('Offline after (battery-powered)'), t('Battery devices report rarely, so they get a longer limit.')],
  'device_setup.enabled': [t('Set up new devices automatically'), t('After a device joins, configure its bindings and reporting from its device support profile.')],
  'device_setup.attempts': [t('Tries per setup step'), t('How many times each setup step is tried before it waits for the next interview.')],
  'ota.index_sources': [t('Firmware update lists'), t('Web addresses of the public firmware lists that Check for updates looks in, one per line. Leave empty to turn update checks off.')],
  'ota.image_hosts': [t('Allowed firmware servers'), t('Server names firmware may be downloaded from, one per line, such as raw.githubusercontent.com. Leave empty to allow the servers each list names. IKEA, SONOFF and LEDVANCE lists always use their own servers.')],
  'ota.local_directories': [t('Firmware folders on this gateway'), t('Folders on the gateway where you place Zigbee OTA files, one full location per line. Check for updates offers the newest matching file from these folders before it looks in the update lists. Leave empty to use only the update lists.')],
  'backup.automatic_refresh': [t('Back up coordinators automatically'), t('Keep a fresh copy of each coordinator’s network settings, updated after changes and on a schedule.')],
  'backup.refresh_interval_seconds': [t('Back up at least every'), t('A new backup is taken after this time even when nothing changed.')],
  'backup.recipients': [t('Backup export keys'), t('Public keys that can open exported backups, one per line. They start with age1. Never enter a private key here.')],
  'backup.restore_identity_file': [t('Restore key file'), t('Location of the private key file on the gateway, used to open uploaded backups. Enter only the file location; the key itself never goes in this form.')],
  'backup.mqtt_exports': [t('Allow backup exports over MQTT'), t('MQTT apps can ask for an encrypted backup export. Needs at least one backup export key.')],
  'backup.mqtt_snapshots': [t('Allow coordinator backups over MQTT'), t('MQTT apps can ask for a fresh coordinator backup.')],
  'backup.mqtt_recovery': [t('Allow Zigbee network recovery over MQTT'), t('MQTT apps can start a coordinator recovery from the saved backup.')],
  'catalog_repository.list_url': [t('Update address'), t('Web address of the package list that names the catalog updates. It ends with .json.')],
  development_catalog: [t('Catalog file for development'), t('Use a locally built catalog file instead of the built-in one. Leave empty for normal use.')],
} as Record<string, string[]>)[path] ?? [path, ''];
const elsewhereText = (id: string) => ({
  connectors: [t('Connections'), t('Native API, web page, MQTT, MCP and Home Assistant.')],
  networks: [t('Zigbee networks and coordinators'), t('Zigbee networks, coordinators and their radios.')],
  host_stack: [t('ZigbeeHostStack'), t('Whether radios may use ZigbeeHostStack, and its joining and radio settings.')],
} as Record<string, string[]>)[id] ?? [id, ''];
const openText = (id: string) => ({connectors: t('Open Connectors'), networks: t('Open Networks'), host_stack: t('Open Host stack')} as Record<string, string>)[id] ?? t('Open');
const groupText = (id: string) => ({catalog_repository: t('Receive device support updates')} as Record<string, string>)[id] ?? id;

/** A short readable form of a duration in seconds, such as "10 minutes" or "25 hours". */
export function duration(seconds: number) {
  if (seconds % 86400 === 0) return tn(seconds / 86400, '{count} day', '{count} days');
  if (seconds % 3600 === 0) return tn(seconds / 3600, '{count} hour', '{count} hours');
  if (seconds % 60 === 0) return tn(seconds / 60, '{count} minute', '{count} minutes');
  return tn(seconds, '{count} second', '{count} seconds');
}

export function read(settings: Json, path: string): unknown {
  return path.split('.').reduce<unknown>((value, key) => value && typeof value === 'object' ? (value as Json)[key] : undefined, settings);
}
function write(settings: Json, path: string, value: unknown): Json {
  const [key, ...rest] = path.split('.');
  const next = {...settings};
  if (rest.length) next[key] = write(next[key] && typeof next[key] === 'object' ? next[key] : {}, rest.join('.'), value);
  else if (value === undefined) delete next[key];
  else next[key] = value;
  return next;
}
/** Problems the form can see before asking the gateway: missing values and limits. */
export function problem(field: Field, value: unknown, raw?: string): string {
  // Raw text is kept for number fields that do not parse and for lists while they are edited.
  if (raw !== undefined && field.kind !== 'list') return t('Enter a whole number.');
  if (typeof value === 'number' && field.min !== undefined && field.max !== undefined && (value < field.min || value > field.max))
    return field.kind === 'seconds' ? t('Choose from {min} to {max}.', {min: duration(field.min), max: duration(field.max)}) : t('Choose from {min} to {max}.', {min: field.min, max: field.max});
  if (typeof value === 'string' || value === undefined) {
    const text = (value as string | undefined) ?? '';
    if (!text && !field.optional && ['directory', 'file', 'url'].includes(field.kind)) return t('This setting is required.');
    if (field.max_length && text.length > field.max_length) return t('This value is too long.');
    if (text && field.absolute && !/^(\/|[A-Za-z]:[\\/])/.test(text)) return t('Enter the full location, starting from the top folder.');
  }
  if (Array.isArray(value) && field.max_items !== undefined && value.length > field.max_items) return t('Enter at most {count} values.', {count: field.max_items});
  if (Array.isArray(value) && field.max_length && value.some(item => String(item).length > field.max_length!)) return t('This value is too long.');
  if (Array.isArray(value) && field.absolute && value.some(item => !/^(\/|[A-Za-z]:[\\/])/.test(String(item)))) return t('Enter the full location, starting from the top folder.');
  return '';
}

type Props = {description: FormDescription; settings: Json; disabled: boolean; raw: Record<string, string>;
  onChange: (settings: Json, raw: Record<string, string>) => void; places: Record<string, () => void>};
export default function SettingsForm({description, settings, disabled, raw, onChange, places}: Props) {
  const set = (path: string, value: unknown, text?: string) => {
    const nextRaw = {...raw}; if (text === undefined) delete nextRaw[path]; else nextRaw[path] = text;
    onChange(text === undefined ? write(settings, path, value) : settings, nextRaw);
  };
  function input(field: Field) {
    const id = `setting-${field.path.replace(/[^a-z0-9]+/gi, '-')}`, [label, help] = fieldText(field.path);
    const stored = read(settings, field.path), value = stored ?? field.default;
    const error = problem(field, value, raw[field.path]);
    const describedBy = [help && `${id}-help`, error && `${id}-error`].filter(Boolean).join(' ') || undefined;
    const common = {id, disabled: disabled || field.available === false, 'aria-describedby': describedBy, 'aria-invalid': error ? true : undefined};
    const restart = field.activation === 'restart' && <span class="badge">{t('Restart needed')}</span>;
    const notes = <>{help && <small id={`${id}-help`} class="field-help">{help}</small>}{error && <small id={`${id}-error`} class="error">{error}</small>}</>;
    const missing = field.available === false && <span class="badge">{t('Not in this build')}</span>;
    if (field.kind === 'switch') return <div class="settings-field" key={field.path}>
      <label class="check"><input type="checkbox" role="switch" {...common} checked={value === true} onChange={e => set(field.path, e.currentTarget.checked)}/>{label}{restart}{missing}</label>{notes}</div>;
    let control;
    if (field.kind === 'choice') control = <select {...common} value={String(value ?? '')} onChange={e => set(field.path, e.currentTarget.value)}>
      {(field.options ?? []).map(option => <option key={option} value={option}>{option}</option>)}</select>;
    else if (field.kind === 'seconds' || field.kind === 'count') {
      const text = raw[field.path] ?? String(value ?? '');
      control = <span class="settings-number"><input {...common} type="number" inputMode="numeric" min={field.min} max={field.max} step={1} value={text}
        onInput={e => {const v = e.currentTarget.value; set(field.path, Number(v), /^\d+$/.test(v) ? undefined : v);}}/>
        {field.kind === 'seconds' && <span>{t('seconds')}{typeof value === 'number' && !error && value > 0 && ` · ${duration(value)}`}</span>}</span>;
    } else if (field.kind === 'list') {
      const items = Array.isArray(value) ? value as string[] : [];
      control = <textarea {...common} rows={3} spellcheck={false} value={raw[field.path] ?? items.join('\n')}
        onInput={e => {const v = e.currentTarget.value, list = v.split('\n').map(s => s.trim()).filter(Boolean); onChange(write(settings, field.path, list), {...raw, [field.path]: v});}}
        onBlur={() => {const next = {...raw}; delete next[field.path]; onChange(settings, next);}}/>;
    } else control = <input {...common} type={field.kind === 'url' ? 'url' : 'text'} spellcheck={false} autoComplete="off" maxLength={field.max_length} value={String(value ?? '')}
      onInput={e => {const v = e.currentTarget.value; set(field.path, v === '' && field.optional ? undefined : v);}}/>;
    return <div class="settings-field" key={field.path}><label for={id}>{label}{restart}</label>{control}{notes}
      {field.default !== undefined && !Array.isArray(field.default) && stored !== undefined && stored !== field.default &&
        <button type="button" class="link" disabled={disabled} onClick={() => set(field.path, undefined)}>{t('Use default ({value})', {value: field.kind === 'seconds' ? duration(field.default as number) : String(field.default)})}</button>}</div>;
  }
  return <div class="settings-form">
    {description.sections.map(section => {
      const [title, help] = sectionText(section.id), group = section.optional_group;
      const enabled = group ? read(settings, group) !== undefined : true;
      const inGroup = (field: Field) => !!group && field.path.startsWith(`${group}.`);
      // A section is addressable, so another page can open the configuration at it.
      return <fieldset key={section.id} id={`settings-${section.id}`} tabIndex={-1} class="settings-section"><legend>{title}</legend>{help && <p class="field-help">{help}</p>}
        {group && <div class="settings-field"><label class="check"><input type="checkbox" role="switch" disabled={disabled} checked={enabled}
          onChange={e => onChange(write(settings, group, e.currentTarget.checked ? {} : undefined), raw)}/>{groupText(group)}</label></div>}
        {section.fields.filter(field => !inGroup(field) || enabled).map(input)}
      </fieldset>;
    })}
    <section class="settings-section settings-elsewhere" aria-label={t('Settings on other pages')}><h3>{t('Settings on other pages')}</h3>
      <p class="field-help">{t('These settings have their own pages. Advanced (TOML) still shows every setting.')}</p>
      <ul role="list">{description.elsewhere.filter(place => place.available !== false).map(place => {const [title, help] = elsewhereText(place.id); return <li key={place.id}><div><strong>{title}</strong><small class="field-help">{help}</small></div>
        {places[place.id] && <button type="button" disabled={disabled} onClick={places[place.id]}>{openText(place.id)}</button>}</li>;})}</ul>
    </section>
  </div>;
}
