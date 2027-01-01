import './plainHttp';
import {render} from 'preact';
import {lazy, Suspense} from 'preact/compat';
import {useCallback, useEffect, useMemo, useRef, useState} from 'preact/hooks';
import {api, command, setCsrf, type Json} from './api';
import {ACTIVITY_KINDS, useGateway, type ActivitySettings} from './gateway';
import {forgetLanguage, loadLanguage, preferredLanguage, saveLanguage, t, tn, type Language} from './i18n';
import {currentAppearance, setAppearance} from './appearance';
import {feedFilter, SettingsContext, useAppSettings} from './appSettings';
import {DeviceViewSwitch} from './DeviceViewSwitch';
import SignIn from './SignIn';
import {addressAhead, addressFollowed, readRoute, routeParam, setRouteParams, showRoute, type DeviceView} from './route';
import type {Started} from './DeviceReplace';
import './tokens.css';
import './style.css';

const DeviceList = lazy(() => import('./DeviceList'));
const DeviceNetworks = lazy(() => import('./DeviceNetworks'));
const AvailabilitySwitch = lazy(() => import('./DeviceNetworks').then(module => ({default: module.AvailabilitySwitch})));
const NetworkPairing = lazy(() => import('./NetworkPairing'));
const LeftDevices = lazy(() => import('./LeftDevices'));
const DeviceDetails = lazy(() => import('./DeviceDetails'));
const Batteries = lazy(() => import('./Batteries'));
const RemovedDevices = lazy(() => import('./RemovedDevices'));
const Networks = lazy(() => import('./Networks'));
const Groups = lazy(() => import('./Groups').then(module => ({default: module.Groups})));
const Bindings = lazy(() => import('./Bindings').then(module => ({default: module.Bindings})));
const Scenes = lazy(() => import('./Scenes').then(module => ({default: module.Scenes})));
const Operations = lazy(() => import('./Operations'));
const Profiles = lazy(() => import('./Profiles'));
const SupportedDevices = lazy(() => import('./SupportedDevices'));
const Diagnostics = lazy(() => import('./Diagnostics'));
const Logs = lazy(() => import('./Logs'));
const Traffic = lazy(() => import('./Traffic'));
const Activity = lazy(() => import('./Activity'));
const Settings = lazy(() => import('./Settings'));
const Configuration = lazy(() => import('./Configuration'));
const Connectors = lazy(() => import('./Connectors'));
const HostStack = lazy(() => import('./HostStack'));
const ReplaceProgress = lazy(() => import('./DeviceReplace').then(module => ({default: module.ReplaceProgress})));
const Notifications = lazy(() => import('./Notifications'));
// Tab names and connection states are internal keys; labels translate at render time.
const tabLabel = (key: string) => ({Devices: t('Devices'), Batteries: t('Batteries'), 'Left network': t('Left the network'), 'Interview failed': t('Interview failed'), 'Removed devices': t('Removed devices'), Networks: t('Networks'), 'Host stack': t('Host stack'), Groups: t('Groups & scenes'), Bindings: t('Bindings'), Scenes: t('Scenes'), Activity: t('Activity'), Operations: t('Operations'), Profiles: t('Profiles'), 'Supported devices': t('Supported devices'), Diagnostics: t('Diagnostics'), Logs: t('Logs'), Traffic: t('Traffic'), Connectors: t('Connectors'), Configuration: t('Configuration'), Settings: t('User settings')} as Record<string, string>)[key] ?? key;
// Batteries and Removed devices are views inside Devices; Profiles is a view inside Supported devices;
// Diagnostics holds the runtime summary, the live feed, the operation outcomes and the logs:
// each shows what the gateway is doing. Groups & scenes holds groups, scenes and bindings (direct
// control): Zigbee's own ways of making devices act together. Configuration holds the gateway
// settings and the connectors.
// Views of a section, in groups shown apart: current devices, then devices no longer in a network.
const sections: Record<string, string[][]> = {Devices: [['Devices', 'Batteries'], ['Left network', 'Interview failed', 'Removed devices']], Groups: [['Groups', 'Scenes', 'Bindings']], 'Supported devices': [['Supported devices', 'Profiles']], Diagnostics: [['Diagnostics', 'Activity', 'Operations', 'Logs', 'Traffic']], Configuration: [['Configuration', 'Connectors']]};
// Views that need a scope beyond read; the others are listed for every reader.
const viewScopes: Record<string, string> = {Logs: 'diagnostics'};
const sectionOf = (tab: string) => Object.keys(sections).find(key => sections[key].flat().includes(tab)) ?? tab;
const viewLabel = (key: string) => key === 'Devices' ? t('All devices') : key === 'Groups' ? t('Groups') : key === 'Bindings' ? t('Direct control') : key === 'Activity' ? t('Live feed') : key === 'Supported devices' ? t('Device models') : key === 'Diagnostics' ? t('Runtime') : key === 'Configuration' ? t('Gateway') : tabLabel(key);
function SectionViews({tab, scopes, counts = {}, onChange}: {tab: string; scopes: string[]; counts?: Record<string, number>; onChange: (tab: string) => void}) {
  const section = sectionOf(tab);
  if (!sections[section]) return null;
  const groups = sections[section].map(group => group.filter(key => !viewScopes[key] || scopes.includes(viewScopes[key]))).filter(group => group.length);
  if (groups.flat().length < 2) return null;
  return <div class="section-view-groups" role="group" aria-label={t('Views in {section}', {section: tabLabel(section)})}>{groups.map(group => <div key={group[0]} class="view-switch section-views">{group.map(key => <button key={key} type="button" aria-current={tab === key ? 'page' : undefined} class={tab === key ? 'active' : ''} onClick={() => onChange(key)}>{viewLabel(key)}{counts[key] ? <span class="view-count">{counts[key]}</span> : null}</button>)}</div>)}</div>;
}
/** Daemon version and build for the footer; the build commit is known only when the binary was built with one. */
function BuildInfo() {
  const [info, setInfo] = useState<Json | null>(null);
  useEffect(() => {
    let active = true;
    api('info').then(value => { if (active) setInfo(value); }).catch(() => {});
    return () => { active = false; };
  }, []);
  const commit: string | undefined = info?.build?.source_commit, profile: string | undefined = info?.build?.profile;
  // When the build started, in UTC as in the Windows program's file name.
  const built: string | undefined = info?.build?.built_at;
  return <span class="build-info">{info?.version && <span>{t('Version {version}', {version: info.version})}</span>}{commit ? <span title={commit}>{t('Build {commit}', {commit: commit.slice(0, 12)})}</span> : profile === 'debug' ? <span>{t('Development build')}</span> : null}{built && <span><time dateTime={built}>{built.slice(0, 16).replace('T', ' ')} UTC</time></span>}<span>API v{info?.api_version ?? 1}</span></span>;
}
// A removal's card disappears when it succeeds, so the outcome is said in the feedback line.
const removalNotice = (action: string): string | undefined => ({'group.remove': t('Group removed.'), 'scene.remove': t('Scene removed.'), 'binding.remove': t('Binding removed.')} as Record<string, string>)[action];
/** Shown where devices would be while no Zigbee network has been created or taken over yet. */
function SetupHint({canConfigure, onSetup}: {canConfigure: boolean; onSetup: () => void}) {
  return <div class="empty setup-hint"><p>{t('No Zigbee network is set up yet.')}</p>{canConfigure ? <button class="primary" onClick={onSetup}>{t('Set up a Zigbee network')}</button> : <p>{t('An administrator sets up Zigbee networks.')}</p>}</div>;
}
const connectionLabel = (key: string) => ({Disconnected: t('Not connected to zeesm'), Paused: t('Live updates paused'), Connecting: t('Connecting to zeesm…'), Reconnecting: t('Reconnecting to zeesm…'), Connected: t('Live updates on')} as Record<string, string>)[key] ?? key;

