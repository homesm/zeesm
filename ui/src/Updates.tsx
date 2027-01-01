import {useEffect, useRef, useState} from 'preact/hooks';
import {api, ApiError, type Json} from './api';
import {ConfirmDialog} from './ConfirmDialog';
import {imageSize, releaseNotes} from './firmwareText';
import {formatDate, formatRelative, t} from './i18n';

const CHANNELS = ['stable', 'beta', 'dev'];
/** A download may take two hours, which the gateway ends by itself. */
const INSTALL_TIME = 2.5 * 3600 * 1000;
const channelLabel = (value: string) => ({stable: t('Stable'), beta: t('Beta'), dev: t('Development')} as Record<string, string>)[value] ?? value;
const channelHint = (value: string) => ({stable: t('Finished versions. The right choice for most homes.'), beta: t('New versions a little earlier.'), dev: t('Every change as soon as it is built. For testing; it can break.')} as Record<string, string>)[value] ?? '';
const stepLabel = (step: string, version: string) => ({downloading: t('Downloading version {version}…', {version}), unpacking: t('Unpacking version {version}…', {version}), saving: t('Saving your settings and data before version {version} starts…', {version}), restarting: t('Restarting into version {version}…', {version})} as Record<string, string>)[step] ?? '';
const problemLabel = (code: string) => ({off: t('zeesm was started with updates turned off, so it does not look for new versions.'), nothing: t('No version of this kind has been released yet.'), refused: t('The list of releases did not pass zeesm\'s checks, so nothing from it is offered.'), unreachable: t('zeesm could not look for a new version. Check the gateway\'s internet connection.')} as Record<string, string>)[code] ?? '';
const reasonLabel = (reason: string) => ({changed: t('The release changed while it was being installed. Look again.'), download: t('The download did not work.'), damaged: t('The downloaded file is not the one that was released, and was thrown away.'), storage: t('The new version could not be written to this machine. Check the free space.'), cannot_run: t('The new version does not run on this machine.'), configuration: t('The new version does not accept this gateway\'s configuration.'), not_started: t('The new version could not be started on this machine.')} as Record<string, string>)[reason] ?? '';

/** What is new, as the release says it: plain text in English, where lines that begin with "- " are a list. */
function Changes({text}: {text: string}) {
  const parts: (string | string[])[] = [];
  for (const line of text.split('\n').map(line => line.trim()).filter(Boolean)) {
    const last = parts[parts.length - 1];
    if (!line.startsWith('- ')) parts.push(line);
    else if (Array.isArray(last)) last.push(line.slice(2));
    else parts.push([line.slice(2)]);
  }
  return <details class="update-changes" open={text.length < 600}><summary>{t('What is new')}</summary><div lang="en">
    {parts.map(part => Array.isArray(part) ? <ul>{part.map(point => <li>{point}</li>)}</ul> : <p>{part}</p>)}
  </div></details>;
}

