// Dev-only fake gateway: replaces fetch('/api/v1/...') and the /api/v1/ws stream with sample data.
// Loaded only by `npm run dev:mock` (see vite.config.ts); never part of a build.
type Json = Record<string, any>;
const now = Date.now(), ago = (s: number) => new Date(now - s * 1000).toISOString();

const coordinators = [
  {id: 'coord-slzb06', name: 'SLZB-06 (living room)', model: 'SLZB-06', radios: [{id: 'radio-slzb06', name: '', backend: 'ezsp', transport: 'tcp:192.168.1.40:6638'}]},
  {id: 'coord-mr3', name: 'SLZB-MR3 (garage)', model: 'SLZB-MR3', radios: [
    {id: 'radio-mr3-a', name: 'EFR32MG24', backend: 'ember', transport: 'tcp:192.168.1.41:6638'},
    {id: 'radio-mr3-b', name: 'CC2674', backend: 'znp', transport: 'tcp:192.168.1.41:7638'}]},
  {id: 'coord-usb', name: 'Sonoff Dongle-E', model: null, radios: [{id: 'radio-usb', name: '', backend: 'ember', transport: 'serial:COM5'}]},
  {id: 'coord-spare', name: 'Spare CC2652P stick', model: null, radios: [{id: 'radio-spare', name: '', backend: 'znp', transport: 'serial:COM7'}]},
  {id: 'coord-poe', name: 'SLZB-06Mg24 (workshop)', model: 'SLZB-06Mg24', radios: [{id: 'radio-poe', name: '', backend: 'zhs', transport: 'tcp:192.168.1.44:6638'}]},
  {id: 'coord-idle', name: 'SLZB-07 (drawer)', model: 'SLZB-07', radios: [{id: 'radio-idle', name: '', backend: 'ember', transport: 'serial:COM9'}]},
  {id: 'coord-hub', name: 'SMHUB radio', model: null, radios: [{id: 'radio-hub', name: '', backend: 'znp', transport: 'serial:/dev/ttyS1'}]},
];
const caps = {permit_join_scope: 'network', network_create: true, channel_management: true, permit_join_via_router: true, install_codes: true, security_backup: true, security_restore: true, max_aps_payload: 82, transmit_power_dbm: 10, protocol_version: 13, api_framing: 'ash'};
const identity = (n: number) => ({coordinator_ieee: `00:12:4b:00:2a:${n}0:c1:0${n}`, extended_pan_id: `dd:dd:dd:dd:dd:dd:dd:0${n}`, pan_id: 0x1a60 + n});
const base = {desired_state: 'running', autostart: true, reconnect: true, reconnect_limit_seconds: 600, transmit_power_dbm: null, zigbee_version: '3.0', revision: 'r1', saved: false};
const networks: Json[] = [
  {...base, id: 'net-home', name: 'Home', state: 'ready', coordinator_id: 'radio-slzb06', coordinator_name: 'SLZB-06 (living room)', backend: 'ezsp', channel: 15, firmware: 'EmberZNet 7.4.4.0 build 0', firmware_version: '7.4.4.0', coordinator_identity: identity(1), capabilities: caps, permit_join_until: new Date(now + 45000).toISOString(), devices: 7, devices_online: 6},
  {...base, id: 'net-garage', name: 'Garage & garden', state: 'ready', coordinator_id: 'radio-mr3-a', coordinator_name: 'SLZB-MR3 (garage)', backend: 'ember', channel: 20, firmware: 'EmberZNet 8.0.2.0', firmware_version: '8.0.2.0', zigbee4_keys: true, key_table: {used: 3, size: 128, captured_at: ago(3600)}, coordinator_identity: identity(2), capabilities: {...caps, transmit_power_dbm: 20}, transmit_power_dbm: 20},
  {...base, id: 'net-office', name: 'Office', state: 'stopped', desired_state: 'stopped', autostart: false, coordinator_id: 'radio-usb', coordinator_name: 'Sonoff Dongle-E', backend: 'ember', channel: 25, firmware: 'EmberZNet 7.4.3.0', firmware_version: '7.4.3.0', coordinator_identity: identity(3)},
  {...base, id: 'net-lab', name: 'Lab bench', state: 'disconnected', coordinator_id: 'radio-mr3-b', coordinator_name: 'SLZB-MR3 (garage)', backend: 'znp', channel: 11, firmware: 'Z-Stack 20240710', coordinator_identity: identity(4), error: 'Coordinator at tcp:192.168.1.41:7638 did not answer.', reconnect_status: {status: 'reconnecting', attempt: 4, since: ago(140), next_attempt_at: new Date(now + 20000).toISOString(), give_up_at: new Date(now + 460000).toISOString()}},
  {...base, id: 'net-new', name: 'Guest house', state: 'stopped', desired_state: 'stopped', coordinator_id: 'radio-spare', coordinator_name: 'Spare CC2652P stick', backend: 'znp', channel: null, firmware: null, coordinator_identity: null},
  {...base, id: 'net-starting', name: 'Workshop', state: 'startup', coordinator_id: 'radio-poe', coordinator_name: 'SLZB-06Mg24 (workshop)', backend: 'zhs', channel: 15, firmware: null, coordinator_identity: identity(5), lifecycle_operation: 'op-start-workshop', progress: {stage: 'starting', completed: 2, total: 5}},
  {...base, id: 'net-archive', name: 'Old flat', state: 'stopped', desired_state: 'stopped', saved: true, device_count: 14, coordinator_id: null},
  // Start found the radio holding a network another application formed: the card offers to
  // overwrite it with this network's last backup.
  {...base, id: 'net-hub', name: 'SMHUB test network', state: 'stopped', desired_state: 'stopped', coordinator_id: 'radio-hub', coordinator_name: 'SMHUB radio', backend: 'znp', channel: 25, firmware: 'Z-Stack 20260310', coordinator_identity: identity(6), diagnostic: 'identity_mismatch',
    error: 'The coordinator radio holds a different Zigbee network, so the network was not started and nothing was written to the radio. Overwriting the radio erases that network and writes this network\'s latest checkpoint onto it.',
    blank_radio: {checkpoint: {available: true}, archive: {available: false, reason: 'coordinator_not_blank'}, create_new: {available: false, reason: 'coordinator_not_blank'}, devices: 3,
      other_network: {coordinator_ieee: '0x00124b0000000000', extended_pan_id: '0xdd0df0adde000011', pan_id: 0x1111}}},
  {...base, id: 'net-archive2', name: 'Summer cottage', state: 'stopped', desired_state: 'stopped', saved: true, device_count: 5, coordinator_id: 'radio-spare', coordinator_name: 'Spare CC2652P stick'},
];

