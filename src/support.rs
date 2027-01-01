//! Device support recordings: one bounded, in-memory recording of one device at a time,
//! for adding support for it. Native backends report the frames they exchange with the
//! device at their shared send and receive points; the application reports the readings,
//! cluster commands and operations it handles and the steps the user marks. While nothing
//! is recorded, a frame costs one atomic load.
use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{Value, json};
use std::sync::{
    Mutex,
    atomic::{AtomicU64, Ordering},
};
use std::time::{Duration, Instant};
use uuid::Uuid;

pub const RECORDS: usize = 1024;
pub const BYTES: usize = 256 * 1024;
/// Frame payload bytes kept per record.
pub const PAYLOAD: usize = 128;
pub const STEPS: usize = 32;
/// Records one page of the recording returns.
pub const PAGE: usize = 256;
pub const DURATION_DEFAULT_S: u64 = 600;
pub const DURATION_RANGE_S: std::ops::RangeInclusive<u64> = 60..=1800;
/// An ended recording is dropped this long after it ended.
pub const RETAINED: Duration = Duration::from_secs(3600);
/// Discovery asks at most this many clusters of a device.
pub const DISCOVERY_CLUSTERS: usize = 32;
pub const DISCOVERY_TIMEOUT_MAX_MS: u64 = 600_000;
/// Discovery results kept in a recording.
const DISCOVERY_BYTES: usize = 64 * 1024;
/// Every record is charged this much beside its payload and value text.
const RECORD_COST: usize = 96;
/// Door Lock and IAS ACE frames carry PIN and arming codes; Green Power frames, which a
/// router relays as a proxy, carry GPD keys in commissioning notifications; Touchlink
/// commissioning frames carry the network key. ZDO frames (profile 0), whose payloads are
/// withheld too, carry IEEE addresses.
const WITHHELD: [u16; 4] = [0x0101, 0x0501, 0x0021, 0x1000];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Recording,
    Stopped,
    Full,
}
impl State {
    fn name(self) -> &'static str {
        match self {
            Self::Recording => "recording",
            Self::Stopped => "stopped",
            Self::Full => "full",
        }
    }
}
#[derive(Clone, Debug)]
pub struct Step {
    pub index: usize,
    pub key: String,
    pub note: Option<String>,
    pub at_ms: u64,
}
/// The ZCL header of a recorded frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Zcl {
    pub frame_type: u8,
    pub manufacturer: Option<u16>,
    pub sequence: u8,
    pub command: u8,
    pub server_to_client: bool,
}
impl Zcl {
    /// The header of a ZCL frame and the offset of its payload.
    pub fn parse(bytes: &[u8]) -> Option<(Self, usize)> {
        let control = *bytes.first()?;
        let manufacturer = if control & 0x04 != 0 {
            Some(u16::from_le_bytes([*bytes.get(1)?, *bytes.get(2)?]))
        } else {
            None
        };
        let header = if manufacturer.is_some() { 5 } else { 3 };
        if bytes.len() < header || control & 0x03 > 1 {
            return None;
        }
        Some((
            Self {
                frame_type: control & 0x03,
                manufacturer,
                sequence: bytes[header - 2],
                command: bytes[header - 1],
                server_to_client: control & 0x08 != 0,
            },
            header,
        ))
    }
}
#[derive(Clone, Debug)]
pub enum Kind {
    Frame {
        inbound: bool,
        profile: Option<u16>,
        endpoint: u8,
        cluster: u16,
        zcl: Option<Zcl>,
        payload: Vec<u8>,
        length: usize,
        redacted: bool,
        link: crate::radio::Link,
    },
    Reading {
        endpoint: u8,
        cluster: u16,
        attribute: u16,
        value: Value,
        interpreted: Vec<String>,
        redacted: bool,
    },
    Command {
        endpoint: u8,
        cluster: u16,
        command: u8,
        manufacturer: Option<u16>,
        server_to_client: bool,
        payload: Vec<u8>,
        interpreted: Option<String>,
        redacted: bool,
    },
    Operation {
        action: String,
        status: String,
        code: Option<String>,
    },
}
#[derive(Clone, Debug)]
pub struct Record {
    pub seq: u64,
    pub at_ms: u64,
    pub step: Option<usize>,
    pub kind: Kind,
}
impl Record {
    pub fn json(&self) -> Value {
        let mut v = match &self.kind {
            Kind::Frame {
                inbound,
                profile,
                endpoint,
                cluster,
                zcl,
                payload,
                length,
                redacted,
                link,
            } => {
                let mut v = json!({"kind":"frame","direction":if *inbound {"in"} else {"out"},"endpoint":endpoint,
                    "cluster":cluster,"payload_hex":hex::encode(payload),"length":length,
                    "truncated":payload.len() < *length && !redacted,"redacted":redacted});
                if let Some(profile) = profile {
                    v["profile"] = json!(profile);
                }
                if let Some(z) = zcl {
                    v["frame_type"] = json!(z.frame_type);
                    v["manufacturer"] = json!(z.manufacturer);
                    v["sequence"] = json!(z.sequence);
                    v["command"] = json!(z.command);
                    v["server_to_client"] = json!(z.server_to_client);
                }
                if let Some(lqi) = link.lqi {
                    v["lqi"] = json!(lqi);
                }
                if let Some(rssi) = link.rssi {
                    v["rssi"] = json!(rssi);
                }
                v
            }
            Kind::Reading {
                endpoint,
                cluster,
                attribute,
                value,
                interpreted,
                redacted,
            } => {
                json!({"kind":"reading","endpoint":endpoint,"cluster":cluster,"attribute":attribute,
                "value":value,"interpreted":interpreted,"redacted":redacted})
            }
            Kind::Command {
                endpoint,
                cluster,
                command,
                manufacturer,
                server_to_client,
                payload,
                interpreted,
                redacted,
            } => json!({"kind":"command","endpoint":endpoint,"cluster":cluster,"command":command,
                "manufacturer":manufacturer,"server_to_client":server_to_client,
                "payload_hex":hex::encode(payload),"interpreted":interpreted,"redacted":redacted}),
            Kind::Operation {
                action,
                status,
                code,
            } => json!({"kind":"operation","action":action,"status":status,"code":code}),
        };
        v["seq"] = json!(self.seq);
        v["at_ms"] = json!(self.at_ms);
        v["step"] = json!(self.step);
        v
    }
    fn cost(&self) -> usize {
        RECORD_COST
            + match &self.kind {
                Kind::Frame { payload, .. } | Kind::Command { payload, .. } => payload.len(),
                Kind::Reading {
                    value, interpreted, ..
                } => value.to_string().len() + interpreted.iter().map(String::len).sum::<usize>(),
                Kind::Operation {
                    action,
                    status,
                    code,
                } => action.len() + status.len() + code.as_ref().map_or(0, String::len),
            }
    }
}
/// One device's recording.
#[derive(Clone, Debug)]
pub struct Recording {
    pub resource: Uuid,
    pub network: Uuid,
    ieee: u64,
    pub started_at: DateTime<Utc>,
    started: Instant,
    pub ends_at: DateTime<Utc>,
    ends: Instant,
    pub state: State,
    pub ended_at: Option<DateTime<Utc>>,
    ended: Option<Instant>,
    pub steps: Vec<Step>,
    pub records: Vec<Record>,
    pub bytes: usize,
    seq: u64,
    pub discovery: Vec<Value>,
    discovery_bytes: usize,
}
impl Recording {
    fn at_ms(&self, now: Instant) -> u64 {
        now.saturating_duration_since(self.started).as_millis() as u64
    }
    fn end(&mut self, state: State, now: Instant) {
        if self.state == State::Recording {
            self.state = state;
            self.ended = Some(now);
            self.ended_at = Some(Utc::now());
        }
    }
    pub fn summary(&self) -> Value {
        json!({"resource_id":self.resource,"state":self.state.name(),
            "started_at":self.started_at.to_rfc3339_opts(SecondsFormat::Millis, true),
            "ends_at":self.ends_at.to_rfc3339_opts(SecondsFormat::Millis, true),
            "ended_at":self.ended_at.map(|t| t.to_rfc3339_opts(SecondsFormat::Millis, true)),
            "usage":{"records":self.records.len(),"bytes":self.bytes},
            "limits":{"records":RECORDS,"bytes":BYTES},
            "steps":self.steps.iter().map(|s| json!({"index":s.index,"key":s.key,"note":s.note,"at_ms":s.at_ms})).collect::<Vec<_>>(),
            "discovery":self.discovery})
    }
    /// The summary with the records after `after`, at most one page.
    pub fn page(&self, after: Option<u64>) -> Value {
        let mut value = self.summary();
        let pending = self
            .records
            .iter()
            .filter(|r| after.is_none_or(|a| r.seq > a));
        let records = pending
            .clone()
            .take(PAGE)
            .map(Record::json)
            .collect::<Vec<_>>();
        let more = pending.count() > PAGE;
        let next = records.last().and_then(|r| r["seq"].as_u64()).or(after);
        value["records"] = json!(records);
        value["next"] = json!(next);
        value["more"] = json!(more);
        value
    }
    pub fn ieee_prefix(&self) -> String {
        let bytes = self.ieee.to_be_bytes();
        format!("{:02x}:{:02x}:{:02x}", bytes[0], bytes[1], bytes[2])
    }
}
#[derive(Debug, PartialEq, Eq)]
pub enum Refusal {
    /// A recording is active; it must stop first.
    Active,
    /// The device named is not being recorded.
    Inactive,
    /// The recording already holds the most steps it can.
    Steps,
}
impl Refusal {
    pub fn error(&self) -> crate::model::ApiError {
        match self {
            Self::Active => crate::model::ApiError::new(
                409,
                "support_recording_active",
                "a support recording is active; stop it first",
            ),
            Self::Inactive => crate::model::ApiError::new(
                409,
                "support_recording_inactive",
                "this device is not being recorded",
            ),
            Self::Steps => crate::model::ApiError::new(
                422,
                "support_recording_steps",
                "the recording holds the most steps it can",
            ),
        }
    }
}
/// The IEEE address as a number; `None` for a malformed address.
pub fn ieee_value(ieee: &str) -> Option<u64> {
    let hex = ieee.strip_prefix("0x")?;
    (hex.len() == 16)
        .then(|| u64::from_str_radix(hex, 16).ok())
        .flatten()
        .filter(|v| *v != 0)
}
/// The recorder: at most one recording, active or ended.
pub struct Recorder {
    /// The IEEE address being recorded, 0 when none: the frames' fast path.
    active: AtomicU64,
    recording: Mutex<Option<Recording>>,
}
impl Default for Recorder {
    fn default() -> Self {
        Self::new()
    }
}
impl Recorder {
    pub const fn new() -> Self {
        Self {
            active: AtomicU64::new(0),
            recording: Mutex::new(None),
        }
    }
    fn lock(&self) -> std::sync::MutexGuard<'_, Option<Recording>> {
        self.recording.lock().unwrap_or_else(|e| e.into_inner())
    }
    /// Start recording a device; an ended recording is replaced.
    pub fn start(
        &self,
        resource: Uuid,
        network: Uuid,
        ieee: &str,
        duration: Duration,
    ) -> Result<Value, Refusal> {
        let ieee = ieee_value(ieee).ok_or(Refusal::Inactive)?;
        let mut slot = self.lock();
        let now = Instant::now();
        if let Some(current) = slot.as_mut() {
            Self::expire(current, now);
            if current.state == State::Recording {
                return Err(Refusal::Active);
            }
        }
        let started_at = Utc::now();
        let recording = Recording {
            resource,
            network,
            ieee,
            started_at,
            started: now,
            ends_at: started_at + chrono::Duration::seconds(duration.as_secs() as i64),
            ends: now + duration,
            state: State::Recording,
            ended_at: None,
            ended: None,
            steps: vec![],
            records: vec![],
            bytes: 0,
            seq: 0,
            discovery: vec![],
            discovery_bytes: 0,
        };
        let summary = recording.summary();
        *slot = Some(recording);
        self.active.store(ieee, Ordering::Release);
        Ok(summary)
    }
    fn expire(recording: &mut Recording, now: Instant) {
        if recording.state == State::Recording && now >= recording.ends {
            recording.end(State::Stopped, recording.ends);
        }
    }
    /// End a recording whose time is up, and drop one ended over an hour ago.
    pub fn maintain(&self) {
        let now = Instant::now();
        let mut slot = self.lock();
        if let Some(current) = slot.as_mut() {
            Self::expire(current, now);
            if current.state != State::Recording {
                self.active.store(0, Ordering::Release);
            }
            if current
                .ended
                .is_some_and(|ended| now.saturating_duration_since(ended) >= RETAINED)
            {
                *slot = None;
            }
        }
    }
    fn active_for(
        &self,
        resource: Uuid,
    ) -> Result<std::sync::MutexGuard<'_, Option<Recording>>, Refusal> {
        let now = Instant::now();
        let mut slot = self.lock();
        match slot.as_mut() {
            Some(r) if r.resource == resource => {
                Self::expire(r, now);
                if r.state != State::Recording {
                    self.active.store(0, Ordering::Release);
                    return Err(Refusal::Inactive);
                }
                Ok(slot)
            }
            _ => Err(Refusal::Inactive),
        }
    }
    /// Mark the start of a user step; later records carry its index.
    pub fn step(&self, resource: Uuid, key: &str, note: Option<&str>) -> Result<usize, Refusal> {
        let mut slot = self.active_for(resource)?;
        let r = slot.as_mut().expect("checked active");
        if r.steps.len() >= STEPS {
            return Err(Refusal::Steps);
        }
        let index = r.steps.len();
        let at_ms = r.at_ms(Instant::now());
        r.steps.push(Step {
            index,
            key: key.into(),
            note: note.map(String::from),
            at_ms,
        });
        Ok(index)
    }
    pub fn stop(&self, resource: Uuid) -> Result<Value, Refusal> {
        let mut slot = self.active_for(resource)?;
        let r = slot.as_mut().expect("checked active");
        r.end(State::Stopped, Instant::now());
        self.active.store(0, Ordering::Release);
        Ok(r.summary())
    }
    /// Drop the device's recording, active or ended.
    pub fn clear(&self, resource: Uuid) -> Result<(), Refusal> {
        let mut slot = self.lock();
        if slot.as_ref().is_none_or(|r| r.resource != resource) {
            return Err(Refusal::Inactive);
        }
        *slot = None;
        self.active.store(0, Ordering::Release);
        Ok(())
    }
    /// Whether this device is being recorded.
    pub fn recording(&self, resource: Uuid) -> bool {
        self.active.load(Ordering::Acquire) != 0
            && self
                .lock()
                .as_ref()
                .is_some_and(|r| r.resource == resource && r.state == State::Recording)
    }
    /// Whether anything is being recorded: the cheap check before building a record.
    pub fn any(&self) -> bool {
        self.active.load(Ordering::Acquire) != 0
    }
    fn push(&self, ieee: Option<u64>, resource: Option<Uuid>, kind: Kind) {
        let mut slot = self.lock();
        let Some(r) = slot.as_mut() else {
            return;
        };
        if ieee.is_some_and(|i| i != r.ieee) || resource.is_some_and(|id| id != r.resource) {
            return;
        }
        let now = Instant::now();
        Self::expire(r, now);
        if r.state != State::Recording {
            self.active.store(0, Ordering::Release);
            return;
        }
        r.seq += 1;
        let record = Record {
            seq: r.seq,
            at_ms: r.at_ms(now),
            step: r.steps.last().map(|s| s.index),
            kind,
        };
        let cost = record.cost();
        if r.records.len() >= RECORDS || r.bytes + cost > BYTES {
            r.end(State::Full, now);
            self.active.store(0, Ordering::Release);
            return;
        }
        r.bytes += cost;
        r.records.push(record);
    }
    /// A frame a native backend exchanged with a device: the APS payload (a ZCL frame for
    /// application profiles).
    #[allow(clippy::too_many_arguments)]
    pub fn frame(
        &self,
        ieee: &str,
        inbound: bool,
        profile: Option<u16>,
        endpoint: u8,
        cluster: u16,
        bytes: &[u8],
        link: crate::radio::Link,
    ) {
        let active = self.active.load(Ordering::Acquire);
        if active == 0 || ieee_value(ieee) != Some(active) {
            return;
        }
        let zcl = if profile == Some(0) {
            None
        } else {
            Zcl::parse(bytes).map(|(zcl, _)| zcl)
        };
        // ZDO frames carry IEEE addresses; a withheld cluster keeps its ZCL header only.
        let redacted = profile == Some(0) || WITHHELD.contains(&cluster);
        let payload = if redacted {
            Vec::new()
        } else {
            bytes[..bytes.len().min(PAYLOAD)].to_vec()
        };
        self.push(
            Some(active),
            None,
            Kind::Frame {
                inbound,
                profile,
                endpoint,
                cluster,
                zcl,
                payload,
                length: bytes.len(),
                redacted,
                link,
            },
        );
    }
    /// A reading the application received and the properties its plan made of it.
    pub fn reading(&self, resource: Uuid, report: &crate::radio::Report, interpreted: Vec<String>) {
        if !self.any() {
            return;
        }
        let redacted = WITHHELD.contains(&report.cluster);
        self.push(
            None,
            Some(resource),
            Kind::Reading {
                endpoint: report.endpoint,
                cluster: report.cluster,
                attribute: report.attribute,
                value: if redacted {
                    Value::Null
                } else {
                    report.value.clone()
                },
                interpreted,
                redacted,
            },
        );
    }
    /// A cluster command the application received and the event action it became.
    pub fn command(
        &self,
        resource: Uuid,
        command: &crate::device_events::ClusterCommand,
        interpreted: Option<String>,
    ) {
        if !self.any() {
            return;
        }
        let redacted = WITHHELD.contains(&command.cluster);
        self.push(
            None,
            Some(resource),
            Kind::Command {
                endpoint: command.endpoint,
                cluster: command.cluster,
                command: command.command,
                manufacturer: command.manufacturer,
                server_to_client: command.server_to_client,
                payload: if redacted {
                    Vec::new()
                } else {
                    command.payload[..command.payload.len().min(PAYLOAD)].to_vec()
                },
                interpreted,
                redacted,
            },
        );
    }
    /// A finished operation on the device: action, status and error code only.
    pub fn operation(&self, resource: Uuid, action: &str, status: &str, code: Option<&str>) {
        if !self.any() {
            return;
        }
        self.push(
            None,
            Some(resource),
            Kind::Operation {
                action: action.into(),
                status: status.into(),
                code: code.map(String::from),
            },
        );
    }
    /// Discovery results for the recorded device, kept within their own bound.
    pub fn discovery(&self, resource: Uuid, clusters: Vec<Value>) {
        let mut slot = self.lock();
        let Some(r) = slot.as_mut().filter(|r| r.resource == resource) else {
            return;
        };
        for cluster in clusters {
            let cost = cluster.to_string().len();
            if r.discovery_bytes + cost > DISCOVERY_BYTES {
                break;
            }
            // A later answer for the same endpoint and cluster replaces the earlier one.
            r.discovery.retain(|d| {
                (d["endpoint"].clone(), d["cluster"].clone())
                    != (cluster["endpoint"].clone(), cluster["cluster"].clone())
            });
            r.discovery_bytes += cost;
            r.discovery.push(cluster);
        }
    }
    /// A copy of the device's recording, active or ended.
    pub fn snapshot(&self, resource: Uuid) -> Option<Recording> {
        let now = Instant::now();
        let mut slot = self.lock();
        let r = slot.as_mut().filter(|r| r.resource == resource)?;
        Self::expire(r, now);
        Some(r.clone())
    }
    /// The device's recording with one page of records after `after`.
    pub fn page(&self, resource: Uuid, after: Option<u64>) -> Option<Value> {
        let now = Instant::now();
        let mut slot = self.lock();
        let r = slot.as_mut().filter(|r| r.resource == resource)?;
        Self::expire(r, now);
        Some(r.page(after))
    }
    /// The recorded device, if a recording is active.
    pub fn active_resource(&self) -> Option<Uuid> {
        if !self.any() {
            return None;
        }
        self.lock()
            .as_ref()
            .filter(|r| r.state == State::Recording)
            .map(|r| r.resource)
    }
}
static RECORDER: Recorder = Recorder::new();
/// The gateway's recorder.
pub fn global() -> &'static Recorder {
    &RECORDER
}