/** The gateway's own updates: what runs, what its channel offers, and Update. For administrators. */
export default function Updates() {
  const [view, setView] = useState<Json | null>(null), [busy, setBusy] = useState(''), [error, setError] = useState('');
  const [asking, setAsking] = useState(false), [away, setAway] = useState(false), [none, setNone] = useState(false);
  /** What was just chosen, shown until the gateway answers. */
  const [wanted, setWanted] = useState<Json>({});
  const mounted = useRef(true);
  async function call(what: string, path: string, options?: RequestInit) {
    setBusy(what); setError('');
    try { const next = await api(path, options); if (mounted.current) setView(next); return next; }
    catch (cause) { if (mounted.current) { if (cause instanceof ApiError && cause.status === 404) setNone(true); else setError((cause as Error).message); } }
    finally { if (mounted.current) setBusy(''); }
    return null;
  }
  const change = async (what: string, setting: Json) => {
    setWanted(setting);
    await call(what, 'update', {method: 'PATCH', body: JSON.stringify(setting)});
    if (mounted.current) setWanted({});
  };
  const look = () => call('look', 'update/check', {method: 'POST', body: '{}'});
  // Opening the page looks for a new version, unless zeesm is not to look by itself; the gateway looks at most once a minute.
  useEffect(() => {
    void call('look', 'update').then(served => { if (served?.automatic_checks && mounted.current) return look(); });
    return () => { mounted.current = false; };
  }, []);
  // While an update installs, its steps are read once a second. The gateway is away while it
  // starts the new version; then the page loads again, with that version's own files.
  const installing = !!view?.install;
  useEffect(() => {
    if (!installing) return;
    let timer = 0, ended = false;
    const until = Date.now() + INSTALL_TIME;
    const read = async () => {
      let next: Json | null = null, signedOut = false;
      try {
        const answer = await fetch('/api/v1/update', {signal: AbortSignal.timeout(5000)});
        if (answer.ok) next = await answer.json();
        // Browser sessions end with the version that kept them.
        signedOut = answer.status === 401;
      } catch { /* It restarts: the next read finds it. */ }
      if (ended) return;
      if (signedOut || next && !next.install && next.last?.outcome === 'installed') { location.reload(); return; }
      setAway(!next);
      if (next) setView(next);
      if (next && !next.install) return;
      if (Date.now() < until) timer = window.setTimeout(read, 1000);
      else setError(t('zeesm has not answered since the update. Check it on the machine it runs on.'));
    };
    timer = window.setTimeout(read, 1000);
    return () => { ended = true; clearTimeout(timer); };
  }, [installing]);
  const heading = <h2 id="updates-heading">{t('Updates')}</h2>;
  // This build of zeesm leaves updates to whoever installed it.
  if (none) return null;
  if (!view) return <section class="panel updates" aria-labelledby="updates-heading">{heading}{error ? <p class="error" role="alert">{error}</p> : <p role="status">{t('Loading…')}</p>}</section>;
  const {install, available, last, problem} = view, off = problem?.code === 'off', current = view.installed.version;
  const notes = releaseNotes(available?.notes);
  return <section class="panel updates" aria-labelledby="updates-heading">
    {heading}
    <p>{off || !view.automatic_checks ? t('zeesm does not look for new versions by itself. Nothing is downloaded or installed until you say so.') : t('zeesm looks for a new version of itself once a day and when this page is opened. Nothing is downloaded or installed until you say so.')}</p>
    <p>{last?.outcome === 'installed' && last.version === current ? t('Version {version} was installed {when}.', {version: current, when: formatRelative(last.at)}) : t('Version {version} is installed.', {version: current})}</p>
    {problem && !install && <p class="warning" role="status">{problemLabel(problem.code)}</p>}
    {last?.outcome === 'failed' && !install && <div class="warning" role="status">
      <p>{t('Version {version} was not installed ({when}). Nothing changed.', {version: last.version, when: formatRelative(last.at)})} {reasonLabel(last.reason)}</p>
      {last.detail && <details><summary>{t('Technical details')}</summary><p>{last.detail}</p></details>}
    </div>}
    {install ? <div class="update-steps" role="status" aria-live="polite">
      <p>{stepLabel(away ? 'restarting' : install.state, install.version)}</p>
      {install.state === 'downloading' && !away && <><progress max={install.bytes_total} value={install.bytes_done} aria-label={stepLabel('downloading', install.version)}/><p class="hint">{t('{done} of {total}', {done: imageSize(install.bytes_done), total: imageSize(install.bytes_total)})}</p></>}
    </div> : available ? <div class="update-offer">
      <h3>{t('Version {version} is available', {version: available.version})}</h3>
      <p class="hint">{[available.released_at && t('Released {when}', {when: formatDate(available.released_at, 'date')}), available.bytes && imageSize(available.bytes)].filter(Boolean).join(' · ')}</p>
      {available.changes && <Changes text={available.changes}/>}
      {notes && <p><a href={notes} target="_blank" rel="noopener noreferrer">{t('Full release notes')}</a></p>}
      {!view.installs_itself ? <p>{t('This copy of zeesm was not installed from a release, so it does not update itself. Install the new version the way this one was installed.')}</p>
        : !available.bytes ? <p>{t('This release has no file for this machine, so it cannot be installed here.')}</p>
        : <button type="button" class="primary" disabled={!!busy} onClick={() => setAsking(true)}>{t('Update')}</button>}
    </div> : !problem && view.checked_at && <p role="status">{t('zeesm is up to date.')}</p>}
    {error && <p class="error" role="alert">{error}</p>}
    {!off && <div class="update-look">
      <label>{t('Versions to offer')}<select value={wanted.channel ?? view.channel} disabled={installing || !!busy} onChange={event => void change('channel', {channel: event.currentTarget.value})}>{CHANNELS.map(channel => <option key={channel} value={channel}>{channelLabel(channel)}</option>)}</select></label>
      <p class="hint">{channelHint(wanted.channel ?? view.channel)}</p>
      <label class="check-label"><input type="checkbox" checked={wanted.automatic_checks ?? view.automatic_checks} disabled={installing || !!busy} onChange={event => void change('automatic', {automatic_checks: event.currentTarget.checked})}/>{t('Look for updates automatically')}</label>
      <div class="actions"><button type="button" disabled={installing || !!busy} onClick={() => void look()}>{busy === 'look' ? t('Looking…') : t('Look for updates now')}</button>
        <span class="muted">{view.checked_at ? t('Last looked {when}', {when: formatRelative(view.checked_at)}) : t('Not looked yet')}</span></div>
    </div>}
    {asking && <ConfirmDialog title={t('Update zeesm to version {version}?', {version: available.version})} description={t('This downloads {size}. zeesm then restarts: your devices cannot be controlled through it for about a minute, and you may have to sign in again.', {size: imageSize(available.bytes)})} confirmLabel={t('Update')} onCancel={() => setAsking(false)} onConfirm={() => { setAsking(false); void call('install', 'update/install', {method: 'POST', body: JSON.stringify({version: available.version, build: available.build})}); }}/>}
  </section>;
}