let componentSeq = 0;
const prop = (unit?: string, label?: string) => ({type: 'number', access: 'read', ...(unit ? {unit} : {}), ...(label ? {label} : {})});
const cap = {
  switch: {id: 'zeesm.switch', properties: {on: {type: 'boolean', access: 'read,write'}}},
  level: {id: 'zeesm.level', properties: {level: {type: 'number', access: 'read,write', minimum: 0, maximum: 254}}},
  temp: {id: 'zeesm.temperature', properties: {temperature: prop('°C')}},
  humidity: {id: 'zeesm.humidity', properties: {humidity: prop('%')}},
  battery: {id: 'zeesm.battery', properties: {battery: prop('%')}},
  contact: {id: 'zeesm.contact', properties: {contact: {type: 'boolean', access: 'read', label: 'Contact'}}},
  occupancy: {id: 'zeesm.occupancy', properties: {occupancy: {type: 'boolean', access: 'read'}}},
  power: {id: 'zeesm.metering', properties: {power: prop('W'), energy: prop('kWh')}},
  leak: {id: 'zeesm.water_leak', properties: {water_leak: {type: 'boolean', access: 'read', label: 'Leak'}}},
  button: {id: 'zeesm.button', properties: {}, events: {action: {type: 'object'}, gap: {type: 'object'}}},
};
const resources: Json[] = [], state: Json = {};
function device(network: string, name: string, manufacturer: string, model: string, comps: [string, Json[], Json][], extra: Json = {}) {
  const n = resources.length + 1, id = `dev-${n}`;
  const components = comps.map(([key, capabilities, values]) => {
    const cid = `cmp-${++componentSeq}`;
    for (const [p, v] of Object.entries(values)) state[`${cid}/${p}`] = {value: v, quality: 'known', observed_at: ago(30 + n * 47)};
    return {id: cid, key, capabilities};
  });
  resources.push({id, network_id: network, name, manufacturer, model, availability: 'online', interview: 'complete', revision: 'r1', profile_id: `${manufacturer.toLowerCase().replace(/\W+/g, '-')}.${model.toLowerCase()}`, external_ids: {ieee: `a4:c1:38:00:00:${String(n).padStart(2, '0')}:7e:1f`}, ha_exposure: 'default', components, ...extra});
}
device('net-home', 'Living room ceiling', 'IKEA of Sweden', 'LED2101G4', [['light', [cap.switch, cap.level], {on: true, level: 180}]]);
device('net-home', 'Kitchen plug', 'SONOFF', 'S60ZBTPF', [['plug', [cap.switch, cap.power], {on: false, power: 0, energy: 12.4}]]);
device('net-home', 'Bedroom climate', 'Aqara', 'WSDCGQ11LM', [['sensor', [cap.temp, cap.humidity, cap.battery], {temperature: 21.4, humidity: 48, battery: 87}]]);
device('net-home', 'Front door', 'Aqara', 'MCCGQ11LM', [['sensor', [cap.contact, cap.battery], {contact: true, battery: 64}]]);
device('net-home', 'Hallway motion', 'Philips', 'SML001', [['sensor', [cap.occupancy, cap.battery], {occupancy: false, battery: 12}]]);
device('net-home', 'Bathroom leak', 'Tuya', 'TS0207', [['sensor', [cap.leak, cap.battery], {}]], {interview: 'incomplete'});
device('net-home', 'Desk double switch', 'Tuya', 'TS0002', [['l1', [cap.switch], {on: true}], ['l2', [cap.switch], {on: false}]], {availability: 'offline'});
device('net-garage', 'Garage door sensor', 'Aqara', 'MCCGQ14LM', [['sensor', [cap.contact, cap.battery], {contact: false, battery: 95}]]);
device('net-garage', 'Garden socket', 'Innr', 'SP 240', [['plug', [cap.switch, cap.power], {on: true, power: 412.5, energy: 88.1}]]);
device('net-garage', 'Greenhouse climate', 'SONOFF', 'SNZB-02D', [['sensor', [cap.temp, cap.humidity, cap.battery], {temperature: 27.9, humidity: 71, battery: 100}]]);
device('net-garage', 'Shed remote', 'IKEA of Sweden', 'E2001/E2002', [['remote', [cap.button, cap.battery], {battery: 40}]]);
device('net-garage', 'Driveway light', 'Philips', 'LCA001', [['light', [cap.switch, cap.level], {}]], {interview: 'failed'});
device('net-office', 'Office lamp', 'IKEA of Sweden', 'LED1836G9', [['light', [cap.switch, cap.level], {on: false, level: 254}]], {availability: 'unavailable'});
device('net-office', 'Office climate', 'Aqara', 'TVOC', [['sensor', [cap.temp, cap.humidity, cap.battery], {temperature: 23.1, humidity: 39, battery: 70}]], {availability: 'unavailable'});
device('net-lab', 'Test router', 'SMLIGHT', 'SLZB-06 router', [['router', [cap.switch], {on: true}]], {availability: 'offline'});
device('net-lab', 'Prototype sensor', 'DIY', 'ptvo.switch', [['sensor', [cap.temp], {temperature: 19.0}]], {availability: 'offline', left_at: ago(7200)});
device('net-home', 'Old hall switch', 'Tuya', 'TS0011', [['switch', [cap.switch], {on: false}]], {availability: 'unavailable', left_at: ago(3 * 86400)});
device('net-garage', 'Gate sensor', 'Aqara', 'MCCGQ11LM', [['sensor', [cap.contact, cap.battery], {contact: true, battery: 9}]], {availability: 'offline', left_at: ago(26 * 3600)});
// The gate sensor left Garage & garden and joined Home: same IEEE address, new record.
device('net-home', 'Gate sensor (Home)', 'Aqara', 'MCCGQ11LM', [['sensor', [cap.contact, cap.battery], {contact: false, battery: 9}]]);
resources[resources.length - 1].external_ids = {...resources.find(r => r.name === 'Gate sensor')!.external_ids};
device('net-home', 'Kitchen climate', 'eWeLink', 'SNZB-02P', [['temperature', [cap.temp], {temperature: 24}], ['humidity', [cap.humidity], {humidity: 52}], ['battery', [cap.battery], {battery: 100}]]);
device('net-home', 'Hall button', 'eWeLink', 'SNZB-01P', [['battery', [cap.battery], {battery: 100}], ['on_off_actions', [cap.button], {}]]);
device('net-garage', 'Tool chest vibration', 'LUMI', 'lumi.vibration.agl01', [['vibration', [cap.button], {}], ['vendor', [{id: 'zeesm.vendor.aqara', properties: {battery: prop('%')}}], {battery: 82}]]);
device('net-archive', 'Old flat hallway', 'IKEA of Sweden', 'LED1623G12', [['light', [cap.switch, cap.level], {on: false, level: 100}]], {availability: 'unavailable'});
device('net-archive', 'Old flat thermometer', 'Aqara', 'WSDCGQ11LM', [['sensor', [cap.temp, cap.humidity, cap.battery], {temperature: 18.2, humidity: 60, battery: 40}]], {availability: 'unavailable'});
device('net-archive2', 'Cottage door sensor', 'Aqara', 'MCCGQ11LM', [['sensor', [cap.contact, cap.battery], {contact: true, battery: 27}]], {availability: 'unavailable'});
device('net-archive2', 'Cottage boiler plug', 'Innr', 'SP 120', [['plug', [cap.switch, cap.power], {on: false, power: 0}]], {availability: 'unavailable'});
const component = (name: string, key: string) => resources.find(r => r.name === name)!.components.find((c: Json) => c.key === key).id;
const lastActions: Json = {[component('Hall button', 'on_off_actions')]: {event: 'action', action: 'toggle', observed_at: ago(95)}, [component('Shed remote', 'remote')]: {event: 'action', action: 'brightness_up_click', observed_at: ago(3600 * 5)}};
const seen: Json = Object.fromEntries(resources.filter(r => r.availability === 'online').map((r, i) => {
  const lqi = [210, 168, 132, 96, 58, 184, 74][i % 7];
  return [r.id, {at: ago(20 + i * 130), lqi, rssi: Math.round(lqi / 3) - 100, quality: lqi >= 199 ? 'exceptional' : lqi >= 99 ? 'good' : lqi >= 10 ? 'fair' : 'weak'}];
}));
for (const r of resources) for (const k of Object.keys(state)) if (r.availability !== 'online' && r.components.some((c: Json) => k.startsWith(c.id + '/'))) state[k].stale = true;

