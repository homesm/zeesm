import {useEffect, useState} from 'preact/hooks';
import {api, command, type Json} from './api';
import {t, tn} from './i18n';
import {statusClass} from './labels';

type Name = 'mqtt' | 'mcp' | 'zha';
type Section = Name | 'sharing';
const NAMES: Name[] = ['mqtt', 'mcp', 'zha'];
const stateLabel = (state: string) => ({live: t('Live'), off: t('Off'), starting: t('Starting'), connecting: t('Connecting to broker'), partial: t('Partly connected'), idle: t('No Zigbee network to publish'), not_included: t('Not included in this build')} as Record<string, string>)[state] ?? state;
const stateClass = (state: string) => statusClass(state === 'live' ? 'success' : ['connecting', 'partial', 'starting'].includes(state) ? 'warning' : '');
// MCP access presets; grants with network or device limits stay as configured.
const access = (scopes: string[]) => scopes.includes('control') ? 'control' : 'read';

function Status({state, detail}: {state: string; detail?: string}) {
  return <span class="connector-status"><span class={stateClass(state)}>{stateLabel(state)}</span>{detail && <small>{detail}</small>}</span>;
}

// Connector settings and live status. Status is read when the page opens and on Refresh; never polled.
export default function Connectors() {
  const [current, setCurrent] = useState<Json | null>(null), [status, setStatus] = useState<Json | null>(null);
  const [draft, setDraft] = useState<Json | null>(null), [editing, setEditing] = useState<Section | null>(null);
  const [busy, setBusy] = useState<Section | 'refresh' | null>(null), [error, setError] = useState(''), [problems, setProblems] = useState<Json[]>([]), [notice, setNotice] = useState('');
  async function load(signal?: AbortSignal) {
    const [configuration, runtime] = await Promise.all([api('configuration', {signal}), api('runtime', {signal})]);
    setCurrent(configuration); setStatus(runtime.connector_status);
    const {mqtt, mcp, zha} = configuration.configuration;
    setDraft({mqtt, mcp, zha});
  }
  useEffect(() => {const c = new AbortController(); load(c.signal).catch(e => {if (!c.signal.aborted) setError(e.message);}); return () => c.abort();}, []);
  async function refresh() {
    setBusy('refresh'); setError('');
    try {setStatus((await api('runtime')).connector_status);} catch (e) {setError((e as Error).message);} finally {setBusy(null);}
  }
  async function finish(id: string) {
    for (let attempt = 0; attempt < 120; attempt++) {
      const operation = await api(`operations/${id}`);
      if (!['queued', 'running'].includes(operation.status)) return operation;
      await new Promise(resolve => setTimeout(resolve, 500));
    }
    throw new Error(t('The change is still being applied. Check Operations, then refresh this page.'));
  }
  async function save(name: Section, edited: Json) {
    // Drop exclusions and topics of networks that no longer exist.
    const ids = new Set(current!.configuration.networks.map((n: Json) => n.id));
    const settings = Object.fromEntries(NAMES.map(key => [key, {...edited[key], excluded_networks: (edited[key].excluded_networks ?? []).filter((id: string) => ids.has(id))}]));
    settings.mqtt.base_topics = Object.fromEntries(Object.entries(edited.mqtt.base_topics ?? {}).filter(([id]) => ids.has(id)));
    setBusy(name); setError(''); setProblems([]); setNotice('');
    try {
      const review = await api('configuration/connectors/review', {method: 'POST', body: JSON.stringify({settings, base_revision: current!.revision, base_fingerprint: current!.fingerprint})});
      if (!review.valid) {setProblems(review.errors); setEditing(name); return;}
      if (!review.changes.length) {setNotice(t('Nothing changed.')); setEditing(null); return;}
      const accepted = await command({kind: 'service', id: 'daemon'}, 'configuration.connectors.set', {settings}, current!.revision);
      const operation = ['queued', 'running'].includes(accepted.status) ? await finish(accepted.operation_id) : accepted;
      if (operation.status !== 'succeeded') throw new Error(operation.error?.message || t('The change was not applied.'));
      await load(); setEditing(null);
      setNotice(review.restart_required ? t('Saved. zeesm restarted to apply the change.') : t('Saved. The change is already in effect; no restart was needed.'));
    } catch (e) {setError((e as Error).message); cancel();} finally {setBusy(null);}
  }
  function toggle(name: Name, enabled: boolean) {
    const {mqtt, mcp, zha} = current!.configuration, base: Json = {mqtt, mcp, zha};
    const settings = {...base, [name]: {...base[name], enabled}};
    // MCP needs its identity settings first; ask for them instead of showing a parser error.
    const m = settings.mcp;
    if (name === 'mcp' && enabled && (!m.resource || !m.issuer || !m.jwks_url || !(m.principals ?? []).length)) {
      setDraft(settings); setEditing('mcp'); setNotice(''); setError('');
      setProblems([{message: t('To turn on AI assistants, fill in the public address, the identity provider addresses and at least one user, then save.')}]);
      return;
    }
    setDraft(settings); void save(name, settings);
  }
  const update = (name: Name, value: Json) => setDraft(d => ({...d, [name]: {...d![name], ...value}}));
  function cancel() {const {mqtt, mcp, zha} = current!.configuration; setDraft({mqtt, mcp, zha}); setEditing(null); setProblems([]);}
  if (!current || !status || !draft) return <section class="panel" aria-label={t('Connectors')}>{error ? <p class="error" role="alert">{error}</p> : <p role="status">{t('Loading…')}</p>}</section>;
  const config = current.configuration, locked = busy !== null;
  const included = (name: string) => status[name].state !== 'not_included';
  const toggleFor = (name: Name, label: string) => <label class="switch"><input type="checkbox" role="switch" checked={draft[name].enabled} disabled={locked || !included(name) || !current.apply_available} onChange={e => toggle(name, e.currentTarget.checked)}/><span aria-hidden="true"/>{label}</label>;
  const editFor = (name: Name) => included(name) ? editing === name ? null : <button type="button" disabled={locked} onClick={() => {setEditing(name); setProblems([]); setNotice('');}}>{t('Change settings')}</button> : null;
  const actionsFor = (name: Name) => <div class="toolbar"><button class="primary" disabled={locked}>{busy === name ? t('Saving…') : t('Save changes')}</button><button type="button" disabled={locked} onClick={cancel}>{t('Cancel')}</button></div>;
  const clients = (count: number) => tn(count, '{count} app connected', '{count} apps connected');
  const mqtt = draft.mqtt, mcp = draft.mcp;
  const shared = (name: Name, id: string) => !(draft[name].excluded_networks ?? []).includes(id);
  function share(name: Name, id: string, on: boolean) {
    const excluded = (draft![name].excluded_networks ?? []).filter((x: string) => x !== id);
    update(name, {excluded_networks: on ? excluded : [...excluded, id]});
  }
  const available = (name: Name) => included(name) && config[name].enabled;
  const connectorLabel = (name: Name) => ({mqtt: 'MQTT', mcp: t('AI assistants (MCP)'), zha: t('Home Assistant ZHA')})[name];
  const networks: Json[] = config.networks;
  return <div class="connectors">
    <section class="panel">
      <div class="editor-heading"><div><h2>{t('Ways to connect to zeesm')}</h2><p>{t('Each connector lets other software reach your Zigbee devices. Turn on only what you use: a connector that is off opens no connection and runs no background work.')}</p></div>
        <button disabled={locked} onClick={() => void refresh()}>{busy === 'refresh' ? t('Refreshing…') : t('Refresh status')}</button></div>
      <p class="field-help">{t('Switching a connector on or off takes effect right away; zeesm keeps running and your devices stay connected.')}</p>
      {!current.apply_available && <p class="error" role="alert">{t('Settings cannot be saved while zeesm runs without its configuration file service.')}</p>}
      {error && <p class="error" role="alert">{error}</p>}
      {notice && <p role="status">{notice}</p>}
      {problems.length > 0 && <div role="alert"><p class="error">{t('Settings need changes')}</p><ul>{problems.map((issue, index) => <li key={index}>{issue.message}</li>)}</ul></div>}
    </section>
    <div class="runtime-cards">
      <article class="runtime-card" aria-label={t('Native API')}>
        <header><h3>{t('Native API')}</h3><Status state={status.api.state} detail={clients(status.api.clients)}/></header>
        <p>{t('The main connection for apps, scripts and this web page. It is always on because everything else depends on it.')}</p>
        <dl><dt>{t('Address')}</dt><dd>{config.api.listen}</dd><dt>{t('Encryption (TLS)')}</dt><dd>{config.api.tls ? t('On') : t('Off')}</dd>{config.api.unix_socket && <><dt>{t('Local socket')}</dt><dd>{config.api.unix_socket}</dd></>}</dl>
        <p class="field-help">{t('Changing the address or encryption needs a restart; use the Configuration page.')}</p>
      </article>
      <article class="runtime-card" aria-label={t('Web interface')}>
        <header><h3>{t('Web interface')}</h3><Status state={status.ui.state}/></header>
        <p>{t('This page. It cannot be switched off from here, so you cannot lock yourself out.')}</p>
        <p class="field-help">{t('To turn it off, set enabled = false under [ui] in the configuration file. Afterwards, manage zeesm through the API or command line.')}</p>
      </article>
      <article class="runtime-card" aria-label="MQTT">
        <header><h3>MQTT</h3><Status state={status.mqtt.state} detail={status.mqtt.sessions ? t('{connected} of {sessions} Zigbee networks connected', {connected: status.mqtt.connected, sessions: status.mqtt.sessions}) : undefined}/></header>
        <p>{t('Publishes devices to an MQTT broker, for Home Assistant MQTT discovery, Node-RED and other tools.')}</p>
        {included('mqtt') ? toggleFor('mqtt', t('Use MQTT')) : <p class="field-help">{t('This build of zeesm does not include MQTT.')}</p>}
        {editing === 'mqtt' ? <form onSubmit={e => {e.preventDefault(); void save('mqtt', draft);}}><fieldset disabled={locked} class="coordinator-fields">
          <label>{t('Broker address (host:port)')}<input required maxLength={260} value={mqtt.broker} onInput={e => update('mqtt', {broker: e.currentTarget.value})}/></label>
          <label>{t('Protocol version')}<select value={mqtt.protocol} onChange={e => update('mqtt', {protocol: e.currentTarget.value})}><option value="3.1.1">3.1.1</option><option value="5">5</option></select></label>
          <label>{t('Client name')}<input required maxLength={64} value={mqtt.client_id} onInput={e => update('mqtt', {client_id: e.currentTarget.value})}/></label>
          <label>{t('User name (optional)')}<input maxLength={256} value={mqtt.username ?? ''} onInput={e => update('mqtt', {username: e.currentTarget.value || null})}/></label>
          <label>{t('Password file on the gateway (optional)')}<input maxLength={4096} value={mqtt.password_file ?? ''} placeholder="/etc/zeesm/mqtt-password" onInput={e => update('mqtt', {password_file: e.currentTarget.value || null})}/></label>
          <label class="check-label"><input type="checkbox" checked={mqtt.discovery} onChange={e => update('mqtt', {discovery: e.currentTarget.checked})}/>{t('Announce devices to Home Assistant (MQTT discovery)')}</label>
          <label>{t('Home Assistant discovery prefix')}<input required maxLength={64} value={mqtt.discovery_prefix ?? 'homeassistant'} onInput={e => update('mqtt', {discovery_prefix: e.currentTarget.value})}/></label>
          <label class="check-label"><input type="checkbox" checked={!!mqtt.retain_state} onChange={e => update('mqtt', {retain_state: e.currentTarget.checked})}/>{t('Keep each device\'s last state on the broker')}</label>
          <label class="check-label"><input type="checkbox" checked={!!mqtt.ota_updates} onChange={e => update('mqtt', {ota_updates: e.currentTarget.checked})}/>{t('Allow firmware updates requested over MQTT')}</label>
          <label class="check-label"><input type="checkbox" checked={mqtt.destructive_requests !== false} onChange={e => update('mqtt', {destructive_requests: e.currentTarget.checked})}/>{t('Allow removing devices over MQTT')}</label>
          <label>{t('Health report interval in minutes (0 = off)')}<input type="number" required min="0" max="1440" step="1" value={String(mqtt.health_interval_minutes ?? 0)} onInput={e => update('mqtt', {health_interval_minutes: Number(e.currentTarget.value)})}/></label>
        </fieldset><p class="field-help">{t('Health reports publish the gateway\'s memory and CPU use, the devices online and the free disk space. In Home Assistant, each network\'s gateway device then also shows them with its coordinator\'s firmware, address and channel.')}</p><p class="field-help">{t('The discovery prefix must match the one set in Home Assistant\'s MQTT integration; changing it moves every announcement. With device removal allowed, anything that can publish to this connector\'s topics on the broker can remove devices, as with Zigbee2MQTT.')}</p>
        <p class="field-help">{t('For safety the password is read from a file on the gateway and is never shown or stored in the page. Broker encryption (TLS) is set on the Configuration page.')}</p>{actionsFor('mqtt')}</form>
        : <><dl><dt>{t('Broker')}</dt><dd>{config.mqtt.broker}</dd><dt>{t('Protocol version')}</dt><dd>{config.mqtt.protocol}</dd><dt>{t('Encryption (TLS)')}</dt><dd>{config.mqtt.tls ? t('On') : t('Off')}</dd><dt>{t('Home Assistant discovery')}</dt><dd>{config.mqtt.discovery ? t('On') : t('Off')}</dd><dt>{t('Device removal over MQTT')}</dt><dd>{config.mqtt.destructive_requests !== false ? t('Allowed') : t('Not allowed')}</dd><dt>{t('Health reports')}</dt><dd>{config.mqtt.health_interval_minutes ? t('{minutes} min', {minutes: String(config.mqtt.health_interval_minutes)}) : t('Off')}</dd></dl>{editFor('mqtt')}</>}
      </article>
      <article class="runtime-card" aria-label={t('AI assistants (MCP)')}>
        <header><h3>{t('AI assistants (MCP)')}</h3><Status state={status.mcp.state}/></header>
        <p>{t('Lets AI assistants that support the Model Context Protocol read and, if allowed, control devices. Each assistant user signs in through your identity provider.')}</p>
        {included('mcp') ? toggleFor('mcp', t('Use MCP')) : <p class="field-help">{t('This build of zeesm does not include MCP.')}</p>}
        {editing === 'mcp' ? <form onSubmit={e => {e.preventDefault(); void save('mcp', draft);}}><fieldset disabled={locked} class="coordinator-fields">
          <label>{t('Public address of this gateway, ending in /mcp')}<input type="url" maxLength={2048} value={mcp.resource ?? ''} placeholder="https://zeesm.example.net/mcp" onInput={e => update('mcp', {resource: e.currentTarget.value})}/></label>
          <label>{t('Identity provider (issuer)')}<input type="url" maxLength={2048} value={mcp.issuer ?? ''} onInput={e => update('mcp', {issuer: e.currentTarget.value})}/></label>
          <label>{t('Identity provider keys (JWKS address)')}<input type="url" maxLength={2048} value={mcp.jwks_url ?? ''} onInput={e => update('mcp', {jwks_url: e.currentTarget.value})}/></label>
        </fieldset>
          <fieldset disabled={locked}><legend>{t('Allowed users')}</legend>
            {(mcp.principals ?? []).map((p: Json, index: number) => <div class="coordinator-fields" key={index}>
              <label>{t('User ID from the identity provider')}<input required maxLength={256} value={p.subject} onInput={e => update('mcp', {principals: mcp.principals.map((q: Json, i: number) => i === index ? {...q, subject: e.currentTarget.value} : q)})}/></label>
              <label>{t('Access')}<select value={access(p.scopes)} onChange={e => update('mcp', {principals: mcp.principals.map((q: Json, i: number) => i === index ? {...q, scopes: e.currentTarget.value === 'control' ? ['read', 'control'] : ['read']} : q)})}><option value="read">{t('View devices')}</option><option value="control">{t('View and control devices')}</option></select></label>
              <button type="button" onClick={() => update('mcp', {principals: mcp.principals.filter((_: Json, i: number) => i !== index)})}>{t('Remove user')}</button>
            </div>)}
            <button type="button" onClick={() => update('mcp', {principals: [...(mcp.principals ?? []), {subject: '', scopes: ['read'], networks: [], resources: []}]})}>{t('Add user')}</button>
          </fieldset>{actionsFor('mcp')}</form>
        : <><dl><dt>{t('Address')}</dt><dd>{config.mcp.resource || t('Not set')}</dd><dt>{t('Allowed users')}</dt><dd>{(config.mcp.principals ?? []).length}</dd></dl>{editFor('mcp')}</>}
        <p class="field-help">{t('Assistants on this computer can also use the zeesm mcp command without turning this on.')}</p>
      </article>
      <article class="runtime-card" aria-label={t('Home Assistant ZHA')}>
        <header><h3>{t('Home Assistant ZHA')}</h3><Status state={status.zha.state} detail={status.zha.state === 'live' ? clients(status.zha.clients) : undefined}/></header>
        <p>{t('Lets the ZHA integration in Home Assistant use zeesm as its Zigbee gateway. Home Assistant needs the zeesm patch for its ZHA integration and a zeesm access token.')}</p>
        {included('zha') ? toggleFor('zha', t('Use Home Assistant ZHA')) : <p class="field-help">{t('This build of zeesm does not include the ZHA connector.')}</p>}
      </article>
    </div>
    <section class="panel" aria-label={t('Sharing per Zigbee network')}>
      <h2>{t('Sharing per Zigbee network')}</h2>
      <p>{t('Choose which connectors can see and control the devices of each Zigbee network. A network that is not shared stays fully usable here and through the native API.')}</p>
      {!networks.length ? <p class="empty">{t('No Zigbee networks are configured yet.')}</p> : <form onSubmit={e => {e.preventDefault(); void save('sharing', draft);}}><fieldset disabled={locked} class="sharing">
        {networks.map(network => <div class="sharing-network" key={network.id} role="group" aria-label={network.name}>
          <div class="sharing-heading"><h3>{network.name}</h3><div class="actions">
            <button type="button" onClick={() => NAMES.forEach(name => available(name) && share(name, network.id, true))}>{t('Share with all')}</button>
            <button type="button" onClick={() => NAMES.forEach(name => share(name, network.id, false))}>{t('Share with none')}</button></div></div>
          <div class="sharing-options">{NAMES.filter(included).map(name => <label class="check-label" key={name}><input type="checkbox" checked={available(name) && shared(name, network.id)} disabled={!available(name)} onChange={e => share(name, network.id, e.currentTarget.checked)}/>{connectorLabel(name)}{!available(name) && <small>{t('switched off above')}</small>}</label>)}</div>
          {included('mqtt') && <label class="sharing-topic">{t('MQTT topic prefix')}<input maxLength={128} value={draft.mqtt.base_topics?.[network.id] ?? ''} placeholder={`zeesm/${network.id}`} disabled={!available('mqtt') || !shared('mqtt', network.id)}
            onInput={e => {const value = e.currentTarget.value.trim(), topics = {...(draft.mqtt.base_topics ?? {})}; if (value) topics[network.id] = value; else delete topics[network.id]; update('mqtt', {base_topics: topics});}}/></label>}
        </div>)}
      </fieldset>
      <p class="field-help">{t('New networks are shared with every connector that is on. Changing a topic prefix moves this network to new MQTT topics; tools that use the old topics need updating.')}</p>
      <div class="toolbar"><button class="primary" disabled={locked}>{busy === 'sharing' ? t('Saving…') : t('Save sharing')}</button><button type="button" disabled={locked} onClick={cancel}>{t('Cancel')}</button></div></form>}
    </section>
  </div>;
}
