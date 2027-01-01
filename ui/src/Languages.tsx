import {useEffect, useState} from 'preact/hooks';
import {api, type Json} from './api';
import {t} from './i18n';

// Install or remove optional UI language packs from the configured source.
export default function Languages() {
  const [state, setState] = useState<Json | null>(null), [error, setError] = useState(''), [busy, setBusy] = useState(''), [notice, setNotice] = useState('');
  async function load() {
    setError('');
    try { setState(await api('ui/languages?available=true')); }
    catch (cause) { setError((cause as Error).message); try { setState(await api('ui/languages')); } catch { /* keep the first error */ } }
  }
  useEffect(() => { void load(); }, []);
  async function change(locale: string, name: string, install: boolean) {
    setBusy(locale); setError(''); setNotice('');
    try {
      await api(`ui/languages/${encodeURIComponent(locale)}`, {method: install ? 'PUT' : 'DELETE'});
      setNotice(install ? t('{language} installed.', {language: name}) : t('{language} removed.', {language: name}));
      window.dispatchEvent(new Event('zeesm-languages-changed')); await load();
    } catch (cause) { setError((cause as Error).message); } finally { setBusy(''); }
  }
  const installed: Json[] = state?.installed || [], available: Json[] = state?.available || [];
  const offered = available.filter(entry => !installed.some(item => item.locale === entry.locale));
  return <section class="panel languages" aria-label={t('Interface languages')}>
    <h2>{t('Interface languages')}</h2>
    <p>{t('English is built in. Other languages are optional packs downloaded from the configured source and served by this gateway.')}</p>
    {!state && !error && <p role="status">{t('Loading languages…')}</p>}
    {error && <p class="error" role="alert">{error}</p>}
    {notice && <p role="status">{notice}</p>}
    {state && !state.source_configured && <p class="muted">{t('No language pack source is configured. Set ui.language_packs_url in the gateway configuration to install languages.')}</p>}
    <ul role="list" class="language-list">
      {installed.map(entry => <li key={entry.locale}><span>{entry.name}</span><span class="badge">{entry.machine_translated ? t('Machine translation, not yet reviewed') : t('Reviewed translation')}</span><button disabled={!!busy} onClick={() => void change(entry.locale, entry.name, false)} aria-label={t('Remove {language}', {language: entry.name})}>{t('Remove')}</button></li>)}
      {offered.map(entry => <li key={entry.locale}><span>{entry.name}</span><span class="badge">{entry.machine_translated ? t('Machine translation, not yet reviewed') : t('Reviewed translation')}</span><button disabled={!!busy} onClick={() => void change(entry.locale, entry.name, true)} aria-label={t('Install {language}', {language: entry.name})}>{busy === entry.locale ? t('Installing…') : t('Install')}</button></li>)}
    </ul>
    {state?.source_configured && state.available && !offered.length && !installed.length && <p class="empty">{t('The source offers no languages.')}</p>}
  </section>;
}