const groups = [
  {id: 'grp-1', network_id: 'net-home', name: 'Downstairs lights', zigbee_group_id: 1, status: 'confirmed', members: [resources[0].components[0].id], confirmed_members: [resources[0].components[0].id], pending_removals: [], revision: 'r1'},
];
const operations: Json[] = [
  {operation_id: 'op-start-workshop', request_id: 'x1', action: 'network.start', target: {kind: 'network', id: 'net-starting'}, status: 'running', created_at: ago(20), updated_at: ago(5), evidence: [], outcomes: []},
  {operation_id: 'op-2', request_id: 'x2', action: 'switch.set', target: {kind: 'component', id: resources[1].components[0].id}, status: 'succeeded', created_at: ago(600), updated_at: ago(598), evidence: [{kind: 'transport_ack'}], outcomes: []},
  {operation_id: 'op-3', request_id: 'x3', action: 'network.restart', target: {kind: 'network', id: 'net-lab'}, status: 'failed', error: {code: 'coordinator_unreachable', message: 'Coordinator did not answer.'}, created_at: ago(900), updated_at: ago(870), evidence: [], outcomes: []},
];
const configuration = {
  coordinators,
  networks: networks.map(n => ({id: n.id, name: n.name, coordinator_id: n.coordinator_id, mode: 'native', autostart: n.autostart, recovery: 'restore_blank', reconnect: true, reconnect_limit_seconds: 600, transmit_power_dbm: n.transmit_power_dbm})),
  connectors: {},
  host_stack: {enabled: true} as Json,
};
const check = (radio_id: string, c: Json) => ({radio_id, checking: false, check: {current: true, hardware_tested: true, checked_at: ago(86400), ...c}});
const radioChecks = [
  check('radio-slzb06', {verified: true, finding: 'zigbee_coordinator', source: 'probe', driver: 'ezsp', firmware: 'EmberZNet 7.4.4.0', chip: 'EFR32MG21', ieee: '00:12:4b:00:2a:10:c1:01'}),
  check('radio-mr3-a', {verified: true, finding: 'zigbee_coordinator', source: 'running_network', network: 'Garage & garden', driver: 'ember', firmware: 'EmberZNet 8.0.2.0', chip: 'EFR32MG24'}),
  check('radio-mr3-b', {verified: false, finding: 'unreachable', driver: 'znp', checked_at: ago(120)}),
  check('radio-spare', {verified: false, finding: 'unsupported_firmware', driver: 'znp', firmware: 'Z-Stack 20190608', hardware_tested: false}),
  check('radio-idle', {verified: false, finding: 'thread_radio', driver: 'ember', firmware: 'OpenThread RCP 2.4.6', current: false}),
];

