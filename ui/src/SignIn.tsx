import {useEffect, useState} from 'preact/hooks';
import {api, ApiError, type Json} from './api';
import {t} from './i18n';

type Mode = 'checking' | 'setup' | 'password' | 'credential';
const recoveryCommand = 'zeesm admin setup-code';

export function signInError(error: unknown, kind: 'setup' | 'password' | 'credential') {
  const status = error instanceof ApiError ? error.status : 0;
  if (status === 429) return t('Too many attempts. Wait a minute and try again.');
  if (status === 401 && kind !== 'credential') return kind === 'setup' ? t('The setup code is invalid or has expired.') : t('The password is incorrect.');
  return (error as Error).message;
}

// The administrator signs in with a password chosen through a one-time setup code.
// API credentials remain available for scoped access.
export const openAccessWarning = () => t('Anyone who can reach this gateway’s address gets full control, including pairing, device removal and backups. Use this only on a network you trust.');

export default function SignIn({onSession}: {onSession: (session: Json, open: boolean) => void}) {
  const [mode, setMode] = useState<Mode>('checking'), [status, setStatus] = useState<Json>({});
  const [code, setCode] = useState(''), [password, setPassword] = useState(''), [confirm, setConfirm] = useState(''), [token, setToken] = useState('');
  const [error, setError] = useState(''), [busy, setBusy] = useState(false), [open, setOpen] = useState(false);
  useEffect(() => {
    api('session/setup').then(async value => {
      setStatus(value);
      // The owner chose open access: no sign-in step.
      if (value.open_access) { try { onSession(await api('session/open', {method: 'POST'}), true); return; } catch {} }
      setMode(value.password_set ? 'password' : 'setup');
    }).catch(() => setMode('credential'));
  }, []);
  const show = (next: Mode) => { setError(''); setPassword(''); setConfirm(''); setMode(next); };
  // A new gateway on the local network needs no code for its first choice.
  const needsCode = status.setup_code_required !== false;
  async function submit(event: Event, request: () => Promise<Json>) {
    event.preventDefault(); setBusy(true); setError('');
    try { const session = await request(); setPassword(''); setConfirm(''); setCode(''); setToken(''); onSession(session, mode === 'setup' && open); }
    catch (error) {
      setError(signInError(error, mode === 'checking' ? 'credential' : mode));
      // Someone else may have finished the first setup meanwhile.
      if (mode === 'setup' && !needsCode && error instanceof ApiError && error.status === 401) api('session/setup').then(value => { setStatus(value); setMode(value.password_set ? 'password' : 'setup'); }).catch(() => {});
    } finally { setBusy(false); }
  }
  const min = status.password_min_length ?? 10, max = status.password_max_length ?? 128;
  function setup(event: Event) {
    if (!open && password !== confirm) { event.preventDefault(); setError(t('The passwords do not match.')); return; }
    return submit(event, () => api('session/setup', {method: 'POST', body: JSON.stringify({...(needsCode ? {setup_code: code} : {}), ...(open ? {open_access: true} : {password})})}));
  }
  const forgot = <p class="muted">{t('Forgot the password? Run {command} on the gateway host to get a new setup code.', {command: recoveryCommand})}</p>;
  const links = <div class="sign-in-links">
    {mode !== 'setup' && status.password_set !== undefined && <button type="button" class="link" onClick={() => show('setup')}>{t('I have a setup code')}</button>}
    {mode !== 'password' && status.password_set && <button type="button" class="link" onClick={() => show('password')}>{t('Sign in with the password')}</button>}
    {mode !== 'credential' && <button type="button" class="link" onClick={() => show('credential')}>{t('Sign in with an API credential')}</button>}
  </div>;
  if (mode === 'checking') return <section class="login-card"><p role="status">{t('Connecting to your gateway…')}</p></section>;
  return <section class="login-card">
    {mode === 'setup' && <>
      <h1>{status.password_set ? t('Choose a new password') : t('Set up your gateway')}</h1>
      <p>{needsCode ? t('Enter the one-time setup code from the zeesm service log or the setup-code file in its data directory. Then choose the administrator password.') : t('Choose the password you will use to sign in to this gateway.')}</p>
      <form onSubmit={setup}>
        {needsCode && <><label for="setup-code">{t('Setup code')}</label><input id="setup-code" value={code} onInput={event => setCode(event.currentTarget.value)} autoComplete="one-time-code" autoCapitalize="characters" spellcheck={false} maxLength={64} placeholder="XXXX-XXXX-XXXX" required/></>}
        {!open && <>
          <label for="new-password">{t('New password')}</label><input id="new-password" type="password" value={password} onInput={event => setPassword(event.currentTarget.value)} autoComplete="new-password" minLength={min} maxLength={max} aria-describedby="password-rule" required/>
          <p id="password-rule" class="hint">{t('Use {min} to {max} characters.', {min, max})}</p>
          <label for="confirm-password">{t('Confirm password')}</label><input id="confirm-password" type="password" value={confirm} onInput={event => setConfirm(event.currentTarget.value)} autoComplete="new-password" minLength={min} maxLength={max} required/>
        </>}
        <label class="check open-access"><input type="checkbox" checked={open} onChange={event => { setOpen(event.currentTarget.checked); setError(''); }}/>{t('Open access without a password')}</label>
        {open && <p class="warning" role="note">{openAccessWarning()}</p>}
        <button class="primary" disabled={busy}>{busy ? t('Saving…') : open ? t('Turn on open access') : t('Set password and sign in')}</button>
      </form>
      {status.password_set && forgot}
    </>}
    {mode === 'password' && <>
      <h1>{t('Sign in to your gateway')}</h1>
      <form onSubmit={event => submit(event, () => api('session/password', {method: 'POST', body: JSON.stringify({password})}))}>
        <input type="text" name="username" value="admin" autoComplete="username" hidden readOnly/>
        <label for="password">{t('Password')}</label><input id="password" type="password" value={password} onInput={event => setPassword(event.currentTarget.value)} autoComplete="current-password" maxLength={max} required/>
        <button class="primary" disabled={busy}>{busy ? t('Signing in…') : t('Sign in')}</button>
      </form>
      {forgot}
    </>}
    {mode === 'credential' && <>
      <h1>{t('Connect to your gateway')}</h1>
      <p>{t('Use the API credential provisioned on your zeesm host. It is exchanged for a private browser session and is never saved in browser storage.')}</p>
      <form onSubmit={event => submit(event, () => api('session', {method: 'POST', headers: {Authorization: `Bearer ${token}`}}))}>
        <label for="credential">{t('API credential')}</label><input id="credential" type="password" value={token} onInput={event => setToken(event.currentTarget.value)} autoComplete="off" required/>
        <button class="primary" disabled={busy}>{busy ? t('Connecting…') : t('Connect')}</button>
      </form>
    </>}
    {error && <p class="error" role="alert">{error}</p>}
    {links}
  </section>;
}
