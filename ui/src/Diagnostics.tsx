import {Fragment} from 'preact';
import {useEffect, useState} from 'preact/hooks';
import {api, type Json} from './api';
import {formatDate, formatNumber, t, tn} from './i18n';
import {networkStateLabel, networkStateTone, statusClass} from './labels';

const adapters: Record<string, string> = {znp: 'TI ZNP', ezsp: 'Silicon Labs EZSP', ember: 'Silicon Labs Ember', espzb: 'Espressif ESPZB', zhs: 'ZigbeeHostStack', deconz: 'deCONZ', xbee: 'Digi XBee'};
const adapter = (backend: string) => backend === 'emulator' ? t('Coordinator emulator') : adapters[backend] ?? backend;
function size(bytes: number | null | undefined) {
  if (bytes == null) return t('Unavailable');
  return bytes >= 1073741824 ? t('{value} GiB', {value: formatNumber(bytes / 1073741824, {maximumFractionDigits: 1})}) : t('{value} MiB', {value: formatNumber(bytes / 1048576, {maximumFractionDigits: 1})});
}
// Amounts under 1 MiB in KiB, and under 1 KiB in bytes, so small parts do not read as zero.
function amount(bytes: number | null | undefined) {
  if (bytes == null || bytes >= 1048576) return size(bytes);
  if (bytes < 1024) return tn(bytes, '{count} byte', '{count} bytes');
  return t('{value} KiB', {value: formatNumber(bytes / 1024, {maximumFractionDigits: 0})});
}
function duration(seconds: number | null | undefined) {
  if (seconds == null) return t('Not running');
  const days = Math.floor(seconds / 86400), hours = Math.floor(seconds % 86400 / 3600), minutes = Math.floor(seconds % 3600 / 60);
  return days ? t('{days} d {hours} h', {days, hours}) : hours ? t('{hours} h {minutes} min', {hours, minutes}) : t('{minutes} min', {minutes});
}
const Tile = ({label, value, detail}: {label: string; value: string; detail?: string | string[]}) => <div class="runtime-tile"><span>{label}</span><strong>{value}</strong>{[detail ?? []].flat().map(line => <small key={line}>{line}</small>)}</div>;

// The memory tile: memory only zeesm uses, everything resident, and the gateway's data. Its
// details open inside the tile, which then spans the row.
function MemoryTile({process, memory, open, toggle}: {process: Json; memory: Json | null; open: boolean; toggle: () => void}) {
  return <div class={open ? 'runtime-tile runtime-tile-open' : 'runtime-tile'}>
    <span>{t('Memory in use')}</span><strong>{size(process.private_resident_bytes)}</strong>
    <small>{t('{value} with shared code', {value: size(process.rss_bytes)})}</small>
    {process.data_bytes != null && <button class="link runtime-memory-toggle" aria-expanded={open} aria-controls="runtime-memory" onClick={toggle}>{t('Gateway data {value}, highest {peak}', {value: amount(process.data_bytes), peak: amount(process.data_peak_bytes)})}<span aria-hidden="true">{open ? ' ▾' : ' ▸'}</span></button>}
    {open && process.data_bytes != null && <MemoryDetails process={process} memory={memory}/>}
  </div>;
}
const row = (name: string, value: number | null | undefined, note?: string) => <Fragment key={name}>
  <dt>{name}{note && <small class="muted">{note}</small>}</dt><dd>{amount(value)}</dd>