#[cfg(test)]
mod tests {
    use super::*;

    const IEEE: &str = "0x00124b0001020304";
    fn started() -> (Recorder, Uuid) {
        let recorder = Recorder::new();
        let id = Uuid::new_v4();
        recorder
            .start(id, Uuid::nil(), IEEE, Duration::from_secs(600))
            .unwrap();
        (recorder, id)
    }
    fn report(cluster: u16, value: Value) -> crate::radio::Report {
        crate::radio::Report {
            ieee: IEEE.into(),
            endpoint: 1,
            cluster,
            attribute: 2,
            value,
        }
    }

    #[test]
    fn frames_of_other_devices_and_idle_recorders_are_not_kept() {
        let idle = Recorder::new();
        idle.frame(
            IEEE,
            true,
            Some(0x0104),
            1,
            6,
            &[0x18, 1, 0x0a],
            Default::default(),
        );
        assert!(!idle.any());
        let (recorder, id) = started();
        recorder.frame(
            "0x00124b0009090909",
            true,
            Some(0x0104),
            1,
            6,
            &[0x18, 1, 0x0a],
            Default::default(),
        );
        recorder.frame(
            IEEE,
            true,
            Some(0x0104),
            1,
            6,
            &[0x1c, 0x5f, 0x11, 7, 0x0a, 0, 0],
            Default::default(),
        );
        let page = recorder.page(id, None).unwrap();
        let records = page["records"].as_array().unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0]["manufacturer"], 0x115f);
        assert_eq!(records[0]["command"], 0x0a);
        assert_eq!(records[0]["sequence"], 7);
        assert_eq!(records[0]["server_to_client"], true);
        assert_eq!(records[0]["direction"], "in");
    }

    #[test]
    fn steps_label_later_records_and_pages_follow_the_cursor() {
        let (recorder, id) = started();
        recorder.reading(id, &report(0xef00, json!(215)), vec![]);
        assert_eq!(recorder.step(id, "press_once", Some("left")).unwrap(), 0);
        recorder.reading(id, &report(0xef00, json!(216)), vec!["temperature".into()]);
        let page = recorder.page(id, None).unwrap();
        let records = page["records"].as_array().unwrap();
        assert_eq!(records[0]["step"], Value::Null);
        assert_eq!(records[1]["step"], 0);
        assert_eq!(records[1]["interpreted"], json!(["temperature"]));
        assert_eq!(page["steps"][0]["note"], "left");
        let later = recorder
            .page(id, Some(records[0]["seq"].as_u64().unwrap()))
            .unwrap();
        assert_eq!(later["records"].as_array().unwrap().len(), 1);
        assert_eq!(later["next"], records[1]["seq"]);
        assert_eq!(later["more"], false);
    }

    #[test]
    fn lock_and_alarm_code_payloads_and_values_are_withheld() {
        let (recorder, id) = started();
        recorder.frame(
            IEEE,
            false,
            Some(0x0104),
            1,
            0x0101,
            &[0x01, 2, 5, 0, 1, 0, 4, 0x31, 0x32, 0x33, 0x34],
            Default::default(),
        );
        recorder.reading(id, &report(0x0101, json!("1234")), vec![]);
        let command = crate::device_events::ClusterCommand {
            ieee: IEEE.into(),
            endpoint: 1,
            cluster: 0x0501,
            command: 0,
            sequence: 1,
            server_to_client: false,
            manufacturer: None,
            payload: vec![3, 4, 0x31, 0x32, 0x33, 0x34, 1],
        };
        recorder.command(id, &command, None);
        // A router relaying a GPD's commissioning notification as a Green Power proxy: the
        // frame holds the GPD key (here 16 bytes of 0x31..0x34).
        let mut notification = vec![0x11, 3, 0x04];
        notification.extend([0x31, 0x32, 0x33, 0x34].repeat(4));
        recorder.frame(
            IEEE,
            true,
            Some(0xa1e0),
            242,
            0x0021,
            &notification,
            Default::default(),
        );
        let page = recorder.page(id, None).unwrap();
        let text = page.to_string();
        assert!(
            !text.contains("31323334") && !text.contains("1234"),
            "{text}"
        );
        let records = page["records"].as_array().unwrap();
        assert_eq!(records.len(), 4);
        assert!(records.iter().all(|r| r["redacted"] == true));
        // The header stays readable: the frame was a Set PIN Code command.
        assert_eq!(records[0]["command"], 5);
        assert_eq!(records[0]["length"], 11);
    }

    #[test]
    fn a_full_recording_stops_and_keeps_what_it_holds() {
        let (recorder, id) = started();
        let payload = vec![0x18; 120];
        let mut kept = 0;
        for _ in 0..RECORDS + 10 {
            recorder.frame(
                IEEE,
                true,
                Some(0x0104),
                1,
                0xfc00,
                &payload,
                Default::default(),
            );
            kept += 1;
        }
        let snapshot = recorder.snapshot(id).unwrap();
        assert_eq!(snapshot.state, State::Full);
        assert!(snapshot.bytes <= BYTES);
        assert!(snapshot.records.len() < kept);
        assert!(!recorder.any());
        // Nothing more is recorded once full.
        let held = snapshot.records.len();
        recorder.reading(id, &report(6, json!(1)), vec![]);
        assert_eq!(recorder.snapshot(id).unwrap().records.len(), held);
    }

    #[test]
    fn one_device_at_a_time_and_steps_need_its_active_recording() {
        let (recorder, id) = started();
        let other = Uuid::new_v4();
        assert_eq!(
            recorder.start(
                other,
                Uuid::nil(),
                "0x00124b0009090909",
                Duration::from_secs(60)
            ),
            Err(Refusal::Active)
        );
        assert_eq!(
            recorder.step(other, "press_once", None),
            Err(Refusal::Inactive)
        );
        recorder.stop(id).unwrap();
        assert_eq!(
            recorder.step(id, "press_once", None),
            Err(Refusal::Inactive)
        );
        // An ended recording is replaced by the next start.
        recorder
            .start(
                other,
                Uuid::nil(),
                "0x00124b0009090909",
                Duration::from_secs(60),
            )
            .unwrap();
        assert!(recorder.snapshot(id).is_none());
        for i in 0..STEPS {
            recorder.step(other, &format!("s{i}"), None).unwrap();
        }
        assert_eq!(recorder.step(other, "more", None), Err(Refusal::Steps));
        recorder.clear(other).unwrap();
        assert!(recorder.snapshot(other).is_none());
        assert!(!recorder.any());
    }

    #[test]
    fn discovery_answers_replace_earlier_ones_for_the_same_cluster() {
        let (recorder, id) = started();
        recorder.discovery(
            id,
            vec![json!({"endpoint":1,"cluster":6,"status":"no_answer"})],
        );
        recorder.discovery(
            id,
            vec![
                json!({"endpoint":1,"cluster":6,"status":"complete"}),
                json!({"endpoint":1,"cluster":8,"status":"complete"}),
            ],
        );
        let snapshot = recorder.snapshot(id).unwrap();
        assert_eq!(snapshot.discovery.len(), 2);
        assert_eq!(snapshot.discovery[0]["status"], "complete");
    }
}