/** Signed in, the choice is saved in the person's settings, and an empty value follows the browser. */
function LanguagePicker({language, languages, onChange, followBrowser}: {language: string; languages: Language[]; onChange: (locale: string) => void; followBrowser?: boolean}) {
  if (!languages.length) return null;
  return <label class="language-picker"><span>{t('Language')}</span><select aria-label={t('Language')} value={language} onChange={event => onChange(event.currentTarget.value)}>{followBrowser && <option value="">{t('Browser language')}</option>}<option value="en">English</option>{languages.map(item => <option key={item.locale} value={item.locale} lang={item.locale}>{item.name}</option>)}</select></label>;
}

function App() {
  const [principal, setPrincipal] = useState('');
  const [checkingSession, setCheckingSession] = useState(true), [scopes, setScopes] = useState<string[]>([]);
  const [authenticated, setAuthenticated] = useState(false), [error, setError] = useState('');
  // The first view comes from the address; it is applied once the session's scopes are known.
  const initial = useRef(readRoute());
  const [tab, setTab] = useState(initial.current.tab), [search, setSearch] = useState(''), [selected, setSelected] = useState<string | null>(initial.current.device), [notice, setNotice] = useState('');
  const [networkView, setNetworkView] = useState(initial.current.networkView);
  // The device page's view belongs to the device it was chosen on: another device opens on its Overview.
  const [deviceView, setDeviceView] = useState<{device: string | null; view: DeviceView}>({device: initial.current.device, view: initial.current.deviceView});
  const view: DeviceView = deviceView.device === selected ? deviceView.view : 'overview';
  useEffect(() => { if (deviceView.device !== selected) setDeviceView({device: selected, view: 'overview'}); }, [selected]);
  // The Host stack menu entry appears only in builds that contain ZigbeeHostStack.
  const [hostStackBuilt, setHostStackBuilt] = useState(false);
  const [visible, setVisible] = useState<string[]>([]), [listAnchor, setListAnchor] = useState('');
  // The network whose devices the Devices view shows; empty for all networks.
  const [deviceNetwork, setDeviceNetwork] = useState(routeParam('network')), [availability, setAvailability] = useState(routeParam('status'));
  const recoveryNotice = useRef(false);
  const [openAccess, setOpenAccess] = useState(false);
  const [pendingAction,setPendingAction]=useState<string|null>(null);
  // A running or finished device replacement stays in view until dismissed.
  const [replacement, setReplacement] = useState<Started | null>(null);
  const inventoryVisible = useCallback((ids: string[]) => setVisible(old => old.join(',') === ids.join(',') ? old : ids), []);
  // Devices of networks saved on disk have no live readings; they are left out of the readings view.
  const [savedDevices, setSavedDevices] = useState<Set<string>>(new Set());
  // The Activity view's filters; its feed runs only while that view is shown and not paused.
  const [activity, setActivity] = useState<ActivitySettings>({kinds: ACTIVITY_KINDS, network: '', device: '', paused: false});
  useEffect(() => { if (tab !== 'Activity' && activity.paused) setActivity(old => ({...old, paused: false})); }, [tab]);
  // The signed-in person's settings, kept on the gateway.
  const appSettings = useAppSettings(authenticated && scopes.includes('read')), prefs = appSettings.settings;
  const notifyFilter = useMemo(() => appSettings.loaded ? feedFilter(prefs.notifications) : null, [appSettings.loaded, prefs.notifications]);
  const feed = useGateway(authenticated && scopes.includes('read'), tab, (selected ? [selected] : visible).filter(id => !savedDevices.has(id)), activity, notifyFilter);
  const {resources, networks, operations, groups, bindings, scenes, observations, actions, seen, connection} = feed;
  const networkMap = useMemo(() => new Map(networks.map(network => [network.id as string, network])), [networks]);
  useEffect(() => {
    const ids = new Set(resources.filter(resource => networkMap.get(resource.network_id)?.saved).map(resource => resource.id as string));
    setSavedDevices(old => old.size === ids.size && [...ids].every(id => old.has(id)) ? old : ids);
  }, [resources, networkMap]);
  useEffect(() => { if (deviceNetwork && feed.ready && !networkMap.has(deviceNetwork)) setDeviceNetwork(''); }, [deviceNetwork, networkMap, feed.ready]);
  // Groups, bindings and scenes are managed on loaded networks; a network stored on disk lists
  // its devices in Devices and loads when one of them, or the network, is opened.
  const loadedNetworks = useMemo(() => networks.filter(network => !network.saved), [networks]);
  const loadedRecords = useMemo(() => {
    const ids = new Set(loadedNetworks.map(network => network.id));
    const on = (item: Json) => ids.has(item.network_id);
    return {resources: resources.filter(on), groups: groups.filter(on), bindings: bindings.filter(on), scenes: scenes.filter(on)};
  }, [loadedNetworks, resources, groups, bindings, scenes]);
  const chosen = resources.find(resource => resource.id === selected);
  // All devices lists current members; devices that left a network have their own view.
  const current = useMemo(() => resources.filter(resource => !resource.left_at), [resources]);
  const departed = useMemo(() => resources.filter(resource => resource.left_at), [resources]);
  // A device whose interview failed cannot be controlled yet, so it waits in its own view instead of
  // All devices. One identified while that view is open stays listed there until the view is left,
  // so the result of its re-interview stays in sight.
  const failedInterview = useMemo(() => current.filter(resource => resource.interview === 'failed'), [current]);
  const [kept, setKept] = useState<Set<string>>(new Set());
  useEffect(() => {
    if (tab !== 'Interview failed') { if (kept.size) setKept(new Set()); return; }
    const added = failedInterview.filter(resource => !kept.has(resource.id));
    if (added.length) setKept(old => new Set([...old, ...added.map(resource => resource.id as string)]));
  }, [tab, failedInterview]);
  const awaiting = useMemo(() => current.filter(resource => resource.interview === 'failed' || kept.has(resource.id)), [current, kept]);
  const identified = useMemo(() => current.filter(resource => resource.interview !== 'failed'), [current]);
  // A device that left one network and joined another has a current record with the same IEEE address there.
  const movedTo = useMemo(() => {
    const byIeee = new Map<string, Json>(current.map(resource => [String(resource.external_ids?.ieee ?? '').toLowerCase(), resource] as [string, Json]).filter(([ieee]) => ieee));
    return new Map(departed.flatMap(resource => {
      const now = byIeee.get(String(resource.external_ids?.ieee ?? '').toLowerCase());
      return now && now.network_id !== resource.network_id ? [[resource.id as string, now]] : [];
    }));
  }, [current, departed]);
  const listed = tab === 'Left network' ? departed : tab === 'Interview failed' ? awaiting : identified;
  // Network first, so availability counts describe the chosen network.
  const inNetwork = useMemo(() => listed.filter(resource => !deviceNetwork || resource.network_id === deviceNetwork), [listed, deviceNetwork]);
  // Devices that left have no live status; the status filter applies to All devices only.
  const filtered = useMemo(() => inNetwork.filter(resource => (!availability || tab === 'Left network' || tab === 'Interview failed' || resource.availability === availability) && `${resource.name} ${resource.model} ${resource.manufacturer}`.toLowerCase().includes(search.toLowerCase())).sort((a, b) => a.name.localeCompare(b.name) || a.id.localeCompare(b.id)), [inNetwork, search, availability, tab]);
  const heading = useRef<HTMLHeadingElement>(null);
  const ready = !scopes.includes('read') || feed.ready && feed.tab === tab;

  function sessionReady(session: Json) {
    setPrincipal(session.principal || ''); setCsrf(session.csrf_token); const allowed: string[] = session.scopes || []; setScopes(allowed);
    // Open the addressed view when the credential may read it; a credential without read has
    // only User settings.
    const route = readRoute(), readable = allowed.includes('read') || route.tab === 'Settings';
    setTab(readable ? route.tab : 'Settings'); setSelected(readable ? route.device : null); setDeviceView({device: readable ? route.device : null, view: route.deviceView}); setNetworkView(route.networkView); setVisible([]); setSearch('');
  }
  // Installed language packs are public like the UI assets, so sign-in is translated too.
  const [language, setLanguage] = useState('en'), [languages, setLanguages] = useState<Language[]>([]), [languageReady, setLanguageReady] = useState(false);
  // A language chosen on the sign-in page becomes the person's saved language once they are signed in.
  const pickedAtSignIn = useRef<string | null>(null);
  async function installedLanguages(): Promise<Language[]> {
    const index = await (await fetch('/languages/index.json')).json().catch(() => ({languages: []}));
    const list: Language[] = Array.isArray(index.languages) ? index.languages : [];
    setLanguages(list); return list;
  }
  async function chooseLanguage(locale: string) {
    try { await loadLanguage(locale); setLanguage(locale); saveLanguage(locale); setError(''); }
    catch (cause) { await loadLanguage('en'); setLanguage('en'); setError((cause as Error).message); }
  }
  // After sign-in the person's saved language and appearance apply; this browser keeps a copy for its sign-in page.
  useEffect(() => {
    if (!appSettings.loaded) return;
    const wanted = prefs.language, picked = pickedAtSignIn.current;
    if (picked !== null) { pickedAtSignIn.current = null; if (picked !== wanted) { appSettings.update(old => ({...old, language: picked})); return; } }
    if (wanted === null) { forgetLanguage(); const browser = preferredLanguage(languages.map(item => item.locale)); if (browser !== language) void chooseLanguage(browser).then(forgetLanguage); }
    else if (wanted !== language && (wanted === 'en' || languages.some(item => item.locale === wanted))) void chooseLanguage(wanted);
  }, [appSettings.loaded, prefs.language, languages]);
  useEffect(() => {
    if (!appSettings.loaded) return;
    const now = currentAppearance(), wanted = prefs.appearance;
    if (now.mode !== wanted.mode || now.style !== wanted.style) setAppearance(wanted.mode, wanted.style);
  }, [appSettings.loaded, prefs.appearance.mode, prefs.appearance.style]);
  useEffect(() => {
    let active = true;
    installedLanguages().then(list => { const wanted = preferredLanguage(list.map(item => item.locale)); return wanted === 'en' ? undefined : loadLanguage(wanted).then(() => { if (active) setLanguage(wanted); }); })
      .catch(() => {}).finally(() => { if (active) setLanguageReady(true); });
    const changed = () => { void installedLanguages(); };
    window.addEventListener('zeesm-languages-changed', changed);
    return () => { active = false; window.removeEventListener('zeesm-languages-changed', changed); };
  }, []);
  useEffect(() => {
    let active = true;
    api('session').then(session => { if (active) { sessionReady(session); setAuthenticated(true); api('session/setup').then(value => { if (active) setOpenAccess(!!value.open_access); }).catch(() => {}); } }).catch(() => {}).finally(() => { if (active) setCheckingSession(false); });
    return () => { active = false; };
  }, []);
  useEffect(() => {
    const expired = () => { setCsrf(''); setAuthenticated(false); setPrincipal(''); setVisible([]); setSelected(null); setError(t('Your session expired or its credential changed. Connect again to continue.')); };
    window.addEventListener('zeesm-session-expired', expired);
    return () => window.removeEventListener('zeesm-session-expired', expired);
  }, []);
  // Gateway information needs read, like the views that use it.
  const reader = scopes.includes('read');
  // The address listener reads the current scopes: an address followed right after sign-in,
  // before effects run again, must not fall back to User settings.
  const readerNow = useRef(false); readerNow.current = reader;
  useEffect(() => {
    if (!authenticated || !reader) return;
    let active = true;
    api('info').then(info => { if (active) setHostStackBuilt(Array.isArray(info.backends) && info.backends.includes('zhs')); }).catch(() => {});
    return () => { active = false; };
  }, [authenticated, reader]);
  // What the gateway's daily look found, read once: a build without updates has none.
  const [newVersion, setNewVersion] = useState('');
  useEffect(() => {
    if (!authenticated || principal !== 'admin') { setNewVersion(''); return; }
    let active = true;
    api('update').then(update => { if (active) setNewVersion(update.available?.version ?? ''); }).catch(() => {});
    return () => { active = false; };
  }, [authenticated, principal]);
  useEffect(() => { if (authenticated && connection === 'Reconnecting') void api('session').catch(() => {}); }, [authenticated, connection]);
  useEffect(() => { if (authenticated) heading.current?.focus({preventScroll: true}); }, [authenticated, tab, selected]);
  // Only a read inventory shows that a device is gone: before sign-in `ready` holds with nothing loaded.
  useEffect(() => { if (tab === 'Devices' && scopes.includes('read') && ready && selected && !chosen) { setSelected(null); setNotice(t('The device is no longer in this inventory.')); } }, [ready, resources, scopes, selected, tab]);
  useEffect(() => { if (feed.notice && !recoveryNotice.current) setNotice(feed.notice); }, [feed.notice]);
  useEffect(()=>{
    if(!pendingAction)return;
    const op=operations.find(o=>o.operation_id===pendingAction);
    if(!op||['queued','running'].includes(op.status))return;
    setPendingAction(null);
    // A device command reports how far its result was confirmed, as Operations shows it.
    if(!String(op.action).startsWith('network.')){
      if(op.status!=='succeeded'){setNotice('');setError(op.status==='unknown'?t('Sent, but the device did not confirm it, so the outcome is unknown.'):op.error?.message||t('The command did not complete ({status}).',{status:op.status}));return;}
      const removal=removalNotice(String(op.action));
      if(removal){setNotice(removal);return;}
      const evidence:Json[]=op.evidence||[];
      const observed=evidence.find(e=>e.kind==='observed_state')?.confirmation;
      setNotice(observed==='matched'?t('Done. The device reports the new state.'):observed==='conflicting'?t('The device answered, but it reports a different state than requested.'):observed==='partial'?t('Done. The device reports part of the requested state.'):evidence.some(e=>e.kind==='protocol_response')?t('Done. The device confirmed the command.'):evidence.some(e=>e.kind==='transmitted')?t('Sent. This command gets no confirmation from the device.'):t('Changes saved.'));
      return;
    }
    if(op.status!=='succeeded'){
      const message=op.error?.message||t('Network operation {status}.',{status:op.status});
      // A network that was never created has nothing on its coordinator to start.
      const uncreated=op.action==='network.start'&&networks.some(n=>n.id===op.target?.id&&!n.coordinator_identity&&['coordinator_check_failed','no_saved_network','blank_radio'].includes(n.diagnostic));
      // A host-stack network refused another radio: its card offers the review of the move.
      const otherRadio=op.error?.code==='radio_changed';
      // The card keeps the gateway's own wording under Technical details.
      setNotice('');setError(uncreated?t('The coordinator holds no network to use. Create the network first, or restore a backup.'):otherRadio?t('This radio does not match the network\'s saved coordinator. If you replaced the radio, the gateway can move the network to it and keep its devices paired.'):message);return;
    }
    const checkpoint=op.result?.checkpoint_refresh;
    setNotice(op.action==='network.stop'?checkpoint==='saved'?t('Network stopped. Coordinator snapshot saved.'):op.result?.checkpoint_follow_up?t('Network stopped. Its recovery checkpoint is still being saved.'):checkpoint?t('Network stopped. Review its checkpoint capture outcome.'):t('Network stopped.'):op.action==='network.restart'?t('Network restarted.'):op.action==='network.start'?t('Network started.'):op.action==='network.recover'?t('Coordinator restored. Start the network to use it.'):t('Network operation completed.'));
  },[operations,pendingAction,networks]);
  // Opening a device never loads its network: a device of a network saved on disk shows its
  // stored record, and its network loads only for a change or when asked for live values.
  function openDevice(id: string) { setListAnchor(id); setSelected(id); }
  async function loadNetwork(id: string) {
    const network = networkMap.get(id);
    if (!network?.saved) return;
    setError(''); setNotice(t('Loading {network}…', {network: network.name}));
    try { await command({kind: 'network', id: network.id}, 'network.load', {}, network.revision); setNotice(''); }
    catch (cause) { setNotice(''); setError((cause as Error).message); }
  }
  // Back and forward steps taken so far, and the step the shown state comes from: a render that
  // is older than the latest step must not write its view back into the address.
  const historySteps = useRef(0), [shownStep, setShownStep] = useState(0);
  // The address follows the view (a history entry) and its filters (replaced in place).
  useEffect(() => {
    if (!authenticated || shownStep !== historySteps.current || addressAhead()) return;
    const filters = new URLSearchParams();
    if (['Devices', 'Batteries', 'Left network', 'Interview failed', 'Removed devices'].includes(tab) && !selected) {
      if (deviceNetwork) filters.set('network', deviceNetwork);
      if (availability && tab === 'Devices') filters.set('status', availability);
    }
    const route = readRoute();
    if (route.tab !== tab || route.device !== selected || (tab === 'Devices' && selected && route.deviceView !== view) || (tab === 'Networks' && route.networkView !== networkView)) showRoute(tab, selected, view, networkView, filters);
  }, [authenticated, tab, selected, view, networkView]);
  useEffect(() => { if (authenticated && !selected && shownStep === historySteps.current && !addressAhead()) setRouteParams({network: deviceNetwork, status: tab === 'Devices' ? availability : ''}); }, [authenticated, deviceNetwork, availability]);
  // Back, forward and an edited address show the view they name; a credential without read
  // stays in User settings.
  useEffect(() => {
    const follow = () => {
      addressFollowed();
      historySteps.current += 1; setShownStep(historySteps.current);
      const route = readRoute(), readable = readerNow.current || route.tab === 'Settings';
      setTab(readable ? route.tab : 'Settings'); setSelected(readable ? route.device : null); setDeviceView({device: readable ? route.device : null, view: route.deviceView}); setNetworkView(route.networkView);
      setDeviceNetwork(route.params.get('network') ?? ''); setAvailability(route.params.get('status') ?? '');
      setNotice(''); setError('');
    };
    window.addEventListener('popstate', follow);
    return () => window.removeEventListener('popstate', follow);
  }, []);
  function signedIn(session: Json, open: boolean) { setError(''); setOpenAccess(open); sessionReady(session); setAuthenticated(true); }
  async function act(target: Json, action: string, args: Json, revision?: string) {
    recoveryNotice.current = false;
    setError(''); setNotice(''); setPendingAction(null);
    try {
      // A device whose network went back to disk while its page stayed open loads it again first.
      const owner = target.kind === 'resource' ? resources.find(r => r.id === target.id) : target.kind === 'component' ? resources.find(r => r.components.some((c: Json) => c.id === target.id)) : undefined;
      const network = owner && networkMap.get(owner.network_id);
      if (network?.saved) await command({kind: 'network', id: network.id}, 'network.load', {}, network.revision);
      // A Start that finds its radio blank restores the network within the Start's own deadline,
      // so it gets a recovery's time: a Z-Stack restore over TCP took 82.7 s (2026-10-22).
      const accepted = await command(target, action, args, revision, ['network.stop','network.restart'].includes(action) ? 45000 : ['network.recover','network.create','network.start'].includes(action) ? 120000 : undefined); if(['queued','running'].includes(accepted.status))setPendingAction(accepted.operation_id); setNotice(accepted.status === 'succeeded' ? removalNotice(action) ?? t('Changes saved.') : t('Command accepted. Waiting for the coordinator outcome.')); return true; }
    catch (error) { setError((error as Error).message); return false; }
  }
  async function logout() {
    try { await api('session', {method: 'DELETE'}); }
    finally { setCsrf(''); setAuthenticated(false); setVisible([]); setSelected(null); setError(''); setNotice(''); setPendingAction(null); setReplacement(null); recoveryNotice.current = false; }
  }
  if (checkingSession || !languageReady) return <main class="login"><p role="status">{t('Connecting to your gateway…')}</p></main>;
  if (!authenticated) return <main class="login"><div class="brand">z<span>ee</span>sm</div><p class="eyebrow">{t('Your Zigbee network. Your control.')}</p>{error && <p class="error" role="alert">{error}</p>}<SignIn onSession={signedIn}/><small>{t('Local control · No account · No cloud')}</small><LanguagePicker language={language} languages={languages} onChange={locale => { pickedAtSignIn.current = locale; void chooseLanguage(locale); }}/></main>;
  // Remount on a language change so memoized labels in every view are rebuilt.
  const go = (name: string) => { recoveryNotice.current = false; setPendingAction(null); setTab(name); setSelected(null); setNotice(''); setError(''); };
  const pendingOperations = operations.filter(operation => ['queued', 'running'].includes(operation.status)).length;
  const section = sectionOf(tab), sectionTitle = section === tab ? tabLabel(tab) : `${tabLabel(section)} / ${viewLabel(tab)}`;
  const notifying = reader && appSettings.loaded && prefs.notifications.presentation !== 'off';
  return <SettingsContext.Provider value={appSettings}><div class="shell" key={language}><a class="skip-link" href="#content" onClick={event => { event.preventDefault(); document.getElementById('content')?.focus(); }}>{t('Skip to content')}</a><aside><a class="brand" href="#content">z<span>ee</span>sm</a>{/* English expansion in every language so the ZEESM letters stay marked. */}<p class="eyebrow tagline"><span>Z</span>igb<span>ee</span> <span>s</span>ystem <span>m</span>anager</p><nav aria-label={t('Main navigation')}>{(scopes.includes('read') ? ['Devices', 'Networks', ...(scopes.includes('configuration.manage') && hostStackBuilt ? ['Host stack'] : []), 'Groups', 'Supported devices', 'Diagnostics', ...(scopes.includes('configuration.manage') ? ['Configuration'] : []), 'Settings'] : ['Settings']).map(name => <button key={name} aria-current={section === name ? 'page' : undefined} class={section === name ? 'active' : ''} onClick={() => go(name)}>{tabLabel(name)}</button>)}</nav><div class="sidebar-bottom">{newVersion && section !== 'Settings' && <button type="button" class="link new-version" onClick={() => go('Settings')}>{t('Version {version} is available', {version: newVersion})}</button>}<span aria-hidden="true" class={`dot ${connection === 'Connected' ? 'green' : ''}`}/><span role="status" aria-label={t('Live updates from zeesm')} title={t('Whether this page receives live updates from the zeesm service. Updates pause while the tab is hidden.')}>{scopes.includes('read') ? connectionLabel(connection) : t('Authenticated')}</span><span id="notification-bell"/><LanguagePicker followBrowser={reader} language={reader && prefs.language === null ? '' : language} languages={languages} onChange={locale => reader ? appSettings.update(old => ({...old, language: locale || null})) : void chooseLanguage(locale)}/>{!openAccess && <button onClick={logout}>{t('Sign out')}</button>}</div></aside>
    <main class="workspace" id="content" tabIndex={-1}><header><div><p class="eyebrow">{t('Gateway / {section}', {section: sectionTitle})}</p><h1 ref={heading} tabIndex={-1}>{chosen?.name || tabLabel(section)}</h1></div><span class="badge">{tn(networks.length, '{running} of {count} Zigbee network running', '{running} of {count} Zigbee networks running', {running: networks.filter(network => network.state === 'ready').length})}</span></header>
      <div class="feedback" aria-live="polite">{error || feed.error || appSettings.error ? <p class="error" role="alert">{error || feed.error || appSettings.error}</p> : notice ? <p>{notice}</p> : <p>{t('Changes appear as the coordinator reports them.')}</p>}</div>
      {!ready ? <p role="status">{connection === 'Paused' ? t('Live updates are paused while this tab is hidden. This view loads when you return to the tab.') : t('Loading…')}</p> : <Suspense fallback={<p role="status">{t('Loading view…')}</p>}>
        {!(tab === 'Devices' && chosen) && <SectionViews tab={tab} scopes={scopes} counts={{'Left network': departed.length, 'Interview failed': failedInterview.length}} onChange={go}/>}
        {replacement && ['Devices', 'Removed devices'].includes(tab) && <ReplaceProgress started={replacement} operations={operations} onClose={() => setReplacement(null)} onStarted={setReplacement}/>}
        {tab === 'Devices' && !chosen && <>{networks.length > 0 && <DeviceNetworks networks={networks} resources={current} value={deviceNetwork} onChange={setDeviceNetwork}><NetworkPairing networks={networks} value={deviceNetwork} canManage={scopes.includes('network.manage')} act={act}/><AvailabilitySwitch resources={inNetwork} value={availability} onChange={setAvailability}/></DeviceNetworks>}<div class="toolbar"><input aria-label={t('Search devices')} placeholder={t('Search devices, models or manufacturers')} value={search} onInput={event => setSearch(event.currentTarget.value)}/><div class="toolbar-end"><span>{tn(filtered.length, '{count} device', '{count} devices')}{pendingOperations > 0 && ` · ${tn(pendingOperations, '{count} operation pending', '{count} operations pending')}`}</span><DeviceViewSwitch/></div></div><DeviceList items={filtered} observations={observations} actions={actions} seen={seen} networks={networkMap} showNetwork={!deviceNetwork && networks.length > 1} act={act} api={api} canManage={scopes.includes('network.manage')} onVisible={inventoryVisible} initialId={listAnchor} onSelect={id => void openDevice(id)}/>{!filtered.length && (networks.some(network => network.coordinator_identity) ? <p class="empty">{t('No matching devices. Check that the Zigbee network is running, and open pairing to add devices.')}</p> : <SetupHint canConfigure={scopes.includes('configuration.manage')} onSetup={() => { go('Networks'); setNetworkView('setup'); }}/>)}{failedInterview.length > 0 && <p class="muted interview-waiting">{tn(failedInterview.length, '{count} device could not be identified and waits in Interview failed.', '{count} devices could not be identified and wait in Interview failed.')} <button class="link" onClick={() => go('Interview failed')}>{t('Show them')}</button></p>}</>}
        {tab === 'Interview failed' && <><p class="muted">{t('These devices joined, but zeesm could not read what they are, so they cannot be controlled yet. Wake a battery device, for example by pressing its button, and choose Re-interview.')}</p><div class="toolbar"><input aria-label={t('Search devices')} placeholder={t('Search devices, models or manufacturers')} value={search} onInput={event => setSearch(event.currentTarget.value)}/><div class="toolbar-end"><span>{tn(filtered.length, '{count} device', '{count} devices')}</span><DeviceViewSwitch/></div></div><DeviceList items={filtered} observations={observations} actions={actions} seen={seen} networks={networkMap} showNetwork={!deviceNetwork && networks.length > 1} act={act} api={api} canManage={scopes.includes('network.manage')} onVisible={inventoryVisible} initialId={listAnchor} onSelect={id => { setTab('Devices'); void openDevice(id); }}/>{!filtered.length && <p class="empty">{t('No device is waiting for a re-interview.')}</p>}</>}
        {tab === 'Devices' && chosen && <DeviceDetails stored={networkMap.get(chosen.network_id)?.saved ? networkMap.get(chosen.network_id) : undefined} loadNetwork={() => void loadNetwork(chosen.network_id)} resource={chosen} observations={observations} events={feed.deviceEvents} eventGap={feed.eventGap} scopes={scopes} view={view} onView={next => setDeviceView({device: chosen.id, view: next})} act={act} back={() => setSelected(null)} onReplace={started => { setReplacement(started); setSelected(started.newId); }}/>}
        {tab === 'Left network' && <LeftDevices networks={networks} items={filtered} total={departed} network={deviceNetwork} onNetwork={setDeviceNetwork} search={search} onSearch={setSearch}>
          <DeviceList items={filtered} observations={observations} actions={actions} seen={seen} movedTo={movedTo} networks={networkMap} showNetwork={!deviceNetwork && networks.length > 1} act={act} api={api} canManage={scopes.includes('network.manage')} onVisible={inventoryVisible} initialId={listAnchor} onSelect={id => { setTab('Devices'); void openDevice(id); }}/>
        </LeftDevices>}
        {tab === 'Batteries' && <Batteries api={api} networks={networks} network={deviceNetwork} onNetwork={setDeviceNetwork} onOpen={id => { setTab('Devices'); setNotice(''); setError(''); void openDevice(id); }}/>}
        {tab === 'Removed devices' && <RemovedDevices api={api} networks={networks} network={deviceNetwork} onNetwork={setDeviceNetwork} canManage={scopes.includes('network.manage')} onReplace={setReplacement} onRestored={id => { recoveryNotice.current = true; setTab('Devices'); setSelected(id); setDeviceView({device: id, view: 'maintenance'}); setNotice(t('Record restored. Re-interview this device before control.')); }}/>}
        {tab === 'Networks' && <Networks view={networkView} onView={setNetworkView} items={networks} act={act} canManage={scopes.includes('network.manage')} canConfigure={scopes.includes('configuration.manage')} canBackup={scopes.includes('backup.manage')} operations={operations} openDevice={id => { recoveryNotice.current = false; setTab('Devices'); setSelected(id); setNotice(''); setError(''); }} openDevices={() => go('Devices')}/>}
        {tab === 'Groups' && <Groups groups={loadedRecords.groups} resources={loadedRecords.resources} networks={loadedNetworks} operations={operations} act={act}/>}
        {tab === 'Bindings' && <Bindings bindings={loadedRecords.bindings} groups={loadedRecords.groups} resources={loadedRecords.resources} networks={loadedNetworks} operations={operations} canManage={scopes.includes('network.manage')} act={act}/>}
        {tab === 'Scenes' && <Scenes scenes={loadedRecords.scenes} groups={loadedRecords.groups} resources={loadedRecords.resources} networks={loadedNetworks} operations={operations} act={act}/>}
        {tab === 'Operations' && <Operations items={operations}/>}
        {tab === 'Supported devices' && <SupportedDevices/>}
        {tab === 'Profiles' && <Profiles canManage={scopes.includes('profiles.manage')}/>}
        {tab === 'Settings' && <Settings admin={principal === 'admin'} reader={reader} networks={networks} resources={current} onAccess={setOpenAccess}/>}
        {tab === 'Connectors' && scopes.includes('configuration.manage') && <Connectors/>}
        {tab === 'Configuration' && scopes.includes('configuration.manage') && <Configuration places={{networks: () => go('Networks'), connectors: () => go('Connectors'), host_stack: () => go('Host stack')}}/>}
        {tab === 'Host stack' && scopes.includes('configuration.manage') && <HostStack networks={networks} operations={operations} openNetworks={() => { go('Networks'); setNetworkView('networks'); }} openCoordinators={() => { go('Networks'); setNetworkView('coordinators'); }}/>}
        {tab === 'Diagnostics' && <Diagnostics items={networks} act={act}/>}
        {tab === 'Logs' && (scopes.includes('diagnostics') ? <Logs networks={networks}/> : <p class="empty">{t('Reading the gateway log needs the diagnostics permission.')}</p>)}
        {tab === 'Traffic' && <Traffic networks={networks} resources={resources} canManage={scopes.includes('network.manage')} openDevice={id => { go('Devices'); void openDevice(id); }}/>}
        {tab === 'Activity' && <Activity rows={feed.activity} settings={activity} onSettings={setActivity} resources={resources} networks={networks}/>}
      </Suspense>}
      <footer><span>zeesm · {t('Zigbee system manager')}</span>{reader && <BuildInfo/>}</footer>
    </main>
    {notifying && <Suspense fallback={null}><Notifications resources={resources} networks={networks} onOpenDevice={id => { go('Devices'); void openDevice(id); }} onOpenActivity={() => go('Activity')} onOpenSettings={() => go('Settings')}/></Suspense>}
  </div></SettingsContext.Provider>;
}
render(<App/>, document.getElementById('app')!);
