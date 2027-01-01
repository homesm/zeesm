import {useEffect, useState} from 'preact/hooks';
import {api, command, type Json} from './api';
import {t} from './i18n';
import Languages from './Languages';
import {routeParam} from './route';
import SettingsForm, {fieldText, problem, read, type FormDescription} from './SettingsForm';

// One draft, two views: the form edits its JSON form and the Advanced view its TOML text.
// `edited` names the view holding newer changes; switching views converts through the
// gateway's own validation, so neither view needs a browser TOML parser. A draft the
// gateway rejects stays in its view with the review's errors until it is fixed.
type Edited = 'none' | 'form' | 'text';
const changeLabel = (path: string) => {
  const section = ({availability: t('Device availability'), device_setup: t('Automatic device setup'), backup: t('Backups'), catalog_repository: t('Device support updates')} as Record<string, string>)[path];
  const [label] = fieldText(path);
  return section ?? (label !== path ? label : '');
};

export default function Configuration({places = {}}: {places?: Record<string, () => void>}) {
  const [current, setCurrent] = useState<Json | null>(null), [description, setDescription] = useState<FormDescription | null>(null);
  const [document, setDocument] = useState(''), [settings, setSettings] = useState<Json>({}), [raw, setRaw] = useState<Record<string, string>>({});
  const [edited, setEdited] = useState<Edited>('none'), [view, setView] = useState<'form' | 'text'>('form');
  const [operation, setOperation] = useState<Json | null>(null);
  const [review, setReview] = useState<Json | null>(null), [error, setError] = useState(''), [busy, setBusy] = useState(false);
  function load(value: Json) {setDocument(value.document); setSettings(value.configuration); setRaw({}); setEdited('none');}
  // An address naming a section, such as #/configuration?section=devices from a device's
  // availability settings, opens the form at that section once it is shown.
  useEffect(() => {
    const section = routeParam('section'), target = section && description ? window.document.getElementById(`settings-${section}`) : null;
    if (target) {target.scrollIntoView({block: 'start'}); target.focus({preventScroll: true});}
  }, [description]);
  useEffect(() => {
    let active = true;
    Promise.all([api('configuration'), api('configuration/form')]).then(([value, form]) => {if (active) {setCurrent(value); setDescription(form); load(value);}})
      .catch(error => {if (active) setError(error.message);});
    return () => {active = false;};
  }, []);
  useEffect(() => {
    if (!operation?.operation_id) return;
    const controller = new AbortController(); let timer = 0, attempts = 0;
    async function check() {
      try {
        const next = await api(`operations/${operation!.operation_id}`, {signal: controller.signal});
        if (controller.signal.aborted) return;
        if (!['queued', 'running'].includes(next.status)) {
          setOperation(next);
          if (next.status === 'succeeded') {const value = await api('configuration', {signal: controller.signal}); setCurrent(value); load(value); setReview(null);}
          return;
        }
      } catch {if (controller.signal.aborted) return;}
      if (++attempts < 120) timer = window.setTimeout(check, 500);
      else setError(t('The operation is still unresolved. Check Operations after reconnecting to the gateway.'));
    }
    timer = window.setTimeout(check, 100);
    return () => {controller.abort(); clearTimeout(timer);};
  }, [operation?.operation_id]);
  const fields = description?.sections.flatMap(section => section.fields.filter(field => !section.optional_group || !field.path.startsWith(`${section.optional_group}.`) || read(settings, section.optional_group) !== undefined)) ?? [];
  const formProblems = fields.some(field => problem(field, read(settings, field.path) ?? field.default, raw[field.path]));
  /** Ask the gateway to check one view's draft; its reply carries both forms of the draft. */
  async function check(source: 'form' | 'text') {
    if (source === 'text' && new TextEncoder().encode(document).length > 65536) {setError(t('Configuration exceeds 64 KiB of UTF-8 text.')); return null;}
    const draft = source === 'form' ? {configuration: settings} : {document};
    const result = await api('configuration/validate', {method: 'POST', body: JSON.stringify({...draft, base_fingerprint: current?.fingerprint, base_revision: current?.revision})});
    if (result.draft) {
      if (source === 'form') setDocument(result.draft.document); else setSettings(result.draft.configuration);
      setRaw({}); setEdited('none');
    }
    return result;
  }
  async function show(next: 'form' | 'text') {
    if (next === view) return;
    setError('');
    // Only an unconverted change needs the gateway; otherwise both views already agree.
    if (edited !== 'none') {
      if (edited === 'form' && formProblems) {setError(t('Fix the highlighted settings first.')); return;}
      setBusy(true);
      try {
        const result = await check(edited);
        if (!result) return;
        if (!result.draft) {setReview(result); return;}
      } catch (error) {setError((error as Error).message); return;} finally {setBusy(false);}
    }
    setView(next);
  }
  async function apply() {
    if (!review?.valid) return;
    setBusy(true); setError('');
    try {setOperation(await command({kind: 'service', id: 'daemon'}, 'configuration.apply', {document}, current?.revision));}
    catch (error) {setError((error as Error).message);} finally {setBusy(false);}
  }
  const activating = operation && ['queued', 'running'].includes(operation.status);
  async function reload() {
    setBusy(true); setError(''); setReview(null);
    try {const value = await api('configuration'); setCurrent(value); load(value);}
    catch (error) {setError((error as Error).message);} finally {setBusy(false);}
  }
  async function previous() {
    setBusy(true); setError(''); setReview(null);
    try {load(await api('configuration/previous'));}
    catch (error) {setError((error as Error).message);} finally {setBusy(false);}
  }
  async function validate(event: Event) {
    event.preventDefault(); setError(''); setReview(null);
    if (view === 'form' && formProblems) {setError(t('Fix the highlighted settings first.')); return;}
    setBusy(true);
    try {const result = await check(view); if (result) setReview(result);}
    catch (error) {setError((error as Error).message);} finally {setBusy(false);}
  }
  const locked = busy || !!activating;
  function edit(next: Json, nextRaw: Record<string, string>) {setSettings(next); setRaw(nextRaw); setEdited('form'); setReview(null); setError('');}
  return <><section class="panel configuration"><h2>{t('Gateway configuration')}</h2>
    <p>{t('Change gateway settings, check them, then apply. Files with passwords or keys are referenced by their location on the gateway; never enter a secret here.')}</p>
    {error && <p class="error" role="alert">{error}</p>}
    {current && description && <><p>{t('Configuration revision {revision}',{revision:String(current.revision)})}</p>
      <div class="view-switch" role="group" aria-label={t('Editing view')}>
        <button type="button" aria-pressed={view === 'form'} class={view === 'form' ? 'active' : ''} disabled={locked} onClick={() => void show('form')}>{t('Settings form')}</button>
        <button type="button" aria-pressed={view === 'text'} class={view === 'text' ? 'active' : ''} disabled={locked} onClick={() => void show('text')}>{t('Advanced (TOML)')}</button>
      </div>
      <form noValidate onSubmit={validate}>
      {view === 'form' ? <SettingsForm description={description} settings={settings} raw={raw} disabled={locked} onChange={edit} places={places}/>
        : <><label for="configuration-document">{t('Configuration draft (TOML)')}</label>
        <textarea id="configuration-document" class="configuration-source" rows={16} spellcheck={false} maxLength={65536} value={document} disabled={locked}
          onInput={event => {setDocument(event.currentTarget.value); setEdited('text'); setReview(null); setError('');}}/></>}
      <div class="toolbar"><button class="primary" disabled={locked}>{busy ? t('Checking…') : t('Check changes')}</button><button type="button" disabled={locked} onClick={reload}>{t('Discard changes')}</button>{current.revision !== '1' && <button type="button" disabled={locked} onClick={previous}>{t('Load previous settings')}</button>}</div>
    </form><p class="field-help">{t('Checking reviews the settings and current capacity. It does not apply changes, open referenced files or test connections.')}</p></>}
    {operation && <p role="status">{t('Configuration operation {id}: {status}.',{id:operation.operation_id,status:operation.status})}{operation.error?.message && ` ${operation.error.message}`}{activating && review?.restart_required && ' ' + t('The service will restart; reconnect at the configured address if access changes.')}</p>}
    {review && <section aria-label={t('Configuration validation result')} aria-live="polite">
      <h3>{review.valid ? t('Draft passes preflight') : t('Draft needs changes')}</h3>
      {review.errors.length > 0 && <ul>{review.errors.map((issue: Json, index: number) => <li key={index}>{issue.path && <strong>{issue.path}: </strong>}{issue.message}{issue.line && <span> {t('(line {line}, column {column})', {line: issue.line, column: issue.column})}</span>}</li>)}</ul>}
      {review.changes.length > 0 ? <><p>{review.restart_required ? t('These changes require a controlled restart.') : t('These changes do not require a restart.')}</p><ul>{review.changes.map((change: Json) => <li key={change.path}>{changeLabel(change.path) && <>{changeLabel(change.path)} </>}<code>{change.path}</code> · {change.activation === 'restart' ? t('Restart required') : t('Live setting')}</li>)}</ul></> : review.valid && <p>{t('No effective settings changed.')}</p>}
      {review.valid && current?.apply_available && <button type="button" class="primary" disabled={locked} onClick={apply}>{review.restart_required ? t('Apply and restart gateway') : t('Apply configuration')}</button>}
      {review.resource_estimate && <p>{t('{devices} registered devices / {device_limit} capacity · {running} networks running · {operations} accepted operations', {devices: review.resource_estimate.registered_devices, device_limit: review.resource_estimate.device_limit, running: review.resource_estimate.running_networks, operations: review.resource_estimate.accepted_operations})}</p>}
    </section>}
  </section><Languages/></>;
}