// Battery planner: every device with a battery reading, soonest replacement first. A few have
// fixed estimates so each wording shows up.
const plans: Record<string, Json> = {
  'Hallway motion': {status: 'replace_soon'},
  'Shed remote': {status: 'estimate', days_left: 9},
  'Front door': {status: 'estimate', days_left: 38},
  'Cottage door sensor': {status: 'estimate', days_left: 16},
  'Bedroom climate': {status: 'estimate', days_left: 210},
  'Kitchen climate': {status: 'not_enough_history', samples: 4},
  'Greenhouse climate': {status: 'not_enough_history', samples: 23},
  'Hall button': {status: 'estimate', days_left: 900},
  'Bathroom leak': {status: 'no_reading'},
};
function batteries() {
  const rank = (item: Json) => item.status === 'replace_soon' ? -1 : item.status === 'estimate' ? item.days_left : item.status === 'not_enough_history' ? 1e6 : 2e6;
  return resources.flatMap(r => {
    const reading = r.components.map((c: Json) => state[`${c.id}/battery`]).find(Boolean);
    const battery = r.components.some((c: Json) => c.capabilities.some((k: Json) => 'battery' in (k.properties || {})));
    if (!battery) return [];
    const plan = plans[r.name] ?? (reading ? {status: 'estimate', days_left: Math.round(reading.value * 4)} : {status: 'no_reading'});
    return [{resource_id: r.id, name: r.name, network_id: r.network_id, battery: reading?.value ?? null, reported_at: reading?.observed_at ?? null, ...plan}];
  }).sort((a, b) => rank(a) - rank(b));
}

