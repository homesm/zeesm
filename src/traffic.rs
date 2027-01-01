//! Traffic statistics: per-network counters of the frames devices send and of the frames to
//! them that were not delivered, kept only while the network's `traffic_statistics` setting
//! is on, and the analysis computed from them on request. A network without the setting holds
//! no table at all. Each device costs one fixed-size entry in the network's one array; nothing
//! is kept per frame. Counters are runtime state: a restart, or switching the setting
//! off and on, starts a fresh window.
//!
//! Airtime and route-request figures are estimates from a frame-size model (IEEE 802.15.4 at
//! 250 kbit/s), not radio measurements. Findings carry stable codes, parameters and the
//! affected devices; clients word them, as for the network checkup.
use crate::radio::{Report, Undelivered};
use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{Value, json};
use std::time::Instant;
use uuid::Uuid;

/// Devices named in one finding; its `count` still states the total.
pub const MAX_LISTED: usize = 10;
/// Findings in one analysis; the rules produce at most 12.
pub const MAX_FINDINGS: usize = 16;
/// Devices in the record's `devices` list, the busiest first.
pub const MAX_DEVICES: usize = 50;
/// Report clusters remembered per device for repeat detection and reporting suggestions.
pub const RECENT_CLUSTERS: usize = 3;

/// A device sending this many messages a second on average is chatty.
pub const CHATTY_PER_SECOND: f64 = 0.5;
/// A device active in this share of the window's seconds, at `ACTIVE_PER_SECOND` or more,
/// is chatty.
pub const ACTIVE_PERCENT: f64 = 40.0;
pub const ACTIVE_PER_SECOND: f64 = 0.2;
/// A device carrying this share of the network's messages, at `DOMINANT_PER_SECOND` or
/// more, is chatty.
pub const DOMINANT_PERCENT: f64 = 15.0;
pub const DOMINANT_PER_SECOND: f64 = 0.2;
/// Repeated reports worth a tip: at least this many, this share of the device's messages and
/// this many a minute (a heartbeat of an unchanged value every few minutes is not).
pub const REPEATS_MIN: u32 = 20;
pub const REPEAT_PERCENT: f64 = 40.0;
pub const REPEATS_PER_MINUTE: f64 = 1.0;
/// Commands to one device not acknowledged or not answered before it is named.
pub const UNACKNOWLEDGED_MIN: u32 = 3;
/// Failures that start route discovery (no route, no acknowledgement, no answer) in the
/// network before the route-request estimate is given.
pub const ROUTE_FAILURES_MIN: u32 = 3;
/// Time requests from one device worth a tip: at least this many and this many a minute.
pub const TIME_REQUESTS_MIN: u32 = 3;
pub const TIME_REQUESTS_PER_MINUTE: f64 = 0.1;
/// A window shorter than this gives early figures; the analysis says so.
pub const SHORT_WINDOW_SECONDS: u64 = 600;
/// Rates divide by at least this many seconds, so a message in the first second of counting
/// is not a rate of one a second.
pub const RATE_FLOOR_SECONDS: u64 = 10;

/// Frame-size model: the stack's framing around a ZCL payload (PHY 6, MAC 11, NWK 8,
/// auxiliary security 14, APS 8 and ZCL header 3 octets), one attribute record, one octet's
/// duration at 250 kbit/s, and the average CSMA-CA backoff, clear channel assessment,
/// turnaround and MAC acknowledgement of one transmission.
const FRAME_OCTETS: f64 = 50.0;
const ATTRIBUTE_OCTETS: f64 = 5.0;
const OCTET_MS: f64 = 0.032;
const HANDSHAKE_MS: f64 = 1.792;
/// One route request broadcast (38 octets) with broadcast contention.
const ROUTE_REQUEST_MS: f64 = 2.464;

const ATTENTION: &str = "attention";
const TIP: &str = "tip";
const GOOD: &str = "good";

const CAUSES: [Undelivered; 7] = [
    Undelivered::NoAck,
    Undelivered::ChannelBusy,
    Undelivered::NoRoute,
    Undelivered::NoResponse,
    Undelivered::Expired,
    Undelivered::CoordinatorBusy,
    Undelivered::Other,
];
fn slot(cause: Undelivered) -> usize {
    match cause {
        Undelivered::NoAck => 0,
        Undelivered::ChannelBusy => 1,
        Undelivered::NoRoute => 2,
        Undelivered::NoResponse => 3,
        Undelivered::Expired => 4,
        Undelivered::CoordinatorBusy => 5,
        Undelivered::Other => 6,
    }
}
fn name(cause: Undelivered) -> &'static str {
    match cause {
        Undelivered::NoAck => "no_ack",
        Undelivered::ChannelBusy => "channel_busy",
        Undelivered::NoRoute => "no_route",
        Undelivered::NoResponse => "no_response",
        Undelivered::Expired => "expired",
        Undelivered::CoordinatorBusy => "coordinator_busy",
        Undelivered::Other => "other",
    }
}