</Fragment>;
// What the memory figures hold, most important first: memory only zeesm uses, the gateway data
// within it, then the shared program files. The parts are shown to a grant for the whole
// gateway; the rest of the gateway data is computed against the same response, so each section
// adds up.
function MemoryDetails({process, memory}: {process: Json; memory: Json | null}) {
  const inUse = process.private_resident_bytes, data = process.data_bytes;
  const running = inUse != null ? inUse - data : null;
  const shared = process.rss_bytes != null && inUse != null ? process.rss_bytes - inUse : null;
  const program = process.program_resident_bytes, libraries = shared != null && program != null ? shared - program : null;
  const parts: [string, string, string?][] = [
    ['devices', t('Device records'), t('Your devices, their descriptions and settings')],
    ['readings', t('Current readings'), t('The latest value of each property')],
    ['network_map', t('Network map'), t('The last network map scan')],
    ['groups_scenes_bindings', t('Groups, scenes and bindings')],
    ['operations', t('Operations'), t('Commands in progress and recent results')],
    ['event_replay', t('Recent changes kept for clients'), t('The last minute of changes, kept only while apps follow them; at most 8 MiB')],
    ['logs', t('Log lines'), t('The newest 1,024 lines; at most 256 KiB')],
    ['database', t('Database cache'), t('Pages of the database file kept in memory; at most 256 KiB after start-up')],
  ];
  const heading = (name: string, value: number | null | undefined) => <h4>{name}<span>{amount(value)}</span></h4>;
  return <div id="runtime-memory" class="runtime-memory-details">
    <section aria-label={t('Memory in use')}>
      {heading(t('Memory in use'), inUse)}
      <p class="muted">{t('Memory only zeesm uses. The system cannot free it: when memory runs short it can only move it to the page file or swap, which slows zeesm down.')}</p>
      <dl class="runtime-memory">
        {running != null && running >= 0 && row(t('Thread stacks, spare heap space and program data'), running, t('What zeesm needs to run; it changes little with the number of devices'))}
        {row(t('Gateway data'), data, t('Highest since start: {peak}', {peak: amount(process.data_peak_bytes)}))}
      </dl>
    </section>
    <section aria-label={t('Gateway data')}>
      {heading(t('Gateway data'), data)}
      <p class="muted">{t('zeesm’s own data about your networks and devices, part of memory in use. It grows with devices and activity; recent changes, log lines and the database cache have fixed limits.')}</p>
      {memory ? <>
        <dl class="runtime-memory">
          {parts.map(([key, name, note]) => row(name, memory.parts[key], note))}
          {memory.other_bytes != null && row(t('Other gateway data'), memory.other_bytes, t('Radio connections, connectors and what the estimates above leave out'))}
        </dl>
        <p class="muted">{t('Measured at {time}; each part is an estimate.', {time: formatDate(memory.measured_at)})}</p>
      </> : <p class="muted">{t('The parts of the gateway data are shown to accounts with access to every network.')}</p>}
    </section>
    <section aria-label={t('Shared code')}>
      {heading(t('Shared code'), shared)}
      <p class="muted">{t('Program files the system keeps in memory: zeesm’s code and the system libraries it uses, which other programs use too. The system can drop these pages whenever it needs memory and read them again from the files, so they are not memory only zeesm needs.')}</p>
      <dl class="runtime-memory">
        {program != null && row(t('zeesm program code'), program)}
        {libraries != null && libraries >= 0 && row(t('System libraries and other files'), libraries, t('Shared with other programs'))}
        {row(t('Total with shared code'), process.rss_bytes)}
      </dl>
    </section>
  </div>;
}