// Removed devices: one record per scenario the view and the replacement flow can show.
device('net-office', 'Office socket', 'Innr', 'SP 240', [['plug', [cap.switch, cap.power], {on: false, power: 0}]]);
const byName = (name: string) => resources.find(r => r.name === name)!;
let removedSeq = 0;
function removedRecord(network: string, name: string, manufacturer: string, model: string, removedAgo: number, scenario: Json) {
  const id = `rm-${++removedSeq}`;
  const resource = {id, network_id: network, name, manufacturer, model, availability: 'unavailable', interview: 'complete', revision: 'r3', profile_id: null, ha_exposure: 'mqtt',
    external_ids: {ieee: `00:15:8d:00:0${removedSeq}:aa:bb:cc`}, components: [{id: `rmc-${removedSeq}`, key: 'main', capabilities: []}]};
  return {id, resource, descriptor: null, assignment: null, removed_at: ago(removedAgo), scenario};
}
const link = (from: string, to: Json) => ({id: `link-${from}-${to.name}`, source: {kind: 'component', name: from}, destination: to});
const records = (groups: string[], bindings: Json[], scenes: string[], tooMany = false) => ({groups: groups.map((name, i) => ({id: `g-${name}-${i}`, name})), bindings, scenes: scenes.map((name, i) => ({id: `s-${name}-${i}`, name})), too_many: tooMany});
const candidate = (r: Json, removedNetwork: string) => ({id: r.id, name: r.name, model: r.model, ieee: r.external_ids.ieee, availability: r.availability, network_id: r.network_id, network_name: networks.find(n => n.id === r.network_id)?.name, same_network: r.network_id === removedNetwork});
const removed: Json[] = [
  // One matching device on the same network: the full replacement succeeds.
  removedRecord('net-home', 'Old kitchen plug', 'SONOFF', 'S60ZBTPF', 3 * 86400, {candidates: ['Kitchen plug'], records: records(['Downstairs lights'], [link('Old kitchen plug', {kind: 'network', name: 'Home'})], ['Evening']), outcome: 'succeeded'}),
  // An earlier replacement did not finish; trying it again ends with a step that fails.
  removedRecord('net-home', 'Hallway motion (old)', 'Philips', 'SML001', 6 * 3600, {candidates: ['Hallway motion'], journal: 'Hallway motion', records: records(['Downstairs lights'], [link('Hallway motion (old)', {kind: 'group', name: 'Downstairs lights'})], []), outcome: 'failed'}),
  // The only match is on another network: only the name and settings move.
  removedRecord('net-garage', 'Garden socket 2', 'Innr', 'SP 240', 12 * 86400, {candidates: ['Office socket'], records: records(['Garden'], [], ['Watering']), outcome: 'succeeded'}),
  // Several matches to choose from, one of them on another network.
  removedRecord('net-home', 'Spare climate sensor', 'Aqara', 'WSDCGQ11LM', 40 * 86400, {candidates: ['Bedroom climate', 'Old flat thermometer'], records: records([], [], []), outcome: 'succeeded'}),
  // No device of the same model is paired.
  removedRecord('net-home', 'Bathroom leak (first)', 'Tuya', 'TS0207', 90 * 86400, {candidates: [], records: records([], [], [])}),
  // In more than 64 groups, links and scenes: the replacement cannot start.
  removedRecord('net-garage', 'Workshop remote', 'IKEA of Sweden', 'E2001/E2002', 2 * 86400, {candidates: ['Shed remote'], records: records(['Workshop lights', 'Garage lights'], [link('Workshop remote', {kind: 'group', name: 'Workshop lights'})], ['Work', 'Off'], true)}),
  // Restoring fails: another device now uses its address.
  removedRecord('net-garage', 'Driveway light (old)', 'Philips', 'LCA001', 20 * 60, {candidates: ['Driveway light'], records: records([], [], []), restoreError: 'Another device on Garage & garden already uses this IEEE address. Remove that device first, or replace it instead.'}),
  // A record on a network stored on disk; restoring brings it back.
  removedRecord('net-archive', 'Old flat desk lamp', 'IKEA of Sweden', 'LED1836G9', 200 * 86400, {candidates: [], records: records([], [], [])}),
];
const removedView = (id: string) => {
  const item = removed.find(r => r.id === id)!, s = item.scenario, network = networks.find(n => n.id === item.resource.network_id);
  return {revision: item.resource.revision, network_id: network?.id, network_name: network?.name, settings: {name: item.resource.name, replaced_name: `${item.resource.name} (replaced)`, ha_exposure: item.resource.ha_exposure},
    candidates: s.candidates.map((name: string) => candidate(byName(name), item.resource.network_id)), journal: s.journal ? {replacement_id: byName(s.journal).id} : null, records: s.records};
};
function finishOperation(op: Json, status: string, extra: Json = {}) {
  setTimeout(() => { Object.assign(op, {status, updated_at: new Date().toISOString(), progress: null}, extra); broadcast('operation', op); }, 2500);
}

// ---- updates ----
// Update goes through its steps and reports the new version as installed.
const update: Json = {installed: {version: '0.9.0', build: null}, installed_as: 'archive', installs_itself: true, channel: 'stable', automatic_checks: true, checked_at: new Date().toISOString(),
  available: {version: '0.9.1', build: 'a'.repeat(40), released_at: new Date(Date.now() - 86400000).toISOString(), notes: 'https://github.com/homesm/zeesm/releases/tag/v0.9.1', changes: '- Battery estimates use more readings\n- Fixes a wrong unit on some power meters', bytes: 18400000},
  problem: null, install: null, previous: null, last: null};
function installUpdate() {
  const {version, build, bytes} = update.available;
  update.install = {version, state: 'downloading', bytes_done: 0, bytes_total: bytes};
  let second = 0;
  const timer = setInterval(() => {
    second++;
    if (second <= 5) update.install.bytes_done = Math.round(bytes * second / 5);
    else if (second < 11) update.install.state = ['unpacking', 'saving', 'restarting'][Math.floor((second - 5) / 2)];
    else { clearInterval(timer); Object.assign(update, {installed: {version, build}, available: null, install: null, previous: '0.9.0', last: {version, build, outcome: 'installed', at: new Date().toISOString()}}); }
  }, 1000);
  return update;
}