/// One device's counters since the window started; 96 bytes, kept with its 16-byte key.
#[derive(Clone, Copy, Debug, Default)]
pub struct Device {
    lqi_sum: u64,
    /// Frames that carried reports or a cluster command.
    messages: u32,
    /// Attribute records in those reports.
    attributes: u32,
    /// Report frames identical to the device's previous one for the same endpoint and cluster.
    repeats: u32,
    /// Seconds of the window with at least one message.
    active_seconds: u32,
    /// The window second of the latest message.
    second: u32,
    lqi_samples: u32,
    time_requests: u32,
    failures: [u32; 7],
    /// (marked endpoint and cluster, fingerprint) of the latest report frames, newest first;
    /// a zero key is an empty slot.
    recent: [(u32, u32); RECENT_CLUSTERS],
    /// Messages in `second`, and the most in any one second.
    in_second: u16,
    peak: u16,
    lqi_min: u8,
}
impl Device {
    fn message(&mut self, second: u32, lqi: Option<u8>) {
        if self.messages == 0 || second != self.second {
            self.second = second;
            self.in_second = 0;
            self.active_seconds = self.active_seconds.saturating_add(1);
        }
        self.messages = self.messages.saturating_add(1);
        self.in_second = self.in_second.saturating_add(1);
        self.peak = self.peak.max(self.in_second);
        if let Some(lqi) = lqi {
            self.lqi_min = if self.lqi_samples == 0 {
                lqi
            } else {
                self.lqi_min.min(lqi)
            };
            self.lqi_sum += u64::from(lqi);
            self.lqi_samples = self.lqi_samples.saturating_add(1);
        }
    }
    /// Whether the frame repeats the device's previous one for its endpoint and cluster; the
    /// frame becomes that cluster's latest.
    fn repeated(&mut self, key: u32, fingerprint: u32) -> bool {
        let found = self.recent.iter().position(|(k, _)| *k == key);
        let repeated = found.is_some_and(|i| self.recent[i].1 == fingerprint);
        // Move the cluster to the front; a new one replaces the oldest.
        let end = found.unwrap_or(RECENT_CLUSTERS - 1);
        self.recent.copy_within(0..end, 1);
        self.recent[0] = (key, fingerprint);
        repeated
    }
    fn clusters(&self) -> impl Iterator<Item = (u8, u16)> + '_ {
        self.recent
            .iter()
            .filter(|(key, _)| *key != 0)
            .map(|(key, _)| ((key >> 16) as u8, *key as u16))
    }
    /// The device sent something, was sent to or asked for the time since counting started.
    fn active(&self) -> bool {
        self.messages > 0 || self.time_requests > 0 || self.failures.iter().any(|f| *f > 0)
    }
    fn failures(&self, causes: &[Undelivered]) -> u32 {
        causes
            .iter()
            .map(|c| self.failures[slot(*c)])
            .fold(0, u32::saturating_add)
    }
}

/// A network's counters; it exists only while the network's setting is on. The entries sit in
/// one array sorted by device, sized to the network's devices: exactly one entry each, found
/// by binary search, without the spare buckets a hash table keeps.
#[derive(Debug)]
pub struct Table {
    since: Instant,
    started_at: DateTime<Utc>,
    devices: Vec<(Uuid, Device)>,
    /// Lost input from the coordinator while its link stayed up, and lost links.
    input_lost: u32,
    link_lost: u32,
}
impl Table {
    /// A fresh window with an entry for each of the network's devices.
    pub fn new(devices: impl IntoIterator<Item = Uuid>, now: Instant, at: DateTime<Utc>) -> Self {
        let mut ids: Vec<Uuid> = devices.into_iter().collect();
        ids.sort_unstable();
        ids.dedup();
        let mut entries = Vec::with_capacity(ids.len());
        entries.extend(ids.into_iter().map(|id| (id, Device::default())));
        Self {
            since: now,
            started_at: at,
            devices: entries,
            input_lost: 0,
            link_lost: 0,
        }
    }
    fn second(&self, now: Instant) -> u32 {
        u32::try_from(now.saturating_duration_since(self.since).as_secs()).unwrap_or(u32::MAX)
    }
    /// The device's entry; a device that joined after counting started gets one, growing the
    /// array by exactly that entry.
    fn entry(&mut self, id: Uuid) -> &mut Device {
        let index = match self.devices.binary_search_by_key(&id, |(key, _)| *key) {
            Ok(index) => index,
            Err(index) => {
                self.devices.reserve_exact(1);
                self.devices.insert(index, (id, Device::default()));
                index
            }
        };
        &mut self.devices[index].1
    }
    fn get(&self, id: Uuid) -> Option<&Device> {
        let index = self.devices.binary_search_by_key(&id, |(key, _)| *key);
        index.ok().map(|index| &self.devices[index].1)
    }
    /// One received frame of reports from one device.
    pub fn reports(&mut self, id: Uuid, now: Instant, lqi: Option<u8>, reports: &[Report]) {
        let Some(first) = reports.first() else {
            return;
        };
        let second = self.second(now);
        let device = self.entry(id);
        device.message(second, lqi);
        device.attributes = device
            .attributes
            .saturating_add(u32::try_from(reports.len()).unwrap_or(u32::MAX));
        let key = 1 << 31 | u32::from(first.endpoint) << 16 | u32::from(first.cluster);
        if device.repeated(key, fingerprint(reports)) {
            device.repeats = device.repeats.saturating_add(1);
        }
    }
    /// One received cluster command (a button press, an alarm) from a device.
    pub fn command(&mut self, id: Uuid, now: Instant, lqi: Option<u8>) {
        let second = self.second(now);
        self.entry(id).message(second, lqi);
    }
    pub fn undelivered(&mut self, id: Uuid, cause: Undelivered) {
        let count = &mut self.entry(id).failures[slot(cause)];
        *count = count.saturating_add(1);
    }
    pub fn time_requested(&mut self, id: Uuid) {
        let device = self.entry(id);
        device.time_requests = device.time_requests.saturating_add(1);
    }
    pub fn input_lost(&mut self) {
        self.input_lost = self.input_lost.saturating_add(1);
    }
    pub fn link_lost(&mut self) {
        self.link_lost = self.link_lost.saturating_add(1);
    }
    /// Devices that left the gateway's memory (a network saved to disk).
    pub fn forget(&mut self, ids: &std::collections::BTreeSet<Uuid>) {
        self.devices.retain(|(id, _)| !ids.contains(id));
        self.devices.shrink_to_fit();
    }
    /// The heap memory the table holds: its entries' array.
    pub fn memory_bytes(&self) -> usize {
        self.devices.capacity() * ENTRY_BYTES
    }
}
/// One device's entry in the table: its key and counters.
pub const ENTRY_BYTES: usize = std::mem::size_of::<(Uuid, Device)>();

