import {useEffect, useRef, useState} from 'preact/hooks';
import {api, type Json} from './api';
import {t, formatDate} from './i18n';

const permissions = ['read', 'control', 'network.manage', 'profiles.manage', 'configuration.manage', 'backup.manage', 'diagnostics'];
const envelope = () => ({request_id: crypto.randomUUID(), admit_before: new Date(Date.now() + 30000).toISOString()});
export default function Credentials({networks}: {networks: Json[]}) {
  const [items, setItems] = useState<Json[]>([]), [busy, setBusy] = useState(false), [error, setError] = useState(''), [notice, setNotice] = useState('');
  const [name, setName] = useState(''), [scopes, setScopes] = useState(['read']), [selectedNetworks, setNetworks] = useState<string[]>([]), [resources, setResources] = useState(''), [expiry, setExpiry] = useState('');
  const [secret, setSecret] = useState(''), [secretOwner, setSecretOwner] = useState('');
  const [review, setReview] = useState<{item: Json; action: 'rotate' | 'revoke'} | null>(null), [renewal, setRenewal] = useState(''), [clearExpiry, setClearExpiry] = useState(false);
  const secretField = useRef<HTMLInputElement>(null);
  async function load(signal?: AbortSignal) {
    const result = await api('credentials', {signal}); setItems(result.items);
  }
  useEffect(() => {
    const controller = new AbortController();
    load(controller.signal).catch(e => { if (!controller.signal.aborted) setError(e.message); });
    return () => controller.abort();
  }, []);
  useEffect(() => { if (secret) { secretField.current?.focus(); secretField.current?.select(); } }, [secret]);
  async function mutate(path: string, body: Json, owner: string) {
    setBusy(true); setError(''); setNotice(''); setSecret('');
    try {
      const result = await api(path, {method: 'POST', body: JSON.stringify({...envelope(), ...body}), signal: AbortSignal.timeout(10000)});
      if (result.token) { setSecretOwner(owner); setSecret(result.token); }
      setReview(null);
      setNotice(result.token ? t('Credential saved. Copy the secret now; it cannot be retrieved later.') : t('Credential revoked. Its sessions and queued commands no longer have access.'));
      await load(); return true;
    } catch (e) {
      setError(t('{message} Refresh the list before retrying. If a new secret was issued but its response was lost, rotate that credential to recover access.', {message: (e as Error).message}));
      await load().catch(() => {}); return false;
    } finally { setBusy(false); }
  }
  async function issue(event: Event) {
    event.preventDefault();
    const resourceIds = resources.split(/[\s,]+/).filter(Boolean);
    if (resourceIds.some(id => !/^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(id))) { setError(t('Use valid resource UUIDs, separated by spaces or commas.')); return; }
    if (await mutate('credentials', {principal: name, scopes, networks: selectedNetworks, resources: [...new Set(resourceIds)], expires_at: expiry ? new Date(expiry).toISOString() : null}, name)) setName('');
  }
  async function confirm() {
    if (!review) return;
    const {item, action} = review;
    await mutate(`credentials/${encodeURIComponent(item.principal)}/${action}`, action === 'rotate' ? {expected_revision: item.revision, clear_expiry: clearExpiry, expires_at: renewal ? new Date(renewal).toISOString() : null} : {}, item.principal);
  }
  const toggle = (values: string[], value: string, checked: boolean) => checked ? [...values, value] : values.filter(v => v !== value);
  return <div class="group-layout">
    <section class="panel" aria-label={t('Credential management')}>
      <p>{t('Create a separate credential for each client. Grant only the access it needs. Rotation preserves its identity and permissions; revocation stops access until explicitly rotated.')}</p>
      <button disabled={busy} onClick={() => { setError(''); load().catch(e => setError(e.message)); }}>{t('Refresh credentials')}</button>
      {error && <p class="error" role="alert">{error}</p>}{notice && <p role="status">{notice}</p>}
      {secret && <section class="credential-secret" aria-label={t('New credential secret')}><h2>{t('Secret for {client}', {client: secretOwner})}</h2><label>{t('New API credential')}<input ref={secretField} value={secret} readOnly autoComplete="off" spellcheck={false}/></label><p>{t('Save it in your client\'s protected credential file. Leaving this screen clears the displayed secret.')}</p><button onClick={async () => { try { await navigator.clipboard.writeText(secret); setNotice(t('Secret copied. Save it in a protected place.')); } catch { setNotice(t('Select the secret and copy it using your keyboard.')); secretField.current?.select(); } }}>{t('Copy secret')}</button> <button onClick={() => { setSecret(''); setNotice(t('Secret cleared from this view.')); }}>{t('I have saved it')}</button></section>}
      {review && <section class="confirmation" aria-label={t('Review credential change')}><h2>{review.action === 'rotate' ? t('Rotate {client}', {client: review.item.principal}) : t('Revoke {client}', {client: review.item.principal})}</h2><p>{t('This invalidates its current token and browser sessions and cancels commands that have not been transmitted. Commands already sent may finish.')}</p>{review.action === 'rotate' && <div class="management-form"><label>{t('New expiry (optional)')}<input type="datetime-local" value={renewal} disabled={clearExpiry} onInput={e => setRenewal(e.currentTarget.value)}/></label><label class="check"><input type="checkbox" checked={clearExpiry} onChange={e => { setClearExpiry(e.currentTarget.checked); setRenewal(''); }}/>{t('Remove expiry')}</label><small>{t('Leave both empty to keep the existing expiry. An expired credential needs a future date or removal of its expiry.')}</small></div>}<div class="actions"><button class="primary" disabled={busy} onClick={confirm}>{review.action === 'rotate' ? t('Confirm rotation') : t('Confirm revocation')}</button><button disabled={busy} onClick={() => setReview(null)}>{t('Cancel')}</button></div></section>}
      <div class="credential-list">{items.map(item => <article class="confirmation" key={item.principal} aria-label={t('Credential {client}', {client: item.principal})}><h2>{item.principal}</h2><dl><dt>{t('Status')}</dt><dd>{item.revoked ? t('Revoked') : item.expires_at && Date.parse(item.expires_at) <= Date.now() ? t('Expired') : t('Active')}</dd><dt>{t('Permissions')}</dt><dd>{item.scopes.join(', ')}</dd><dt>{t('Zigbee networks')}</dt><dd>{item.networks.length ? item.networks.map((id: string) => networks.find(n => n.id === id)?.name || id).join(', ') : t('All Zigbee networks')}</dd><dt>{t('Resources')}</dt><dd>{item.resources.length ? item.resources.join(', ') : t('All resources in the allowed Zigbee networks')}</dd><dt>{t('Expires')}</dt><dd>{item.expires_at ? formatDate(item.expires_at) : t('No expiry')}</dd><dt>{t('Revision')}</dt><dd>{item.revision} · {item.source}</dd></dl>{item.principal === 'admin' ? <p class="muted">{t('Administrator recovery is available through the local admin command on your gateway host.')}</p> : <div class="actions"><button disabled={busy} onClick={() => { setReview({item, action: 'rotate'}); setRenewal(''); setClearExpiry(false); }}>{t('Rotate {client}', {client: item.principal})}</button><button disabled={busy || item.revoked} onClick={() => setReview({item, action: 'revoke'})}>{t('Revoke {client}', {client: item.principal})}</button></div>}</article>)}</div>
    </section>
    <section class="panel"><h2>{t('Create a client credential')}</h2><form class="management-form" onSubmit={issue}><fieldset disabled={busy}><label>{t('Client name')}<input required maxLength={64} pattern="[A-Za-z0-9_-]+" value={name} onInput={e => setName(e.currentTarget.value)} placeholder={t('living-room-display')}/></label><fieldset><legend>{t('Permissions')}</legend>{permissions.map(scope => <label class="check" key={scope}><input type="checkbox" checked={scopes.includes(scope)} onChange={e => setScopes(toggle(scopes, scope, e.currentTarget.checked))}/>{scope}</label>)}</fieldset><fieldset><legend>{t('Allowed Zigbee networks')}</legend><small>{t('Leave unchecked to allow all Zigbee networks.')}</small>{networks.map(network => <label class="check" key={network.id}><input type="checkbox" checked={selectedNetworks.includes(network.id)} onChange={e => setNetworks(toggle(selectedNetworks, network.id, e.currentTarget.checked))}/>{network.name}</label>)}</fieldset><details><summary>{t('Restrict individual resources')}</summary><label>{t('Resource UUIDs')}<input value={resources} onInput={e => setResources(e.currentTarget.value)} maxLength={37000}/></label><small>{t('Leave empty for all resources in the allowed Zigbee networks. Resource IDs are available in device details.')}</small></details><label>{t('Expiry (optional)')}<input type="datetime-local" value={expiry} onInput={e => setExpiry(e.currentTarget.value)}/></label><button class="primary" disabled={!scopes.length || ['admin', 'mqtt'].includes(name)}>{t('Create credential')}</button></fieldset></form></section>
  </div>;
}