// ---- REST ----
const routes: [RegExp, (m: RegExpMatchArray, init: RequestInit) => any][] = [
  [/^session$/, () => ({principal: 'admin', csrf_token: 'mock', scopes: ['read', 'network.manage', 'configuration.manage', 'backup.manage', 'profiles.manage']})],
  [/^session\/setup$/, () => ({open_access: true})],
  [/^info$/, () => ({version: '0.1.0-mock', api_version: 1, build: {profile: 'debug'}, backends: ['emulator', 'znp', 'ezsp', 'ember', 'zhs']})],
  [/^update$/, (_, init) => init.method === 'PATCH' ? Object.assign(update, JSON.parse(String(init.body))) : update],
  [/^update\/check$/, () => Object.assign(update, {checked_at: new Date().toISOString()})],
  [/^update\/install$/, installUpdate],
  [/^configuration$/, () => ({configuration, revision: 'cfg-1', fingerprint: 'mock', network_options: {drivers: ['znp', 'ezsp', 'ember', 'zhs', 'emulator'].map(id => ({id, compiled: true}))}})],
  [/^configuration\/networks\/review$/, () => ({valid: true, errors: []})],
  [/^radio-checks$/, () => ({items: radioChecks})],
  // Coordinator search and one-off identification: an SLZB-Ultima3 whose CC2674P10 runs Z-Stack on
  // 7638 and whose EFR32MG24 is an OpenThread RCP on 6638; other ports cannot be reached.
  [/^configuration\/coordinators\/discover$/, (_m, init) => {
    const address: string | undefined = JSON.parse(String(init.body || '{}')).address;
    const found = !address || address.split(':')[0] === ultima.host;
    return later(900, {coordinators: found ? [ultima] : [], already_added: 0, network: address ? 'skipped' : 'searched', usb: address ? 'skipped' : 'unsupported', ...(address ? {address} : {}), container: false});
  }],
  [/^configuration\/coordinators\/identify$/, (_m, init) => {
    const {transport, backend} = JSON.parse(String(init.body || '{}'));
    return later(1200, identified(String(transport).split(':').pop(), backend));
  }],
  // The firmware reading of found coordinators, one line per coordinator once its radios are read.
  [/^configuration\/coordinators\/read$/, async (_m, init) => {
    const {coordinators} = JSON.parse(String(init.body || '{}'));
    const updates = (coordinators as string[]).filter(key => key === `${ultima.host}:${ultima.port}`).map(key => ({key, unknown_kind: false,
      readings: [['CC2674P10', '7638', 'znp'], ['EFR32MG24', '6638', 'zhs']].map(([label, port, asked]) =>
        ({label, transport: `tcp:${ultima.host}:${port}`, state: 'read', ...identified(port, asked), serial: null, asked, swept: null, unknown: false}))}));
    await later(1200, {});
    return new Response(updates.map(update => JSON.stringify(update) + '\n').join(''), {status: 200, headers: {'Content-Type': 'application/x-ndjson'}});
  }],
  [/^radio-checks\/(.+)$/, () => ({})],
  [/^removed_devices/, () => ({items: removed.map(({scenario, ...item}) => item), next_cursor: null})],
  [/^resources\/(rm-\d+)\/replacements$/, m => removedView(m[1])],
  [/^operations\/([^/]+)$/, m => operations.find(op => op.operation_id === m[1]) ?? {status: 'unknown'}],
  [/^operations$/, (_m, init) => {
    if (init.method === 'POST') {
      const body = JSON.parse(String(init.body));
      const op: Json = {operation_id: `op-${Math.random().toString(36).slice(2, 8)}`, request_id: body.request_id, action: body.action, target: body.target, status: 'succeeded', created_at: new Date().toISOString(), updated_at: new Date().toISOString(), evidence: [{kind: 'durable_local_commit'}], outcomes: []};
      const item = removed.find(r => r.id === body.target.id);
      if (item && body.action === 'device.restore_record') {
        if (item.scenario.restoreError) Object.assign(op, {status: 'failed', error: {code: 'ieee_in_use', message: item.scenario.restoreError}});
        else { removed.splice(removed.indexOf(item), 1); const {scenario, ...rest} = item; const r = {...rest.resource, availability: 'unavailable', interview: 'complete'}; resources.push(r); broadcast('resource.upsert', r); }
      }
      if (item && body.action === 'device.replace') {
        const failed = item.scenario.outcome === 'failed', newcomer = resources.find(r => r.id === body.arguments.resource_id)!;
        Object.assign(op, {status: 'running', progress: {stage: 'replacing', completed: 1, total: 3}, outcomes: [
          {item: 'settings', kind: 'settings', status: 'done', device_id: newcomer.id},
          ...item.scenario.records.groups.map((g: Json) => ({item: g.id, kind: 'group', id: g.id, status: 'running', device_id: newcomer.id})),
          ...item.scenario.records.bindings.map((b: Json) => ({item: b.id, kind: 'binding', id: b.id, status: 'running', device_id: newcomer.id}))]});
        finishOperation(op, failed ? 'failed' : 'succeeded', {
          outcomes: op.outcomes.map((o: Json, i: number) => ({...o, status: failed && i === op.outcomes.length - 1 ? 'failed' : 'done'})),
          ...(failed ? {error: {code: 'replacement_incomplete', message: 'The new device did not confirm the link.'}} : {result: {left_behind: !removedView(item.id).candidates.find((c: Json) => c.id === newcomer.id)?.same_network}})});
        if (!failed) setTimeout(() => { removed.splice(removed.indexOf(item), 1); newcomer.name = item.resource.name; broadcast('resource.upsert', newcomer); }, 2600);
      }
      // Overwriting a radio that holds another Zigbee network: the restore runs, then the record no
      // longer offers the blank-radio choices.
      const restoring = networks.find(n => n.id === body.target.id);
      if (restoring && body.action === 'network.recover' && body.arguments?.erase_other_network) {
        Object.assign(op, {status: 'running', progress: {stage: 'restoring_and_verifying', completed: 2, total: 3}});
        finishOperation(op, 'succeeded', {result: {network_id: restoring.id, state: 'stopped', security_state_verified: true, other_network_erased: body.arguments.erase_other_network}});
        setTimeout(() => { delete restoring.blank_radio; restoring.error = undefined; restoring.diagnostic = undefined; restoring.revision = `r${Date.now()}`; broadcast('network', restoring); }, 2600);
      }
      operations.unshift(op); setTimeout(() => apply(body), 300); return op;
    }
    return {items: operations, next_cursor: null};
  }],
  [/^networks\/([^/]+)\/topology$/, m => ({network_id: m[1], nodes: [], links: []})],
  [/^batteries/, () => ({items: batteries(), next_cursor: null})],
  [/^logs$/, () => ({epoch: 'mock-epoch', items: logLines.slice(-250), next_after: String(logSeq), oldest_seq: '1', newest_seq: String(logSeq), gap: false, more: false, dropped: '0', network_dropped: null})],
  [/^(profiles|catalogs|credentials|actions|artifacts)/, () => ({items: [], next_cursor: null})],
];
const ultima = {connection: 'network', source: 'network', name: 'SLZB-Ultima3', vendor: 'SMLIGHT', model: 'SLZB-Ultima3', preset: 'smlight-slzb-ultima3', chips: ['EFR32MG24', 'CC2674P10'],
  radios: [{chip: 'EFR32MG24', firmware: 'thread_rcp'}, {chip: 'CC2674P10', firmware: 'coordinator', backend: 'znp'}], host: '192.168.1.74', host_name: 'slzb-ultima3.local', port: 7638};