function NetworkFacts({network}: {network: Json}) {
  const roles = network.roles;
  return <dl>
    <dt>{t('Uptime')}</dt><dd>{duration(network.ready_seconds)}</dd>
    <dt>{t('Channel')}</dt><dd>{network.channel}</dd>
    <dt>{t('Adapter')}</dt><dd>{adapter(network.backend)}</dd>
    <dt>{t('Devices')}</dt><dd>{t('{online} online of {total}', {online: network.devices_online, total: network.devices})}</dd>
    <dt>{t('Device roles')}</dt><dd>{roles ? t('{routers} routers · {end_devices} end devices · {unknown} not seen in the map', {routers: roles.routers, end_devices: roles.end_devices, unknown: roles.unknown}) : t('Run a network map scan to see routers and end devices.')}</dd>
    <dt>{t('Battery-powered')}</dt><dd>{network.battery_powered}</dd>
    {network.pan_id != null && <><dt>{t('PAN ID')}</dt><dd>{`0x${network.pan_id.toString(16).padStart(4, '0')}`}</dd></>}
    {network.diagnostic && <><dt>{t('Diagnostic')}</dt><dd>{network.diagnostic}</dd></>}
    {network.logging && <LogOutput logging={network.logging}/>}
    {network.serial_link && <SerialLink link={network.serial_link}/>}
  </dl>;
}
// What an EmberZNet radio did on its serial link that the gateway survived, since the network started.
function SerialLink({link}: {link: Json}) {
  return <>
    <dt>{t('Radio busy signals')}</dt><dd>{formatNumber(Number(link.not_ready))}<small class="muted">{t('Times the radio reported full receive buffers since the network started. It recovers on its own.')}</small></dd>
    <dt>{t('Invalid frames from the radio')}</dt><dd>{formatNumber(Number(link.reserved_control))}<small class="muted">{t('Acknowledgements with a reserved bit set, discarded. A rising count points to a radio firmware fault.')}</small></dd>
  </>;
}
// The network's log level and the verbose lines its per-network limit dropped.
function LogOutput({logging}: {logging: Json}) {
  const level = logging.level == null || logging.expired ? t('Gateway default') : logging.expires_at ? t('{level} until {time}', {level: logging.level, time: formatDate(logging.expires_at)}) : logging.level;
  const dropped = Number(logging.verbose_dropped);
  return <>
    <dt>{t('Log level')}</dt><dd>{level}</dd>
    <dt>{t('Dropped log lines')}</dt><dd>{dropped ? t('{count}, last at {time}', {count: formatNumber(dropped), time: formatDate(logging.last_dropped_at)}) : t('None')}<small class="muted">{t('Debug and trace lines above {limit} per second are dropped.', {limit: logging.verbose_limit_per_second})}</small></dd>
  </>;
}
function RadioFacts({radio}: {radio: Json}) {
  return <dl>
    <dt>{t('Adapter')}</dt><dd>{adapter(radio.backend)}</dd>
    <dt>{t('Address')}</dt><dd>{radio.address}</dd>
    <dt>{t('Status')}</dt><dd>{radio.in_use ? t('In use') : t('Idle')}</dd>
    {radio.firmware && <><dt>{t('Firmware')}</dt><dd title={radio.firmware_version ? radio.firmware : undefined}>{radio.firmware_version || radio.firmware}</dd></>}
    {radio.ieee && <><dt>{t('Coordinator IEEE')}</dt><dd>{radio.ieee}</dd></>}
    {radio.transmit_power_dbm != null && <><dt>{t('Transmit power')}</dt><dd>{t('{value} dBm', {value: radio.transmit_power_dbm})}</dd></>}
  </dl>;
}
// A coordinator device's radio, named after the device and, on multi-radio devices, the radio.
const radioName = (coordinator: Json, radio: Json) => coordinator.radios.length > 1 && radio.name ? `${coordinator.name} · ${radio.name}` : coordinator.name;

// "Ready: 2 · Stopped: 1", omitting empty states.
const counts = (entries: [string, number][]) => entries.filter(([, count]) => count > 0).map(([status, count]) => t('{status}: {count}', {status: status.charAt(0).toLocaleUpperCase() + status.slice(1), count: formatNumber(count)})).join(' · ');
function reveal(id: string) {
  const card = document.getElementById(id);
  card?.scrollIntoView({behavior: 'smooth', block: 'start'});
  card?.focus({preventScroll: true});
}