/// FNV-1a over the frame's endpoints, clusters, attributes and values: equal frames give equal
/// fingerprints without keeping their values.
fn fingerprint(reports: &[Report]) -> u32 {
    let mut hash = Fnv(0x811c_9dc5);
    for r in reports {
        hash.bytes(&[r.endpoint]);
        hash.bytes(&r.cluster.to_le_bytes());
        hash.bytes(&r.attribute.to_le_bytes());
        hash.value(&r.value);
    }
    hash.0
}
struct Fnv(u32);
impl Fnv {
    fn bytes(&mut self, bytes: &[u8]) {
        for b in bytes {
            self.0 = (self.0 ^ u32::from(*b)).wrapping_mul(0x0100_0193);
        }
    }
    fn value(&mut self, value: &Value) {
        match value {
            Value::Null => self.bytes(&[0]),
            Value::Bool(b) => self.bytes(&[1, u8::from(*b)]),
            Value::Number(n) => {
                self.bytes(&[2]);
                if let Some(v) = n.as_u64() {
                    self.bytes(&v.to_le_bytes());
                } else if let Some(v) = n.as_i64() {
                    self.bytes(&v.to_le_bytes());
                } else if let Some(v) = n.as_f64() {
                    self.bytes(&v.to_bits().to_le_bytes());
                }
            }
            Value::String(s) => {
                self.bytes(&[3]);
                self.bytes(&s.len().to_le_bytes());
                self.bytes(s.as_bytes());
            }
            Value::Array(items) => {
                self.bytes(&[4]);
                self.bytes(&items.len().to_le_bytes());
                for item in items {
                    self.value(item);
                }
            }
            Value::Object(map) => {
                self.bytes(&[5]);
                self.bytes(&map.len().to_le_bytes());
                for (key, item) in map {
                    self.bytes(key.as_bytes());
                    self.value(item);
                }
            }
        }
    }
}

/// A device the caller may see. Names are untrusted device data and pass through as text.
pub struct Visible<'a> {
    pub id: Uuid,
    pub name: &'a str,
}
pub struct Input<'a> {
    pub network: Uuid,
    pub table: Option<&'a Table>,
    /// The caller may see every device of the network: network-wide counters and the
    /// route-request estimate need it.
    pub whole_network: bool,
    /// The network's devices the caller may see; nothing else is named or counted.
    pub devices: Vec<Visible<'a>>,
    /// Routers among the network's devices (node descriptor logical type 1).
    pub routers: usize,
    pub now: Instant,
}

/// Suggested reporting for a cluster a chatty device reports, in the attribute's raw units:
/// (cluster, attribute, minimum interval s, maximum interval s, reportable change). Electrical
/// and metering values depend on the device's multiplier and divisor.
const SUGGESTIONS: &[(u16, u16, u32, u32, u32)] = &[
    // Power Configuration: battery percentage remaining (0.5 %): 1 %.
    (0x0001, 0x0021, 3600, 43200, 2),
    // Temperature (0.01 °C): 0.2 °C.
    (0x0402, 0x0000, 10, 300, 20),
    // Pressure (0.1 kPa): 0.5 kPa.
    (0x0403, 0x0000, 60, 3600, 5),
    // Relative humidity (0.01 %): 1 %.
    (0x0405, 0x0000, 10, 300, 100),
    // Metering: current summation delivered.
    (0x0702, 0x0000, 60, 3600, 10),
    // Electrical measurement: RMS voltage, RMS current, active power.
    (0x0b04, 0x0505, 60, 3600, 5),
    (0x0b04, 0x0508, 30, 600, 50),
    (0x0b04, 0x050b, 10, 300, 5),
];