function identified(port: string | undefined, asked: string): Json {
  const none = {detected_driver: null, firmware_version: null, zigbee_version: null, zigbee4_keys: null, ieee: null, chip: null, reason: null, holder: null, checked_at: new Date().toISOString()};
  if (port === '7638') return {...none, finding: asked === 'znp' ? 'zigbee_coordinator' : 'other_driver', driver: 'znp', detected_driver: asked === 'znp' ? null : 'znp', firmware: 'ZNP/2.1/2.7.1/20260310', firmware_version: 'Z-Stack 3.x.0 build 20260310 (2.7.1)', ieee: '0xecf64cfffe123456'};
  if (port === '6638') return {...none, finding: asked === 'zhs' ? 'zigbee_coordinator' : 'thread_radio', driver: 'zhs', firmware: 'SL-OPENTHREAD/3.1.1.0_GitHub-fb274efe6; EFR32; Oct  2 2026 18:25:42', ieee: '0x282c02fffe010203'};
  return {...none, finding: 'unreachable', driver: null, firmware: null, reason: 'connection_failed'};
}
// An answer that takes as long as the daemon's would.
const later = (ms: number, value: Json) => new Promise(done => setTimeout(() => done(value), ms));
const realFetch = window.fetch.bind(window);
window.fetch = async (input: RequestInfo | URL, init: RequestInit = {}) => {
  const url = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
  const path = new URL(url, location.href).pathname;
  if (!path.startsWith('/api/v1/')) return realFetch(input, init);
  const rest = path.slice(8);
  for (const [pattern, handler] of routes) {
    const m = rest.match(pattern);
    if (!m) continue;
    const answer = await handler(m, init);
    return answer instanceof Response ? answer : new Response(JSON.stringify(answer), {status: 200, headers: {'Content-Type': 'application/json'}});
  }
  console.info('[mock] unhandled', init.method || 'GET', rest);
  return new Response(JSON.stringify({message: `Not available in mock data: ${rest}`, code: 'mock_unhandled'}), {status: 404, headers: {'Content-Type': 'application/json'}});
};

// ---- Daemon log ----
let logSeq = 0;
const logLines: Json[] = [];
function logLine(level: string, target: string, network: string | null, message: string) {
  logLines.push({seq: String(++logSeq), at: new Date().toISOString(), level, target, network, message, truncated: false});
  if (logLines.length > 1024) logLines.shift();
  for (const s of sockets) s.log(logLines[logLines.length - 1]);
}