// Runtime summary: read when the view opens and on request; never polled.
function Runtime() {
  const [summary, setSummary] = useState<Json | null>(null), [error, setError] = useState(''), [busy, setBusy] = useState(false), [memoryOpen, setMemoryOpen] = useState(false);
  async function load() {
    setBusy(true); setError('');
    try { setSummary(await api('runtime')); } catch (cause) { setError((cause as Error).message); } finally { setBusy(false); }
  }
  useEffect(() => { void load(); }, []);
  if (!summary) return <section class="panel runtime" aria-label={t('Runtime summary')}>{error ? <p class="error" role="alert">{error}</p> : <p role="status">{t('Loading…')}</p>}</section>;
  const {app, process, storage, networks, coordinators, devices} = summary;
  const cpu = process.cpu_percent_since_previous_request != null ? t('{value}%', {value: formatNumber(process.cpu_percent_since_previous_request)}) : process.cpu_percent_average != null ? t('{value}%', {value: formatNumber(process.cpu_percent_average)}) : t('Unavailable');
  const byId = (items: Json[], id: string) => items.find(item => item.id === id);
  const radioOf = (id: string) => coordinators.items.flatMap((coordinator: Json) => coordinator.radios.map((radio: Json) => ({coordinator, radio}))).find((entry: Json) => entry.radio.id === id);
  const radioUse = (radio: Json) => radio.networks.length ? radio.networks.map((link: Json) => link.name).join(', ') : t('No Zigbee network');
  return <div class="runtime">
    <section class="panel" aria-label={t('Application')}>
      <div class="editor-heading"><h2>{t('Application')}</h2><button disabled={busy} onClick={() => void load()}>{busy ? t('Refreshing…') : t('Refresh')}</button></div>
      {error && <p class="error" role="alert">{error}</p>}
      <div class="runtime-tiles">
        <MemoryTile process={process} memory={summary.memory} open={memoryOpen} toggle={() => setMemoryOpen(!memoryOpen)}/>
        <Tile label={t('CPU')} value={cpu} detail={process.cpu_percent_average != null ? t('{average}% average', {average: formatNumber(process.cpu_percent_average)}) : undefined}/>
        <Tile label={t('Program size')} value={size(process.executable_bytes)} detail={t('Database {value}', {value: size(storage.database_bytes)})}/>
        <Tile label={t('Free disk')} value={size(storage.free_bytes)}/>
        <Tile label={t('Uptime')} value={duration(app.uptime_seconds)}/>
        <Tile label={t('Paired devices')} value={formatNumber(devices.total)}/>
      </div>
      <div class="runtime-overview">
        <div class="runtime-overview-box" aria-label={t('Networks overview')}>
          <h3>{tn(networks.configured, '{count} Zigbee network', '{count} Zigbee networks')}</h3>
          <p class="muted">{counts(Object.entries(networks.states as Record<string, number>).map(([state, count]) => [networkStateLabel(state), count]))}</p>
          <ul role="list" class="runtime-list">{networks.items.map((network: Json) => <li key={network.id}>
            <button class="link" onClick={() => reveal(`runtime-network-${network.id}`)}>{network.name}</button>
            <span class={statusClass(networkStateTone(network.state))}>{networkStateLabel(network.state)}</span>
            <span class="muted">{t('{online} online of {total}', {online: network.devices_online, total: network.devices})}</span>
          </li>)}</ul>
        </div>
        <div class="runtime-overview-box" aria-label={t('Coordinators overview')}>
          <h3>{tn(coordinators.configured, '{count} coordinator', '{count} coordinators')}</h3>
          <p class="muted">{counts([[t('In use'), coordinators.in_use], [t('Idle'), coordinators.configured - coordinators.in_use]])}</p>
          <ul role="list" class="runtime-list">{coordinators.items.map((coordinator: Json) => <li key={coordinator.id}>
            <button class="link" onClick={() => reveal(`runtime-coordinator-${coordinator.id}`)}>{coordinator.name}</button>
            <span class={statusClass(coordinator.in_use ? 'success' : '')}>{coordinator.in_use ? t('In use') : t('Idle')}</span>
            <span class="muted">{coordinator.radios.length > 1 ? coordinator.radios.map((radio: Json) => t('{radio}: {use}', {radio: radio.name || adapter(radio.backend), use: radioUse(radio)})).join(' · ') : coordinator.radios[0]?.networks.length ? radioUse(coordinator.radios[0]) : adapter(coordinator.radios[0]?.backend)}</span>
          </li>)}</ul>
        </div>
      </div>
      <p class="muted">{t('Version {version}', {version: app.version})}{app.build.source_commit ? ` · ${app.build.source_commit}` : ''} · {app.build.profile} · {app.build.target} · {tn(summary.operations.active, '{count} active operation', '{count} active operations')}</p>
    </section>
    <section class="panel" aria-label={t('Zigbee networks')}>
      <h2>{t('Zigbee networks')}</h2>
      <p class="muted">{t('{running} running of {configured}', {running: networks.states.ready ?? 0, configured: networks.configured})}</p>
      {!networks.items.length && <p class="empty">{t('No Zigbee networks are configured.')}</p>}
      <div class="runtime-cards">{networks.items.map((network: Json) => {
        const link = radioOf(network.coordinator_id);
        return <article class="runtime-card" key={network.id} id={`runtime-network-${network.id}`} tabIndex={-1} aria-label={t('Network {name}', {name: network.name})}>
          <header><h3>{network.name}</h3><span class={statusClass(networkStateTone(network.state))}>{networkStateLabel(network.state)}</span></header>
          <NetworkFacts network={network}/>
          {link ? <details><summary>{t('Coordinator: {name}', {name: radioName(link.coordinator, link.radio)})}</summary><RadioFacts radio={link.radio}/></details> : <p class="muted">{t('No coordinator assigned.')}</p>}
        </article>;
      })}</div>
    </section>
    <section class="panel" aria-label={t('Coordinators')}>
      <h2>{t('Coordinators')}</h2>
      <p class="muted">{t('{in_use} in use of {configured}', {in_use: coordinators.in_use, configured: coordinators.configured})} · {tn(coordinators.radios, '{count} radio', '{count} radios')}</p>
      {!coordinators.items.length && <p class="empty">{t('No coordinators are registered.')}</p>}
      <div class="runtime-cards">{coordinators.items.map((coordinator: Json) => <article class="runtime-card" key={coordinator.id} id={`runtime-coordinator-${coordinator.id}`} tabIndex={-1} aria-label={t('Coordinator {name}', {name: coordinator.name})}>
        <header><h3>{coordinator.name}</h3><span class={statusClass(coordinator.in_use ? 'success' : '')}>{coordinator.in_use ? t('In use') : t('Idle')}</span></header>
        {coordinator.radios.map((radio: Json) => <div class="runtime-radio" key={radio.id} aria-label={coordinator.radios.length > 1 ? t('Radio {name}', {name: radio.name}) : undefined}>
          {coordinator.radios.length > 1 && <h4>{radio.name}<span class={statusClass(radio.in_use ? 'success' : '')}>{radio.in_use ? t('In use') : t('Idle')}</span></h4>}
          <RadioFacts radio={radio}/>
          {radio.networks.length ? radio.networks.map((link: Json) => {
            const network = byId(networks.items, link.id);
            return <details key={link.id}><summary>{t('Zigbee network: {name}', {name: link.name})}</summary>{network ? <NetworkFacts network={network}/> : <p class="muted">{networkStateLabel(link.state)}</p>}</details>;
          }) : <p class="muted">{t('Not assigned to a Zigbee network.')}</p>}
        </div>)}
      </article>)}</div>
    </section>
  </div>;
}

export default function Diagnostics({items, act}: {items: Json[]; act: (target: Json, action: string, args: Json) => Promise<boolean>}) {
  return <><Runtime/><section class="panel"><h2>{t('Coordinator diagnostics')}</h2><p>{t('Scans run only when requested. Results appear in Operations.')}</p>{items.map(network => <div class="profile" key={network.id}><strong>{network.name}</strong><span class={statusClass(networkStateTone(network.state))}>{networkStateLabel(network.state)}</span><button onClick={() => act({kind: 'network', id: network.id}, 'diagnostics.scan', {})}>{t('Run diagnostic scan')}</button></div>)}</section></>;
}