struct Row<'a> {
    id: Uuid,
    name: &'a str,
    counters: Device,
}
impl Row<'_> {
    fn per_second(&self, seconds: f64) -> f64 {
        f64::from(self.counters.messages) / seconds
    }
    fn airtime_ms(&self) -> f64 {
        let c = &self.counters;
        f64::from(c.messages) * (FRAME_OCTETS * OCTET_MS + HANDSHAKE_MS)
            + f64::from(c.attributes) * ATTRIBUTE_OCTETS * OCTET_MS
    }
    fn reference(&self) -> Value {
        json!({"id":self.id,"name":self.name})
    }
}
fn round(value: f64, places: i32) -> f64 {
    let scale = 10f64.powi(places);
    (value * scale).round() / scale
}
fn percent(part: f64, whole: f64) -> f64 {
    if whole > 0.0 {
        round(part / whole * 100.0, 1)
    } else {
        0.0
    }
}
fn failures(counters: &Device) -> Value {
    let mut map = serde_json::Map::new();
    for cause in CAUSES {
        map.insert(name(cause).into(), json!(counters.failures[slot(cause)]));
    }
    Value::Object(map)
}
fn finding(code: &str, severity: &str, params: Value, resources: Vec<Value>) -> Value {
    json!({"code":code,"severity":severity,"params":params,"resources":resources})
}
/// Devices matching a rule, the most affected first, at most `MAX_LISTED` named.
fn listed<'a>(
    rows: &'a [Row<'a>],
    matches: impl Fn(&Row) -> bool,
    weight: impl Fn(&Row) -> f64,
) -> (usize, Vec<&'a Row<'a>>) {
    let mut hit: Vec<&Row> = rows.iter().filter(|r| matches(r)).collect();
    hit.sort_by(|a, b| weight(b).total_cmp(&weight(a)).then(a.name.cmp(b.name)));
    let count = hit.len();
    hit.truncate(MAX_LISTED);
    (count, hit)
}