// ---- WebSocket stream ----
const sockets = new Set<MockSocket>();
logLine('info', 'zeesm', null, 'zeesm API ready address=127.0.0.1:8091');
logLine('info', 'zeesm::storage', null, 'SQLite page cache released after the startup load loaded_bytes=2097152 kept_bytes=524288');
logLine('warn', 'zeesm::backends::znp', 'net-lab', 'ZNP connection unavailable error="Coordinator at tcp:192.168.1.41:7638 did not answer"');
function apply(body: Json) {
  const {action, target, arguments: args} = body;
  if (action === 'switch.set') { const o = {value: args.on, quality: 'known', observed_at: new Date().toISOString()}; state[`${target.id}/on`] = o; broadcast('state', {changes: [{path: `${target.id}/on`, observation: o}]}); }
  const network = networks.find(n => n.id === target.id);
  // Settings changes: the saved configuration and each network's record follow, as the daemon reports them.
  if (action === 'configuration.networks.set' && args.settings?.host_stack) Object.assign(configuration.host_stack, args.settings.host_stack);
  if (action === 'configuration.networks.set') {
    for (const n of args.settings?.networks ?? []) {
      const record = networks.find(x => x.id === n.id), saved = configuration.networks.find(x => x.id === n.id);
      if (saved) Object.assign(saved, n);
      if (record && (record.reconnect !== n.reconnect || record.reconnect_limit_seconds !== n.reconnect_limit_seconds)) {
        Object.assign(record, {reconnect: n.reconnect !== false, reconnect_limit_seconds: n.reconnect_limit_seconds ?? 600}); broadcast('network', record);
      }
    }
  }
  if (network && action === 'network.load') { network.saved = false; delete network.device_count; broadcast('network', network); }
  if (network && ['network.start', 'network.stop', 'network.restart'].includes(action)) {
    network.saved = false; delete network.device_count;
    network.state = action === 'network.stop' ? 'stopped' : 'ready'; network.reconnect_status = undefined; network.error = undefined;
    if (network.state === 'ready' && network.coordinator_identity) network.capabilities = caps;
    broadcast('network', network);
  }
}
function broadcast(kind: string, data: Json, target?: string) { for (const s of sockets) s.push(kind, data, target); }
class MockSocket extends EventTarget {
  static CONNECTING = 0; static OPEN = 1; static CLOSING = 2; static CLOSED = 3;
  readyState = 0; onopen: any = null; onmessage: any = null; onclose: any = null; onerror: any = null;
  private subs = new Map<string, Json>(); private seq = 0; private logFollow?: string;
  constructor(public url: string) { super(); sockets.add(this); setTimeout(() => { this.readyState = 1; this.onopen?.({}); }, 50); }
  private emit(message: Json) { setTimeout(() => { if (this.readyState === 1) this.onmessage?.({data: JSON.stringify(message)}); }, 10); }
  send(raw: string) {
    const {id, method, params} = JSON.parse(raw);
    if (method === 'stream.unsubscribe') { this.subs.delete(params.subscription_id); return; }
    if (method === 'logs.follow') { this.logFollow = `logs-${++this.seq}`; this.emit({jsonrpc: '2.0', id, result: {subscription_id: this.logFollow, epoch: 'mock-epoch', after: String(logSeq)}}); return; }
    if (method === 'logs.unfollow') { this.logFollow = undefined; this.emit({jsonrpc: '2.0', id, result: {}}); return; }
    if (method !== 'stream.subscribe') return;
    const sid = `sub-${++this.seq}`, filter = params.filter; this.subs.set(sid, filter);
    // A live subscription (the Activity view) takes no snapshot.
    if (params.snapshot === false) { this.emit({jsonrpc: '2.0', id, result: {subscription_id: sid, mode: 'live', at: {epoch: 1, seq: String(this.seq)}}}); return; }
    this.emit({jsonrpc: '2.0', id, result: {subscription_id: sid}});
    this.emit({jsonrpc: '2.0', method: 'stream.snapshot.begin', params: {subscription_id: sid}});
    const kinds: string[] = filter.kinds, has = (k: string) => kinds.includes(k);
    const wanted = new Set<string>((filter.resources || []).flatMap((id: string) => resources.find(r => r.id === id)?.components.map((c: Json) => c.id) || []));
    const data = {
      networks: has('network') ? networks : [],
      resources: has('resource.upsert') ? resources : [],
      groups: has('group.upsert') ? groups : [], bindings: [], scenes: [],
      state: has('state') ? Object.fromEntries(Object.entries(state).filter(([p]) => wanted.has(p.split('/')[0]))) : {},
      actions: has('event') ? Object.fromEntries(Object.entries(lastActions).filter(([c]) => wanted.has(c))) : {},
      seen: has('state') ? Object.fromEntries(Object.entries(seen).filter(([id]) => (filter.resources || []).includes(id))) : {},
    };
    this.emit({jsonrpc: '2.0', method: 'stream.snapshot.page', params: {subscription_id: sid, data}});
    this.emit({jsonrpc: '2.0', method: 'stream.snapshot.end', params: {subscription_id: sid}});
    if (has('operation')) for (const op of operations) this.push('operation', op);
  }
  push(kind: string, data: Json, target?: string) {
    for (const [sid, filter] of this.subs) if (filter.kinds.includes(kind)) this.emit({jsonrpc: '2.0', method: 'stream.change', params: {subscription_id: sid, change: {kind, data, target: {kind: 'component', id: target}, observed_at: new Date().toISOString(), cursor: {epoch: 1, seq: ++this.seq}}}});
  }
  log(line: Json) { if (this.logFollow) this.emit({jsonrpc: '2.0', method: 'logs.lines', params: {subscription_id: this.logFollow, epoch: 'mock-epoch', items: [line], gap: false, dropped: '0', network_dropped: null}}); }
  close() { if (this.readyState >= 2) return; this.readyState = 3; sockets.delete(this); setTimeout(() => this.onclose?.({}), 0); }
}
const RealWebSocket = window.WebSocket;
window.WebSocket = function (url: string, protocols?: string | string[]) {
  return url.includes('/api/v1/ws') ? new MockSocket(url) : new RealWebSocket(url, protocols);
} as any;
Object.assign(window.WebSocket, {CONNECTING: 0, OPEN: 1, CLOSING: 2, CLOSED: 3});

// A vibration every 20 seconds, so "Latest action" and "Last seen" change while you watch.
setInterval(() => {
  const r = resources.find(x => x.name === 'Tool chest vibration')!, c = r.components[0];
  lastActions[c.id] = {event: 'action', action: 'vibration', observed_at: new Date().toISOString()};
  broadcast('event', {resource_id: r.id, capability: 'zeesm.button', event: 'action', parameters: {action: 'vibration'}}, c.id);
}, 20000);
// Gentle live readings so cards change while you look at them.
setInterval(() => {
  const r = resources[2], c = r.components[0], o = {value: Math.round((21 + Math.random()) * 10) / 10, quality: 'known', observed_at: new Date().toISOString()};
  state[`${c.id}/temperature`] = o; broadcast('state', {changes: [{path: `${c.id}/temperature`, observation: o}]});
  logLine('debug', 'zeesm::radio_events', 'net-home', 'coordinator event event="report" bytes=24');
}, 5000);
console.info('[mock] zeesm sample gateway active');