/// The record of `GET /api/v1/networks/{id}/traffic`.
pub fn analyze(input: &Input) -> Value {
    let scope = if input.whole_network {
        "network"
    } else {
        "devices"
    };
    let Some(table) = input.table else {
        return json!({
            "network_id":input.network,"enabled":false,"scope":scope,"since":null,
            "duration_seconds":0,"bytes_per_device":ENTRY_BYTES,"memory_bytes":0,"routers":null,
            "totals":null,"devices_total":0,"devices":[],"attention":0,"tips":0,"findings":[],
            "truncated":false,
        });
    };
    let elapsed = input.now.saturating_duration_since(table.since).as_secs();
    let seconds = elapsed.max(RATE_FLOOR_SECONDS) as f64;
    let minutes = seconds / 60.0;
    let rows: Vec<Row> = input
        .devices
        .iter()
        .filter_map(|v| {
            table.get(v.id).filter(|c| c.active()).map(|counters| Row {
                id: v.id,
                name: v.name,
                counters: *counters,
            })
        })
        .collect();
    let mut total = Device::default();
    for row in &rows {
        let c = &row.counters;
        total.messages = total.messages.saturating_add(c.messages);
        total.attributes = total.attributes.saturating_add(c.attributes);
        total.repeats = total.repeats.saturating_add(c.repeats);
        total.time_requests = total.time_requests.saturating_add(c.time_requests);
        for (sum, count) in total.failures.iter_mut().zip(c.failures) {
            *sum = sum.saturating_add(count);
        }
    }
    let messages = f64::from(total.messages);
    let airtime_ms: f64 = rows.iter().map(Row::airtime_ms).sum();
    // Route discovery after a failure: the coordinator's route request and each router's
    // rebroadcast, up to three times for no route and twice after a missing acknowledgement
    // or answer.
    let routers = input.whole_network.then_some(input.routers);
    let no_route = total.failures[slot(Undelivered::NoRoute)];
    let unanswered = total.failures[slot(Undelivered::NoAck)]
        .saturating_add(total.failures[slot(Undelivered::NoResponse)]);
    let route_failures = no_route.saturating_add(unanswered);
    let route = routers.map(|routers| {
        let routers = routers as u64;
        let failures = u64::from(route_failures);
        let minimum = failures * (1 + routers);
        let maximum =
            u64::from(no_route) * (1 + 3 * routers) + u64::from(unanswered) * (1 + 2 * routers);
        (minimum, maximum, minimum as f64 * ROUTE_REQUEST_MS)
    });
    let route_airtime_ms = route.map_or(0.0, |(_, _, ms)| ms);
    let totals = json!({
        "messages":total.messages,"repeats":total.repeats,"time_requests":total.time_requests,
        "failures":failures(&total),
        "input_lost":input.whole_network.then_some(table.input_lost),
        "link_lost":input.whole_network.then_some(table.link_lost),
        "airtime_ms":round(airtime_ms,1),
        "route_request_airtime_ms":round(route_airtime_ms,1),
        "channel_percent":percent((airtime_ms + route_airtime_ms) / 1000.0, seconds),
    });

    let mut findings = Vec::new();
    let chatty = |r: &Row| {
        let rate = r.per_second(seconds);
        let active = percent(f64::from(r.counters.active_seconds), seconds);
        let share = percent(f64::from(r.counters.messages), messages);
        rate >= CHATTY_PER_SECOND
            || (active >= ACTIVE_PERCENT && rate >= ACTIVE_PER_SECOND)
            || (share >= DOMINANT_PERCENT && rate >= DOMINANT_PER_SECOND)
    };
    let (count, hit) = listed(&rows, chatty, |r| f64::from(r.counters.messages));
    if count > 0 {
        let resources = hit
            .iter()
            .map(|r| {
                let mut v = r.reference();
                v["messages"] = json!(r.counters.messages);
                v["per_minute"] = json!(round(r.per_second(seconds) * 60.0, 1));
                v["peak_per_second"] = json!(r.counters.peak);
                v["share_percent"] = json!(percent(f64::from(r.counters.messages), messages));
                v["suggestions"] = suggestions(&r.counters);
                v
            })
            .collect();
        findings.push(finding(
            "chatty_device",
            ATTENTION,
            json!({"count":count}),
            resources,
        ));
    }
    let repeating = |r: &Row| {
        let c = &r.counters;
        c.repeats >= REPEATS_MIN
            && percent(f64::from(c.repeats), f64::from(c.messages)) >= REPEAT_PERCENT
            && f64::from(c.repeats) / minutes >= REPEATS_PER_MINUTE
    };
    let (count, hit) = listed(&rows, repeating, |r| f64::from(r.counters.repeats));
    if count > 0 {
        let resources = hit
            .iter()
            .map(|r| {
                let c = &r.counters;
                let mut v = r.reference();
                v["repeats"] = json!(c.repeats);
                v["messages"] = json!(c.messages);
                v["repeat_percent"] = json!(percent(f64::from(c.repeats), f64::from(c.messages)));
                v["suggestions"] = suggestions(c);
                v
            })
            .collect();
        findings.push(finding(
            "repeated_reports",
            TIP,
            json!({"count":count}),
            resources,
        ));
    }
    let failing = |causes: &'static [Undelivered], minimum: u32, code: &str, severity: &str| {
        let (count, hit) = listed(
            &rows,
            |r| r.counters.failures(causes) >= minimum,
            |r| f64::from(r.counters.failures(causes)),
        );
        (count > 0).then(|| {
            let resources = hit
                .iter()
                .map(|r| {
                    let mut v = r.reference();
                    v["failures"] = json!(r.counters.failures(causes));
                    v
                })
                .collect();
            let failures = causes
                .iter()
                .map(|c| total.failures[slot(*c)])
                .fold(0, u32::saturating_add);
            finding(
                code,
                severity,
                json!({"count":count,"failures":failures}),
                resources,
            )
        })
    };
    findings.extend(failing(
        &[Undelivered::ChannelBusy],
        1,
        "busy_channel",
        ATTENTION,
    ));
    findings.extend(failing(
        &[Undelivered::NoAck, Undelivered::NoResponse],
        UNACKNOWLEDGED_MIN,
        "unacknowledged",
        ATTENTION,
    ));
    if let (Some((minimum, maximum, ms)), Some(routers)) = (route, routers)
        && route_failures >= ROUTE_FAILURES_MIN
    {
        let causes = &[
            Undelivered::NoRoute,
            Undelivered::NoAck,
            Undelivered::NoResponse,
        ];
        let (count, hit) = listed(
            &rows,
            |r| r.counters.failures(causes) > 0,
            |r| f64::from(r.counters.failures(causes)),
        );
        let resources = hit
            .iter()
            .map(|r| {
                let mut v = r.reference();
                v["failures"] = json!(r.counters.failures(causes));
                v
            })
            .collect();
        findings.push(finding(
            "route_requests",
            ATTENTION,
            json!({"count":count,"failures":route_failures,"routers":routers,
                "frames_min":minimum,"frames_max":maximum,"airtime_ms":round(ms,1),
                "per_minute":round(minimum as f64 / minutes,1)}),
            resources,
        ));
    }
    findings.extend(failing(
        &[Undelivered::CoordinatorBusy],
        1,
        "coordinator_busy",
        ATTENTION,
    ));
    if input.whole_network && table.input_lost.saturating_add(table.link_lost) > 0 {
        findings.push(finding(
            "radio_link",
            ATTENTION,
            json!({"input_lost":table.input_lost,"link_lost":table.link_lost}),
            vec![],
        ));
    }
    findings.extend(failing(&[Undelivered::Expired], 1, "expired", TIP));
    let asking = |r: &Row| {
        let c = &r.counters;
        c.time_requests >= TIME_REQUESTS_MIN
            && f64::from(c.time_requests) / minutes >= TIME_REQUESTS_PER_MINUTE
    };
    let (count, hit) = listed(&rows, asking, |r| f64::from(r.counters.time_requests));
    if count > 0 {
        let resources = hit
            .iter()
            .map(|r| {
                let mut v = r.reference();
                v["time_requests"] = json!(r.counters.time_requests);
                v
            })
            .collect();
        findings.push(finding(
            "time_requests",
            TIP,
            json!({"count":count}),
            resources,
        ));
    }
    // An early window qualifies every figure above, so it closes the list.
    if elapsed < SHORT_WINDOW_SECONDS {
        findings.push(finding(
            "short_window",
            TIP,
            json!({"seconds":elapsed,"recommended_seconds":SHORT_WINDOW_SECONDS}),
            vec![],
        ));
    }
    if !findings.iter().any(|f| f["severity"] == ATTENTION) {
        let params = json!({"devices":rows.len(),"messages":total.messages});
        findings.insert(0, finding("all_quiet", GOOD, params, vec![]));
    }
    let truncated = findings.len() > MAX_FINDINGS;
    findings.truncate(MAX_FINDINGS);
    let attention = findings
        .iter()
        .filter(|f| f["severity"] == ATTENTION)
        .count();
    let tips = findings.iter().filter(|f| f["severity"] == TIP).count();

    let mut busiest: Vec<&Row> = rows.iter().collect();
    busiest.sort_by(|a, b| {
        b.counters
            .messages
            .cmp(&a.counters.messages)
            .then(
                b.counters
                    .failures(&CAUSES)
                    .cmp(&a.counters.failures(&CAUSES)),
            )
            .then(a.name.cmp(b.name))
    });
    busiest.truncate(MAX_DEVICES);
    let devices: Vec<Value> = busiest
        .iter()
        .map(|r| {
            let c = &r.counters;
            json!({
                "id":r.id,"name":r.name,"messages":c.messages,
                "per_minute":round(r.per_second(seconds) * 60.0, 2),
                "peak_per_second":c.peak,
                "active_percent":percent(f64::from(c.active_seconds), seconds),
                "share_percent":percent(f64::from(c.messages), messages),
                "repeats":c.repeats,
                "repeat_percent":percent(f64::from(c.repeats), f64::from(c.messages)),
                "lqi_average":(c.lqi_samples > 0).then(|| round(c.lqi_sum as f64 / f64::from(c.lqi_samples), 0)),
                "lqi_min":(c.lqi_samples > 0).then_some(c.lqi_min),
                "airtime_ms":round(r.airtime_ms(), 1),
                "time_requests":c.time_requests,
                "failures":failures(c),
                "clusters":c.clusters().map(|(endpoint, cluster)| json!({"endpoint":endpoint,"cluster":cluster})).collect::<Vec<_>>(),
            })
        })
        .collect();
    json!({
        "network_id":input.network,"enabled":true,"scope":scope,
        "since":table.started_at.to_rfc3339_opts(SecondsFormat::Millis, true),
        "duration_seconds":elapsed,"bytes_per_device":ENTRY_BYTES,
        "memory_bytes":table.memory_bytes(),"routers":routers,"totals":totals,
        "devices_total":rows.len(),"devices":devices,"attention":attention,"tips":tips,
        "findings":findings,"truncated":truncated,
    })
}
fn suggestions(counters: &Device) -> Value {
    let mut out = Vec::new();
    for (endpoint, cluster) in counters.clusters() {
        for (c, attribute, minimum, maximum, change) in SUGGESTIONS {
            if *c == cluster {
                out.push(json!({"endpoint":endpoint,"cluster":cluster,"attribute":attribute,
                    "minimum_interval":minimum,"maximum_interval":maximum,"reportable_change":change}));
            }
        }
    }
    Value::Array(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn report(endpoint: u8, cluster: u16, attribute: u16, value: Value) -> Report {
        Report {
            ieee: "0x00124b0000000001".into(),
            endpoint,
            cluster,
            attribute,
            value,
        }
    }
    fn analyze_one(table: &Table, id: Uuid, now: Instant, routers: usize) -> Value {
        analyze(&Input {
            network: Uuid::nil(),
            table: Some(table),
            whole_network: true,
            devices: vec![Visible { id, name: "Plug" }],
            routers,
            now,
        })
    }
    fn codes(record: &Value) -> Vec<&str> {
        record["findings"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f["code"].as_str().unwrap())
            .collect()
    }

    #[test]
    fn an_entry_stays_within_its_documented_size() {
        assert_eq!(std::mem::size_of::<Device>(), 96);
        assert_eq!(ENTRY_BYTES, 112);
    }

    #[test]
    fn a_report_equal_to_the_clusters_previous_one_is_a_repeat() {
        let start = Instant::now();
        let mut table = Table::new([], start, Utc::now());
        let id = Uuid::new_v4();
        let temperature = report(1, 0x0402, 0, json!(2150));
        let humidity = report(1, 0x0405, 0, json!(4500));
        // Interleaved clusters still compare each with its own previous frame.
        table.reports(id, start, Some(200), std::slice::from_ref(&temperature));
        table.reports(id, start, Some(180), std::slice::from_ref(&humidity));
        table.reports(id, start, Some(220), std::slice::from_ref(&temperature));
        table.reports(id, start, Some(190), std::slice::from_ref(&humidity));
        let changed = report(1, 0x0402, 0, json!(2151));
        table.reports(id, start, None, std::slice::from_ref(&changed));
        let counters = *table.get(id).unwrap();
        assert_eq!(counters.messages, 5);
        assert_eq!(counters.repeats, 2);
        assert_eq!(counters.attributes, 5);
        assert_eq!((counters.lqi_samples, counters.lqi_min), (4, 180));
        assert_eq!(counters.lqi_sum, 790);
        // The same value on another endpoint is another cluster's first frame.
        table.reports(id, start, None, &[report(2, 0x0402, 0, json!(2151))]);
        assert_eq!(table.get(id).unwrap().repeats, 2);
    }

    #[test]
    fn a_fourth_cluster_replaces_the_least_recent() {
        let start = Instant::now();
        let mut table = Table::new([], start, Utc::now());
        let id = Uuid::new_v4();
        for cluster in [1, 2, 3, 4] {
            table.reports(id, start, None, &[report(1, cluster, 0, json!(1))]);
        }
        // Cluster 1 was forgotten, so its frame is new; cluster 4 is remembered.
        table.reports(id, start, None, &[report(1, 1, 0, json!(1))]);
        table.reports(id, start, None, &[report(1, 4, 0, json!(1))]);
        assert_eq!(table.get(id).unwrap().repeats, 1);
        let clusters: Vec<_> = table.get(id).unwrap().clusters().collect();
        assert_eq!(clusters, vec![(1, 4), (1, 1), (1, 3)]);
    }

    #[test]
    fn peak_and_active_seconds_follow_the_window_seconds() {
        let start = Instant::now();
        let mut table = Table::new([], start, Utc::now());
        let id = Uuid::new_v4();
        for offset in [0, 0, 0, 1, 5, 5] {
            table.command(id, start + Duration::from_millis(offset * 1000 + 10), None);
        }
        let counters = *table.get(id).unwrap();
        assert_eq!(counters.peak, 3);
        assert_eq!(counters.active_seconds, 3);
        assert_eq!(counters.messages, 6);
    }

    #[test]
    fn a_device_sending_twice_a_second_is_chatty_with_suggestions() {
        let start = Instant::now();
        let mut table = Table::new([], start, Utc::now());
        let id = Uuid::new_v4();
        for i in 0..1200u64 {
            let at = start + Duration::from_millis(i * 500);
            let power = report(1, 0x0b04, 0x050b, json!(i % 7));
            table.reports(id, at, Some(150), std::slice::from_ref(&power));
        }
        let record = analyze_one(&table, id, start + Duration::from_secs(600), 4);
        assert_eq!(codes(&record), ["chatty_device"]);
        let chatty = &record["findings"][0]["resources"][0];
        assert_eq!(chatty["per_minute"], 120.0, "{record}");
        assert_eq!(chatty["peak_per_second"], 2);
        // Suggestions cover the reported cluster's attributes: RMS voltage, current, power.
        let attributes: Vec<_> = chatty["suggestions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| {
                (
                    s["cluster"].as_u64().unwrap(),
                    s["attribute"].as_u64().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            attributes,
            [(0x0b04, 0x0505), (0x0b04, 0x0508), (0x0b04, 0x050b)]
        );
        assert_eq!(record["attention"], 1);
        assert_eq!(record["devices"][0]["lqi_average"], 150.0);
        // 1,200 frames of one attribute: 1,200 × (50 × 0.032 + 1.792) + 1,200 × 5 × 0.032 ms.
        assert_eq!(record["totals"]["airtime_ms"], 4262.4);
    }

    #[test]
    fn a_heartbeat_every_five_minutes_is_quiet_and_says_so() {
        let start = Instant::now();
        let mut table = Table::new([], start, Utc::now());
        let id = Uuid::new_v4();
        let unchanged = report(1, 0x0402, 0, json!(2150));
        for i in 0..24u64 {
            table.reports(
                id,
                start + Duration::from_secs(i * 300),
                None,
                std::slice::from_ref(&unchanged),
            );
        }
        let record = analyze_one(&table, id, start + Duration::from_secs(7200), 2);
        // 23 repeats are 96 % of its frames, but fewer than one a minute.
        assert_eq!(record["devices"][0]["repeats"], 23);
        assert_eq!(codes(&record), ["all_quiet"]);
        let mut fresh = Table::new([], start, Utc::now());
        fresh.reports(id, start, None, std::slice::from_ref(&unchanged));
        let early = analyze_one(&fresh, id, start + Duration::from_secs(60), 2);
        assert_eq!(codes(&early), ["all_quiet", "short_window"]);
        assert_eq!(early["findings"][1]["params"]["seconds"], 60);
    }

    #[test]
    fn rapid_repeats_get_a_tip_without_needing_attention() {
        let start = Instant::now();
        let mut table = Table::new([], start, Utc::now());
        let id = Uuid::new_v4();
        let unchanged = report(1, 0x0006, 0, json!(true));
        // Every 12 seconds: below the chatty rates, but five repeats a minute.
        for i in 0..75u64 {
            table.reports(
                id,
                start + Duration::from_secs(i * 12),
                None,
                std::slice::from_ref(&unchanged),
            );
        }
        let record = analyze_one(&table, id, start + Duration::from_secs(900), 2);
        assert_eq!(codes(&record), ["all_quiet", "repeated_reports"]);
        let listed = &record["findings"][1]["resources"][0];
        assert_eq!(listed["repeats"], 74);
        assert_eq!(listed["repeat_percent"], 98.7);
    }

    #[test]
    fn failures_count_by_cause_and_estimate_route_requests() {
        let start = Instant::now();
        let mut table = Table::new([], start, Utc::now());
        let id = Uuid::new_v4();
        for cause in [
            Undelivered::NoRoute,
            Undelivered::NoRoute,
            Undelivered::NoAck,
            Undelivered::NoResponse,
            Undelivered::ChannelBusy,
            Undelivered::CoordinatorBusy,
            Undelivered::Expired,
        ] {
            table.undelivered(id, cause);
        }
        table.time_requested(id);
        table.input_lost();
        let record = analyze_one(&table, id, start + Duration::from_secs(1200), 5);
        assert_eq!(
            codes(&record),
            [
                "busy_channel",
                "route_requests",
                "coordinator_busy",
                "radio_link",
                "expired"
            ]
        );
        let failures = &record["totals"]["failures"];
        assert_eq!(failures["no_route"], 2);
        assert_eq!(failures["no_ack"], 1);
        assert_eq!(failures["other"], 0);
        // Four failures start route discovery: each at least the coordinator and five
        // routers; up to 1 + 3 × 5 frames for no route and 1 + 2 × 5 for the others.
        let route = &record["findings"][1]["params"];
        assert_eq!(route["failures"], 4);
        assert_eq!(route["frames_min"], 24);
        assert_eq!(route["frames_max"], 2 * 16 + 2 * 11);
        assert_eq!(route["airtime_ms"], 59.1);
        // Two unanswered commands are below the per-device threshold.
        assert!(!codes(&record).contains(&"unacknowledged"));
        assert_eq!(record["totals"]["input_lost"], 1);
        assert_eq!(record["attention"], 4);
    }

    #[test]
    fn a_device_scoped_caller_gets_no_network_counters_or_route_estimate() {
        let start = Instant::now();
        let mut table = Table::new([], start, Utc::now());
        let (own, other) = (Uuid::new_v4(), Uuid::new_v4());
        for _ in 0..4 {
            table.undelivered(own, Undelivered::NoAck);
            table.undelivered(other, Undelivered::NoRoute);
        }
        table.link_lost();
        let record = analyze(&Input {
            network: Uuid::nil(),
            table: Some(&table),
            whole_network: false,
            devices: vec![Visible {
                id: own,
                name: "Own",
            }],
            routers: 3,
            now: start + Duration::from_secs(900),
        });
        assert_eq!(record["scope"], "devices");
        assert_eq!(codes(&record), ["unacknowledged"]);
        assert_eq!(record["totals"]["failures"]["no_route"], 0);
        assert_eq!(record["totals"]["link_lost"], Value::Null);
        assert_eq!(record["routers"], Value::Null);
        assert_eq!(record["devices_total"], 1);
    }

    #[test]
    fn a_first_message_is_no_rate_of_one_a_second() {
        let start = Instant::now();
        let mut table = Table::new([], start, Utc::now());
        let id = Uuid::new_v4();
        table.reports(id, start, None, &[report(1, 0x0402, 0, json!(2150))]);
        let record = analyze_one(&table, id, start + Duration::from_millis(500), 1);
        assert_eq!(codes(&record), ["all_quiet", "short_window"]);
        // One message over the ten-second floor.
        assert_eq!(record["devices"][0]["per_minute"], 6.0);
    }

    #[test]
    fn switched_off_there_is_no_table_and_no_memory() {
        let record = analyze(&Input {
            network: Uuid::nil(),
            table: None,
            whole_network: true,
            devices: vec![],
            routers: 0,
            now: Instant::now(),
        });
        assert_eq!(record["enabled"], false);
        assert_eq!(record["memory_bytes"], 0);
        assert_eq!(record["bytes_per_device"], 112);
    }

    #[test]
    fn memory_is_one_entry_per_device() {
        let devices: Vec<Uuid> = (0..100).map(|_| Uuid::new_v4()).collect();
        let mut table = Table::new(devices.clone(), Instant::now(), Utc::now());
        assert_eq!(table.memory_bytes(), 100 * 112);
        // Counting the network's own devices allocates nothing more.
        for id in &devices {
            table.command(*id, Instant::now(), Some(200));
        }
        assert_eq!(table.memory_bytes(), 100 * 112);
        // A device that joined while counting adds exactly its entry.
        let joined = Uuid::new_v4();
        table.undelivered(joined, Undelivered::NoAck);
        assert_eq!(table.memory_bytes(), 101 * 112);
        assert_eq!(table.get(joined).unwrap().failures[0], 1);
        let empty = Table::new([], Instant::now(), Utc::now());
        assert_eq!(empty.memory_bytes(), 0);
    }
}
