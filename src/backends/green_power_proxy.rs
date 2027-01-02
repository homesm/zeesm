//! The proxy side of the coordinator's Green Power Combo Basic on ZigbeeHostStack (Green
//! Power Basic 1.1.2, A.3.2.7, A.3.5.2.3, A.3.5.2.4). The coordinator's own sink
//! (`green_power`) handles the GPDs zeesm commissioned; this proxy forwards the GPD frames the
//! coordinator's radio hears to the other sinks of the network that paired them, as every
//! Zigbee router's Basic Proxy does.
//!
//! The Proxy Table is filled from the GP Pairing commands other sinks and commissioning tools
//! broadcast (or unicast), for SrcID GPDs (ApplicationID 0b000) in lightweight unicast,
//! derived groupcast and pre-commissioned groupcast. A frame from a paired GPD is checked
//! against the entry's security level and key type, for freshness and, when protected, for
//! its MIC with the entry's key (level 3 is decrypted), and forwarded in GP Notifications:
//! unicast to each lightweight sink without alias after Dmin, and to the derived or
//! pre-commissioned groups with proxy aliasing (A.3.6.3.3). While a sink holds the proxy in
//! commissioning mode, commissioning frames go to it in GP Commissioning Notifications
//! (A.3.9.1 steps 6, 12 and 17). GP Proxy Table Requests and reads of the proxy attributes
//! report the table, and a device that announces an address the proxy uses as an alias is
//! told so (A.3.6.3.4.2). The table is a private owner-only file beside the sink table
//! (`<data_dir>/green-power/<network>.proxy.json`), written before a pairing or sink address
//! change takes effect (a failed write leaves the table as it was and sends nothing) and at
//! most once a second as frame counters advance.
//!
//! Outside this proxy: GPDs with an IEEE address (ApplicationID 0b010), full unicast (not part
//! of a Basic Proxy), Proxy Table maintenance (GP Pairing Search for unknown GPDs) and the
//! SelectedSender role of bidirectional commissioning: delivering a GPDF within gpdRxOffset of
//! the GPD's own frame needs timed transmission the host does not have, so notifications say
//! the proxy has no bidirectional capability and a full gpTxQueue, and GP Responses that name
//! the coordinator are dropped.
use super::green_power::{Frame, Origin};
use age::secrecy::zeroize::Zeroizing;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, VecDeque},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU8, Ordering},
    },
    time::Duration,
};
use tokio::time::Instant;
use uuid::Uuid;

/// Green Power cluster commands, server to client (sink to proxy, A.3.3.5) ...
const PAIRING: u8 = 0x01;
const PROXY_COMMISSIONING_MODE: u8 = 0x02;
const RESPONSE: u8 = 0x06;
const PROXY_TABLE_REQUEST: u8 = 0x0b;
/// ... and client to server (proxy to sink, A.3.3.4).
const NOTIFICATION: u8 = 0x00;
const COMMISSIONING_NOTIFICATION: u8 = 0x04;
const PROXY_TABLE_RESPONSE: u8 = 0x0b;
/// GPD commands (A.4.1).
const COMMISSIONING: u8 = 0xe0;
const DECOMMISSIONING: u8 = 0xe1;
const SUCCESS: u8 = 0xe2;
const CHANNEL_REQUEST: u8 = 0xe3;
/// Communication modes of a pairing (Table 27).
const FULL_UNICAST: u32 = 0b00;
const DERIVED_GROUPCAST: u32 = 0b01;
const COMMISSIONED_GROUPCAST: u32 = 0b10;
const LIGHTWEIGHT_UNICAST: u32 = 0b11;
/// gppMaxProxyTableEntries: GPDs the proxy forwards for (A.3.4.2.1).
pub const MAX_ENTRIES: usize = 64;
/// Sinks of one GPD per list: the minimum configurations of A.3.4.2.2.2.
const MAX_SINKS: usize = 2;
const MAX_GROUPS: usize = 2;
/// gppCommissioningWindow default (A.3.6.3.2).
const COMMISSIONING_WINDOW: Duration = Duration::from_secs(180);
/// gpDuplicateTimeout (A.3.6.1.2.1) and the frames remembered for it.
const DUPLICATE_TIMEOUT: Duration = Duration::from_secs(2);
const RECENT: usize = 64;
/// Dmin_u and Dmin_b (A.3.6.3.1), and the quality-based part of gppTunnelingDelay per Link
/// quality step below excellent.
const DMIN_UNIDIRECTIONAL: Duration = Duration::from_millis(5);
const DMIN_BIDIRECTIONAL: Duration = Duration::from_millis(32);
const QUALITY_STEP: Duration = Duration::from_millis(32);
/// Dmax (A.3.6.3.1): the latest a conflict Device_annce goes out.
const DMAX_MS: u64 = 100;
/// Room for Proxy Table entries in one unfragmented response frame (A.3.4.2.2.1).
const TABLE_ROOM: usize = 64;
/// ZCL statuses.
const STATUS_SUCCESS: u8 = 0x00;
const STATUS_INVALID_FIELD: u8 = 0x85;
const STATUS_UNSUPPORTED_ATTRIBUTE: u8 = 0x86;
const STATUS_INSUFFICIENT_SPACE: u8 = 0x89;
const STATUS_NOT_FOUND: u8 = 0x8b;
/// Advanced counters are written at most this often; pairing changes before they are
/// answered.
const COUNTER_WRITE: Duration = Duration::from_secs(1);
const BYTES: u64 = 512 * 1024;
const VERSION: u32 = 1;
/// gppFunctionality of this proxy (Table 43): GP feature, direct communication, derived and
/// pre-commissioned groupcast, lightweight unicast, GP commissioning, CT-based commissioning
/// and security levels 0b00, 0b10 and 0b11; no full unicast, bidirectional operation, Proxy
/// Table maintenance, GPD maintenance or GPD IEEE addresses.
pub const FUNCTIONALITY: u32 = (1 << 0)
    | (1 << 1)
    | (1 << 2)
    | (1 << 3)
    | (1 << 5)
    | (1 << 10)
    | (1 << 11)
    | (1 << 13)
    | (1 << 15)
    | (1 << 16);

/// A frame the proxy sends `delay` after the frame that caused it.
#[derive(Debug, PartialEq, Eq)]
pub struct Transmission {
    pub delay: Duration,
    pub destination: Destination,
    /// Proxy aliasing: the NWK source address and the sequence number, which is also the APS
    /// counter (A.3.6.3.3).
    pub alias: Option<(u16, u8)>,
    /// The NWK radius of a groupcast; `None` is the stack's default (twice nwkMaxDepth).
    pub radius: Option<u8>,
    pub content: Content,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Destination {
    Unicast(u16),
    Group(u16),
    /// Every device with its receiver on (0xFFFD).
    Broadcast,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Content {
    /// A Green Power cluster frame from the Green Power endpoint to the Green Power endpoint,
    /// without APS acknowledgement.
    Cluster(Vec<u8>),
    /// A ZDO Device_annce (transaction sequence number onwards) for a GPD alias, from and to
    /// endpoint 0 (A.3.6.3.4.2).
    DeviceAnnounce(Vec<u8>),
}

/// The alias source address derived from a SrcID (A.3.6.3.3.1); the derived groupcast GroupID
/// is the same value (A.3.6.1.4).
pub fn derived_alias(source: u32) -> u16 {
    let reserved = |a: u16| a == 0 || a >= 0xfff8;
    let low = source as u16;
    if !reserved(low) {
        return low;
    }
    let mixed = low ^ (source >> 16) as u16;
    if !reserved(mixed) {
        return mixed;
    }
    if low == 0 { 0x0007 } else { low - 0x0008 }
}
/// The GPP-GPD link byte (A.3.3.4.1, Figure 27): RSSI capped to +8..-109 dBm in 2 dB steps
/// from -110 dBm, and the Link quality from the radio's LQI.
pub fn link(lqi: u8, rssi: i8) -> u8 {
    let rssi = (i16::from(rssi).clamp(-109, 8) + 110) / 2;
    let quality = match lqi {
        200.. => 0b11,
        150..=199 => 0b10,
        100..=149 => 0b01,
        _ => 0b00,
    };
    rssi as u8 | quality << 6
}
/// Dmin for a GPDF with this RxAfterTx sub-field.
fn dmin(rx_after_tx: bool) -> Duration {
    if rx_after_tx {
        DMIN_BIDIRECTIONAL
    } else {
        DMIN_UNIDIRECTIONAL
    }
}
/// gppTunnelingDelay outside full unicast (A.3.6.3.1): Dmin and 32 ms per Link quality step
/// below excellent, so the proxy that heard the GPD best forwards first.
fn tunneling_delay(rx_after_tx: bool, link: u8) -> Duration {
    dmin(rx_after_tx) + QUALITY_STEP * u32::from(3 - (link >> 6))
}

/// One GPD the proxy forwards for. No Debug: it holds the GPD key.
#[derive(Clone, PartialEq, Eq)]
struct Entry {
    level: u8,
    key_type: u8,
    key: Option<Zeroizing<[u8; 16]>>,
    /// The last accepted security frame counter, or MAC sequence number of a sequence-capable
    /// unprotected GPD.
    counter: Option<u32>,
    sequence_capable: bool,
    fixed: bool,
    device_id: Option<u8>,
    /// Lightweight unicast sinks: IEEE and short address.
    sinks: Vec<(u64, u16)>,
    /// Pre-commissioned groups with their alias (0xFFFF: the derived alias).
    groups: Vec<(u16, u16)>,
    /// A sink takes the frames in derived groupcast.
    derived: bool,
    assigned_alias: Option<u16>,
    /// Groupcast radius; 0 is unspecified (A.3.3.5.2).
    radius: u8,
}
impl Entry {
    fn empty(&self) -> bool {
        self.sinks.is_empty() && self.groups.is_empty() && !self.derived
    }
    /// The alias of derived groupcast (and of pre-commissioned groups paired without one).
    fn alias(&self, source: u32) -> u16 {
        self.assigned_alias.unwrap_or_else(|| derived_alias(source))
    }
    /// The Proxy Table entry as it travels (A.3.4.2.2.1.1, Table 40): active and valid.
    fn encode(&self, source: u32, in_range: bool) -> Vec<u8> {
        let security = self.level >= 2;
        let options: u16 = (1 << 3)
            | (1 << 4)
            | u16::from(self.sequence_capable) << 5
            | u16::from(!self.sinks.is_empty()) << 6
            | u16::from(self.derived) << 7
            | u16::from(!self.groups.is_empty()) << 8
            | u16::from(in_range) << 10
            | u16::from(self.fixed) << 11
            | u16::from(self.assigned_alias.is_some()) << 13
            | u16::from(security) << 14;
        let mut out = options.to_le_bytes().to_vec();
        out.extend(source.to_le_bytes());
        if let Some(alias) = self.assigned_alias {
            out.extend(alias.to_le_bytes());
        }
        if security {
            out.push(self.level | self.key_type << 2);
        }
        if security || self.sequence_capable {
            out.extend(self.counter.unwrap_or(0).to_le_bytes());
        }
        if security && let Some(key) = &self.key {
            out.extend_from_slice(key.as_slice());
        }
        if !self.sinks.is_empty() {
            out.push(self.sinks.len() as u8);
            for (ieee, short) in &self.sinks {
                out.extend(ieee.to_le_bytes());
                out.extend(short.to_le_bytes());
            }
        }
        if !self.groups.is_empty() {
            out.push(self.groups.len() as u8);
            for (group, alias) in &self.groups {
                out.extend(group.to_le_bytes());
                out.extend(alias.to_le_bytes());
            }
        }
        out.push(self.radius);
        out
    }
}

/// Commissioning mode a sink put the proxy in (A.3.9.1 step 2).
#[derive(Clone, Copy)]
struct Commissioning {
    /// The sink that sent GP Proxy Commissioning Mode; only it ends the mode early.
    originator: u16,
    until: Instant,
    unicast: bool,
    exit_on_pairing: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    version: u32,
    proxies: Vec<StoredEntry>,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct StoredEntry {
    source: u32,
    level: u8,
    key_type: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    counter: Option<u32>,
    sequence_capable: bool,
    fixed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    device_id: Option<u8>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    sinks: Vec<(String, u16)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    groups: Vec<(u16, u16)>,
    derived: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    assigned_alias: Option<u16>,
    radius: u8,
}
fn ieee_value(text: &str) -> Result<u64> {
    ensure!(
        text.len() == 18 && text.starts_with("0x"),
        "invalid IEEE address"
    );
    Ok(u64::from_str_radix(&text[2..], 16)?)
}
fn encode(entries: &BTreeMap<u32, Entry>) -> Result<Zeroizing<Vec<u8>>> {
    let stored = Stored {
        version: VERSION,
        proxies: entries
            .iter()
            .map(|(source, e)| StoredEntry {
                source: *source,
                level: e.level,
                key_type: e.key_type,
                key: e.key.as_ref().map(|k| hex::encode(k.as_slice())),
                counter: e.counter,
                sequence_capable: e.sequence_capable,
                fixed: e.fixed,
                device_id: e.device_id,
                sinks: e
                    .sinks
                    .iter()
                    .map(|(i, s)| (format!("0x{i:016x}"), *s))
                    .collect(),
                groups: e.groups.clone(),
                derived: e.derived,
                assigned_alias: e.assigned_alias,
                radius: e.radius,
            })
            .collect(),
    };
    let bytes = Zeroizing::new(serde_json::to_vec(&stored)?);
    for key in stored.proxies.into_iter().filter_map(|d| d.key) {
        drop(Zeroizing::new(key));
    }
    Ok(bytes)
}
fn decode(bytes: &[u8]) -> Result<BTreeMap<u32, Entry>> {
    let stored: Stored =
        serde_json::from_slice(bytes).context("Green Power proxy table is not valid")?;
    ensure!(
        stored.version == VERSION,
        "unsupported Green Power proxy table version"
    );
    ensure!(
        stored.proxies.len() <= MAX_ENTRIES,
        "Green Power proxy table exceeds its bound"
    );
    let mut entries = BTreeMap::new();
    for d in stored.proxies {
        let key = match d.key {
            Some(text) => {
                let text = Zeroizing::new(text);
                let bytes = Zeroizing::new(hex::decode(text.as_bytes())?);
                Some(Zeroizing::new(
                    <[u8; 16]>::try_from(bytes.as_slice()).context("invalid Green Power key")?,
                ))
            }
            None => None,
        };
        let sinks = d
            .sinks
            .iter()
            .map(|(i, s)| Ok((ieee_value(i)?, *s)))
            .collect::<Result<Vec<_>>>()?;
        let entry = Entry {
            level: d.level,
            key_type: d.key_type,
            key,
            counter: d.counter,
            sequence_capable: d.sequence_capable,
            fixed: d.fixed,
            device_id: d.device_id,
            sinks,
            groups: d.groups,
            derived: d.derived,
            assigned_alias: d.assigned_alias,
            radius: d.radius,
        };
        ensure!(
            (crate::green_power::valid_source(d.source) || d.source == u32::MAX)
                && matches!(entry.level, 0 | 2 | 3)
                && entry.key_type <= 7
                && (entry.level == 0) == entry.key.is_none()
                && entry.sinks.len() <= MAX_SINKS
                && entry.groups.len() <= MAX_GROUPS
                && !entry.empty()
                && !entries.contains_key(&d.source),
            "invalid Green Power proxy table entry"
        );
        entries.insert(d.source, entry);
    }
    Ok(entries)
}
fn read(path: &Path) -> Result<BTreeMap<u32, Entry>> {
    let file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(e) => return Err(e.into()),
    };
    ensure!(
        file.metadata()?.len() <= BYTES,
        "Green Power proxy table exceeds 512 KiB"
    );
    let mut bytes = Zeroizing::new(Vec::new());
    std::io::Read::read_to_end(&mut std::io::Read::take(file, BYTES), &mut bytes)?;
    decode(&bytes)
}

struct State {
    entries: BTreeMap<u32, Entry>,
    commissioning: Option<Commissioning>,
    /// GPDs heard directly since the start (the InRange flag), at most one per entry.
    in_range: Vec<u32>,
    /// Frames forwarded recently (source, command, counter, time): duplicates are dropped.
    recent: VecDeque<(u32, u8, u32, Instant)>,
    pending: bool,
}
pub struct Proxy {
    network: Uuid,
    path: Option<PathBuf>,
    sequence: AtomicU8,
    state: Mutex<State>,
    /// Held from a table change until its write ended, and for each counter write, so a failed
    /// write can be undone without undoing anything another write made durable.
    writes: tokio::sync::Mutex<()>,
}
/// What a Green Power cluster frame from a sink asks of the proxy.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Answer {
    pub transmissions: Vec<Transmission>,
    /// The table changed: write it before the answer goes out.
    pub changed: bool,
}

impl Proxy {
    /// Load a network's proxy table. An unreadable table is left untouched and the proxy runs
    /// without saving, as the sink does.
    pub async fn open(network: Uuid) -> Arc<Self> {
        let mut path = super::green_power::proxy_path(network);
        let entries = match path.clone() {
            Some(p) => match tokio::task::spawn_blocking(move || read(&p))
                .await
                .map_err(anyhow::Error::from)
                .and_then(|read| read)
            {
                Ok(entries) => entries,
                Err(error) => {
                    tracing::warn!(error=%format!("{error:#}"), %network,
                        "Green Power proxy table unreadable; pairings will not be saved");
                    path = None;
                    BTreeMap::new()
                }
            },
            None => BTreeMap::new(),
        };
        Arc::new(Self::new(network, path, entries))
    }
    fn new(network: Uuid, path: Option<PathBuf>, entries: BTreeMap<u32, Entry>) -> Self {
        Self {
            network,
            path,
            sequence: AtomicU8::new(rand::random()),
            state: Mutex::new(State {
                entries,
                commissioning: None,
                in_range: vec![],
                recent: VecDeque::new(),
                pending: false,
            }),
            writes: tokio::sync::Mutex::new(()),
        }
    }
    /// A proxy whose table is never saved.
    #[cfg(test)]
    pub fn volatile() -> Arc<Self> {
        Arc::new(Self::new(Uuid::nil(), None, BTreeMap::new()))
    }
    /// Write the table now.
    async fn save(&self) -> Result<()> {
        let Some(path) = self.path.clone() else {
            return Ok(());
        };
        let bytes = encode(&self.state.lock().unwrap().entries)?;
        tokio::task::spawn_blocking(move || super::green_power::write(&path, &bytes)).await?
    }
    /// Write a changed table; when the write fails, put back the entries it held before the
    /// change, so the table in memory never differs from the one a restart reads.
    async fn save_or_restore(&self, before: BTreeMap<u32, Entry>) -> Result<()> {
        if let Err(error) = self.save().await {
            self.state.lock().unwrap().entries = before;
            return Err(error);
        }
        Ok(())
    }
    /// Handle a Green Power cluster frame for the proxy (`Proxy::command`): a table change is
    /// written before it takes effect, and the frames that answer it are returned only then.
    /// An error means the change was not applied and nothing is to be sent; the sink can pair
    /// again.
    pub async fn command_saved(
        &self,
        zcl: &[u8],
        from: u16,
        unicast: bool,
    ) -> Result<Vec<Transmission>> {
        let _write = self.writes.lock().await;
        // At most MAX_ENTRIES entries: the copy is bounded.
        let before = self.state.lock().unwrap().entries.clone();
        let answer = self.command(zcl, from, unicast);
        if answer.changed {
            self.save_or_restore(before).await?;
        }
        Ok(answer.transmissions)
    }
    /// Handle a device announcement (`Proxy::announced`) the same way: a sink's new address is
    /// written before it takes effect; an error means the announcement changed nothing and
    /// nothing is to be sent.
    pub async fn announced_saved(&self, ieee: u64, short: u16) -> Result<Vec<Transmission>> {
        let _write = self.writes.lock().await;
        let before = self.state.lock().unwrap().entries.clone();
        let (transmissions, changed) = self.announced(ieee, short);
        if changed {
            self.save_or_restore(before).await?;
        }
        Ok(transmissions)
    }
    /// Write advanced counters soon, coalescing frames that arrive meanwhile.
    fn save_later(self: &Arc<Self>) {
        if self.path.is_none() || std::mem::replace(&mut self.state.lock().unwrap().pending, true) {
            return;
        }
        let proxy = self.clone();
        crate::logging::spawn(async move {
            tokio::time::sleep(COUNTER_WRITE).await;
            let _write = proxy.writes.lock().await;
            proxy.state.lock().unwrap().pending = false;
            if let Err(error) = proxy.save().await {
                tracing::warn!(error=%format!("{error:#}"), network=%proxy.network,
                    "Green Power proxy counters not written");
            }
        });
    }
    fn zcl(&self, command: u8, payload: Vec<u8>) -> Vec<u8> {
        // Cluster-specific, client to server, default response disabled.
        let mut out = vec![0x11, self.sequence.fetch_add(1, Ordering::Relaxed), command];
        out.extend(payload);
        out
    }
    fn commissioning(state: &mut State) -> Option<Commissioning> {
        match state.commissioning {
            Some(c) if Instant::now() < c.until => Some(c),
            Some(_) => {
                state.commissioning = None;
                None
            }
            None => None,
        }
    }
    /// Whether this frame repeats one forwarded within gpDuplicateTimeout; records it if not.
    fn duplicate(state: &mut State, source: u32, command: u8, counter: u32) -> bool {
        let now = Instant::now();
        while state
            .recent
            .front()
            .is_some_and(|r| now.duration_since(r.3) >= DUPLICATE_TIMEOUT)
        {
            state.recent.pop_front();
        }
        if state
            .recent
            .iter()
            .any(|r| (r.0, r.1, r.2) == (source, command, counter))
        {
            return true;
        }
        if state.recent.len() >= RECENT {
            state.recent.pop_front();
        }
        state.recent.push_back((source, command, counter, now));
        false
    }

    /// A GPDF the coordinator's radio heard (`sequence`: its MAC sequence number; `rssi` in
    /// dBm): the notifications that forward it, if any (A.3.5.2.3).
    pub fn heard(
        self: &Arc<Self>,
        frame: &Frame,
        sequence: u8,
        lqi: u8,
        rssi: Option<i8>,
    ) -> Vec<Transmission> {
        // Without a measured signal strength the GPP-GPD link cannot be reported.
        let Some(rssi) = rssi else {
            tracing::debug!(
                source = frame.source,
                "Green Power frame without a signal strength not forwarded"
            );
            return vec![];
        };
        let link = link(lqi, rssi);
        let mut state = self.state.lock().unwrap();
        if state.entries.contains_key(&frame.source) && !state.in_range.contains(&frame.source) {
            if state.in_range.len() >= MAX_ENTRIES {
                state.in_range.remove(0);
            }
            state.in_range.push(frame.source);
        }
        let commissioning = Self::commissioning(&mut state);
        drop(state);
        let commissioning_command = matches!(frame.command, COMMISSIONING | 0xe4..=0xef);
        match commissioning {
            // In commissioning mode, frames that commission go to the sink that asked.
            Some(mode)
                if frame.command == CHANNEL_REQUEST
                    || frame.command == SUCCESS
                    || commissioning_command
                    || (frame.auto_commissioning && frame.command < COMMISSIONING) =>
            {
                self.commissioning_notification(frame, sequence, link, mode)
                    .into_iter()
                    .collect()
            }
            // In operation a GPD without SrcID, a Channel Request, a Success and the other
            // commissioning commands are dropped; Commissioning and Decommissioning are
            // forwarded only when correctly protected (A.3.5.2.3).
            _ if frame.source == 0
                || matches!(frame.command, SUCCESS | CHANNEL_REQUEST | 0xe4..=0xef) =>
            {
                vec![]
            }
            _ => self.forward(frame, sequence, link),
        }
    }
    /// Forward a data, Commissioning or Decommissioning frame of a paired GPD: security level
    /// and key type as paired, fresh and authentic; then one GP Notification for each
    /// lightweight sink and group.
    fn forward(self: &Arc<Self>, frame: &Frame, sequence: u8, link: u8) -> Vec<Transmission> {
        let mut state = self.state.lock().unwrap();
        let Some(entry) = state
            .entries
            .get(&frame.source)
            .or_else(|| state.entries.get(&u32::MAX))
            .cloned()
        else {
            return vec![];
        };
        let Origin::Direct {
            mic,
            key_bit: heard_bit,
        } = frame.origin
        else {
            return vec![];
        };
        let key_bit = matches!(entry.key_type, 4 | 7);
        if frame.level != entry.level || heard_bit.is_some_and(|b| b != key_bit) {
            return vec![];
        }
        let (command, payload) = if frame.level == 0 {
            if matches!(frame.command, COMMISSIONING | DECOMMISSIONING) {
                // Only a correctly protected (de)commissioning command is forwarded.
                return vec![];
            }
            (frame.command, frame.payload.clone())
        } else {
            // Rollover is not supported (A.3.6.1.3).
            if entry.counter.is_some_and(|c| frame.counter <= c) {
                return vec![];
            }
            let Some(clear) = entry
                .key
                .as_ref()
                .and_then(|key| super::green_power::open(key, frame, mic, key_bit))
            else {
                return vec![];
            };
            clear
        };
        if Self::duplicate(&mut state, frame.source, command, frame.counter) {
            return vec![];
        }
        let advanced = frame.level >= 2 || entry.sequence_capable;
        if advanced && let Some(e) = state.entries.get_mut(&frame.source) {
            e.counter = Some(frame.counter);
        }
        drop(state);
        if advanced {
            self.save_later();
        }
        // A forwarded (de)commissioning command never asks the sink for a reply.
        let rx_after_tx = frame.rx_after_tx && !matches!(command, COMMISSIONING | DECOMMISSIONING);
        let notification = |also: u16| -> Vec<u8> {
            let options: u16 = also
                | u16::from(frame.level) << 6
                | u16::from(entry.key_type) << 8
                | u16::from(rx_after_tx) << 11
                // No gpTxQueue: no bidirectional capability, the queue always full.
                | 1 << 12
                | 1 << 14;
            let mut p = options.to_le_bytes().to_vec();
            p.extend(frame.source.to_le_bytes());
            p.extend(frame.counter.to_le_bytes());
            p.push(command);
            p.push(payload.len() as u8);
            p.extend(&payload);
            // ProxyInfo: this proxy's short address and the GPP-GPD link.
            p.extend(0u16.to_le_bytes());
            p.push(link);
            self.zcl(NOTIFICATION, p)
        };
        let unicast = u16::from(!entry.sinks.is_empty()) << 3;
        let derived = u16::from(entry.derived) << 4;
        let commissioned = u16::from(!entry.groups.is_empty()) << 5;
        let radius = (entry.radius != 0).then_some(entry.radius);
        // Groupcast with alias after Dmin_u, or after gppTunnelingDelay when the GPD waits.
        let groupcast_delay = if rx_after_tx {
            tunneling_delay(true, link)
        } else {
            DMIN_UNIDIRECTIONAL
        };
        let mut out = vec![];
        for (_, short) in &entry.sinks {
            out.push(Transmission {
                delay: dmin(rx_after_tx),
                destination: Destination::Unicast(*short),
                alias: None,
                radius: None,
                content: Content::Cluster(notification(derived | commissioned)),
            });
        }
        if entry.derived {
            out.push(Transmission {
                delay: groupcast_delay,
                destination: Destination::Group(derived_alias(frame.source)),
                alias: Some((entry.alias(frame.source), sequence)),
                radius,
                content: Content::Cluster(notification(unicast | commissioned)),
            });
        }
        for (group, alias) in &entry.groups {
            let alias = if *alias == 0xffff {
                entry.alias(frame.source)
            } else {
                *alias
            };
            out.push(Transmission {
                delay: groupcast_delay,
                destination: Destination::Group(*group),
                alias: Some((alias, sequence.wrapping_sub(9))),
                radius,
                content: Content::Cluster(notification(unicast | derived)),
            });
        }
        out
    }
    /// A commissioning frame while a sink holds the proxy in commissioning mode: a GP
    /// Commissioning Notification in unicast to that sink, or broadcast with the derived alias
    /// (A.3.9.1 steps 6b, 12 and 17). A protected frame the proxy cannot check goes with its
    /// MIC and SecurityProcessingFailed set.
    fn commissioning_notification(
        &self,
        frame: &Frame,
        sequence: u8,
        link: u8,
        mode: Commissioning,
    ) -> Option<Transmission> {
        // A commissioning command from no GPD (other than a Channel Request), a Commissioning
        // command marked for auto-commissioning and a data frame asking for a reply while
        // auto-commissioning are dropped (step 12a).
        if frame.command != CHANNEL_REQUEST
            && (frame.source == 0
                || (frame.command == COMMISSIONING && frame.auto_commissioning)
                || (frame.auto_commissioning && frame.rx_after_tx))
        {
            return None;
        }
        let Origin::Direct { mic, key_bit } = frame.origin else {
            return None;
        };
        let key_bit = key_bit.unwrap_or(false);
        let entry = self
            .state
            .lock()
            .unwrap()
            .entries
            .get(&frame.source)
            .cloned();
        let (command, payload, failed) = if frame.level == 0 {
            (frame.command, frame.payload.clone(), false)
        } else {
            let opened = entry
                .as_ref()
                .filter(|e| e.level == frame.level && matches!(e.key_type, 4 | 7) == key_bit)
                .and_then(|e| e.key.as_ref())
                .and_then(|key| super::green_power::open(key, frame, mic, key_bit));
            match opened {
                Some((command, payload)) => (command, payload, false),
                None => (frame.command, frame.payload.clone(), true),
            }
        };
        let key_type = match &entry {
            Some(e) if frame.level != 0 && !failed => e.key_type,
            _ if key_bit => 0b100,
            _ => 0b000,
        };
        // A Channel Request is forwarded with RxAfterTx set (step 6b).
        let rx_after_tx = frame.rx_after_tx || frame.command == CHANNEL_REQUEST;
        let options: u16 = u16::from(rx_after_tx) << 3
            | u16::from(frame.level) << 4
            | u16::from(key_type) << 6
            | u16::from(failed) << 9
            | 1 << 11;
        let mut p = options.to_le_bytes().to_vec();
        p.extend(frame.source.to_le_bytes());
        p.extend(frame.counter.to_le_bytes());
        p.push(command);
        // A Success command travels with an unspecified payload (step 17c).
        if command == SUCCESS {
            p.push(0xff);
        } else {
            p.push(payload.len() as u8);
            p.extend(&payload);
        }
        p.extend(0u16.to_le_bytes());
        p.push(link);
        if failed {
            p.extend(mic.to_le_bytes());
        }
        let content = Content::Cluster(self.zcl(COMMISSIONING_NOTIFICATION, p));
        Some(if mode.unicast {
            // Unicast to the originator without alias, after Dmin (steps 6b, 12e).
            Transmission {
                delay: dmin(rx_after_tx),
                destination: Destination::Unicast(mode.originator),
                alias: None,
                radius: None,
                content,
            }
        } else {
            // Broadcast with the derived alias (even where an alias was assigned), after
            // gppTunnelingDelay for a GPD that waits for an answer, otherwise after Dmin_u.
            Transmission {
                delay: if rx_after_tx {
                    tunneling_delay(true, link)
                } else {
                    DMIN_UNIDIRECTIONAL
                },
                destination: Destination::Broadcast,
                alias: Some((derived_alias(frame.source), sequence.wrapping_sub(12))),
                radius: None,
                content,
            }
        })
    }

    /// A Green Power cluster frame for the proxy (server to client, or a read of its client
    /// attributes) from `from`, `unicast` when addressed to the coordinator alone.
    fn command(&self, zcl: &[u8], from: u16, unicast: bool) -> Answer {
        let Ok(packet) = super::zcl::parse(zcl) else {
            return Answer::default();
        };
        if packet.manufacturer.is_some() || !packet.server_to_client {
            return Answer::default();
        }
        if packet.frame_type == 0 {
            // A read of the proxy's (client) attributes, asked of this proxy alone.
            return if packet.command == 0x00 && unicast {
                Answer {
                    transmissions: vec![self.attributes(&packet.payload, packet.sequence, from)],
                    changed: false,
                }
            } else {
                Answer::default()
            };
        }
        match packet.command {
            PAIRING => {
                let (status, changed) = self.pairing(&packet.payload);
                let transmissions = match status {
                    // A refusal is answered only to a unicast pairing (A.3.5.2.3).
                    Some(status) if unicast => vec![Transmission {
                        delay: Duration::ZERO,
                        destination: Destination::Unicast(from),
                        alias: None,
                        radius: None,
                        content: Content::Cluster(vec![
                            0x10,
                            packet.sequence,
                            0x0b,
                            PAIRING,
                            status,
                        ]),
                    }],
                    _ => vec![],
                };
                Answer {
                    transmissions,
                    changed,
                }
            }
            PROXY_COMMISSIONING_MODE => {
                self.commissioning_mode(&packet.payload, from);
                Answer::default()
            }
            RESPONSE => {
                // No gpTxQueue: the coordinator never delivers a GPDF as TempMaster.
                if packet.payload.get(1..3) == Some(&[0, 0][..]) {
                    tracing::debug!(
                        "GP Response naming the coordinator dropped: no bidirectional proxy"
                    );
                }
                Answer::default()
            }
            PROXY_TABLE_REQUEST => Answer {
                transmissions: self
                    .table_response(&packet.payload, unicast)
                    .map(|zcl| Transmission {
                        delay: Duration::ZERO,
                        destination: Destination::Unicast(from),
                        alias: None,
                        radius: None,
                        content: Content::Cluster(zcl),
                    })
                    .into_iter()
                    .collect(),
                changed: false,
            },
            _ => Answer::default(),
        }
    }
    /// GP Pairing (A.3.3.5.2) with the rules of A.3.5.2.3: the status of a Default Response
    /// for a refusal, and whether the table changed.
    fn pairing(&self, payload: &[u8]) -> (Option<u8>, bool) {
        let mut p = payload;
        let Some(options) = take(&mut p, 3).map(|o| u32::from_le_bytes([o[0], o[1], o[2], 0]))
        else {
            return (None, false);
        };
        let add = options & 1 << 3 != 0;
        let remove_gpd = options & 1 << 4 != 0;
        let mode = (options >> 5) & 0b11;
        // Only SrcID GPDs (ApplicationID 0b000); AddSink with RemoveGPD is dropped.
        if options & 0b111 != 0 || (add && remove_gpd) {
            return (None, false);
        }
        let Some(source) = take(&mut p, 4).map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
        else {
            return (None, false);
        };
        if source == 0 || (source > 0xffff_fff8 && source != u32::MAX) {
            return (None, false);
        }
        let mut state = self.state.lock().unwrap();
        if remove_gpd {
            let changed = state.entries.remove(&source).is_some();
            Self::paired(&mut state);
            return (None, changed);
        }
        // Addressing fields by communication mode (Table 38).
        let sink = if matches!(mode, LIGHTWEIGHT_UNICAST | FULL_UNICAST) {
            match (take(&mut p, 8), take(&mut p, 2)) {
                (Some(i), Some(s)) => Some((
                    u64::from_le_bytes(i.try_into().unwrap()),
                    u16::from_le_bytes([s[0], s[1]]),
                )),
                _ => return (None, false),
            }
        } else {
            None
        };
        let group = if matches!(mode, DERIVED_GROUPCAST | COMMISSIONED_GROUPCAST) {
            match take(&mut p, 2) {
                Some(g) => Some(u16::from_le_bytes([g[0], g[1]])),
                None => return (None, false),
            }
        } else {
            None
        };
        if !add {
            // Remove one sink or group; an entry left without any goes.
            let changed = match state.entries.get_mut(&source) {
                Some(entry) => {
                    let before = entry.clone();
                    match mode {
                        LIGHTWEIGHT_UNICAST => entry
                            .sinks
                            .retain(|(ieee, _)| Some(*ieee) != sink.map(|s| s.0)),
                        DERIVED_GROUPCAST => entry.derived = false,
                        COMMISSIONED_GROUPCAST => entry.groups.retain(|(g, _)| Some(*g) != group),
                        _ => {}
                    }
                    let changed = *entry != before;
                    if entry.empty() {
                        state.entries.remove(&source);
                    }
                    changed
                }
                None => false,
            };
            Self::paired(&mut state);
            return (None, changed);
        }
        Self::paired(&mut state);
        if mode == FULL_UNICAST {
            return (Some(STATUS_INVALID_FIELD), false);
        }
        let level = ((options >> 9) & 0b11) as u8;
        let key_type = ((options >> 11) & 0b111) as u8;
        // Security level 0b01 is reserved: no entry is created or updated.
        if level == 1 {
            return (None, false);
        }
        let Some(device_id) = take(&mut p, 1).map(|d| d[0]) else {
            return (None, false);
        };
        let Some(counter) = optional(&mut p, options & 1 << 14 != 0, 4) else {
            return (None, false);
        };
        let Some(key) = optional(&mut p, options & 1 << 15 != 0, 16) else {
            return (None, false);
        };
        let Some(alias) = optional(&mut p, options & 1 << 16 != 0, 2) else {
            return (None, false);
        };
        let Some(radius) = optional(&mut p, options & 1 << 17 != 0, 1) else {
            return (None, false);
        };
        let counter = counter.map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]));
        let key = key.map(|k| Zeroizing::new(<[u8; 16]>::try_from(k).unwrap()));
        let alias = alias.map(|a| u16::from_le_bytes([a[0], a[1]]));
        let radius = radius.map(|r| r[0]);
        let existing = state.entries.get(&source).cloned();
        // A protected GPD needs its key: the proxy checks every frame before forwarding.
        let known_key = key.or_else(|| existing.as_ref().and_then(|e| e.key.clone()));
        if level >= 2 && known_key.is_none() {
            tracing::debug!(source, "Green Power pairing without the GPD key not stored");
            return (None, false);
        }
        if existing.is_none() && state.entries.len() >= MAX_ENTRIES {
            return (Some(STATUS_INSUFFICIENT_SPACE), false);
        }
        let mut entry = existing.clone().unwrap_or(Entry {
            level,
            key_type,
            key: None,
            counter: None,
            sequence_capable: false,
            fixed: false,
            device_id: None,
            sinks: vec![],
            groups: vec![],
            derived: false,
            assigned_alias: None,
            radius: 0,
        });
        entry.level = level;
        entry.key_type = if level == 0 { 0 } else { key_type };
        entry.key = if level == 0 { None } else { known_key };
        if counter.is_some() {
            entry.counter = counter;
        }
        entry.sequence_capable = options & 1 << 8 != 0;
        entry.fixed = options & 1 << 7 != 0;
        entry.device_id = Some(device_id);
        match (mode, sink, group) {
            (LIGHTWEIGHT_UNICAST, Some((ieee, short)), _) => {
                match entry.sinks.iter().position(|(i, _)| *i == ieee) {
                    Some(at) => entry.sinks[at].1 = short,
                    None if entry.sinks.len() < MAX_SINKS => entry.sinks.push((ieee, short)),
                    None => return (Some(STATUS_INSUFFICIENT_SPACE), false),
                }
            }
            (DERIVED_GROUPCAST, _, _) => {
                entry.derived = true;
                if alias.is_some() {
                    entry.assigned_alias = alias;
                }
            }
            (COMMISSIONED_GROUPCAST, _, Some(group)) => {
                let alias = alias.unwrap_or(0xffff);
                match entry.groups.iter().position(|(g, _)| *g == group) {
                    Some(at) => entry.groups[at].1 = alias,
                    None if entry.groups.len() < MAX_GROUPS => entry.groups.push((group, alias)),
                    None => return (Some(STATUS_INSUFFICIENT_SPACE), false),
                }
            }
            _ => return (None, false),
        }
        // The larger radius any sink asked for (0 is unspecified).
        if let Some(radius) = radius {
            entry.radius = entry.radius.max(radius);
        }
        let changed = existing.as_ref() != Some(&entry);
        state.entries.insert(source, entry);
        (None, changed)
    }
    /// Any GP Pairing ends a commissioning mode that exits on the first pairing success
    /// (A.3.5.2.3).
    fn paired(state: &mut State) {
        if state.commissioning.is_some_and(|c| c.exit_on_pairing) {
            state.commissioning = None;
        }
    }
    /// GP Proxy Commissioning Mode (A.3.3.5.3): enter for the window (or
    /// gppCommissioningWindow) with the sink's exit and notification modes, or leave; while
    /// in the mode only the originator's command counts (A.3.9.1 step 2).
    fn commissioning_mode(&self, payload: &[u8], from: u16) {
        let Some(&options) = payload.first() else {
            return;
        };
        let mut state = self.state.lock().unwrap();
        if Self::commissioning(&mut state).is_some_and(|c| c.originator != from) {
            return;
        }
        if options & 1 == 0 {
            state.commissioning = None;
            return;
        }
        let window = if options & 0b10 != 0 {
            match payload.get(1..3) {
                Some(w) => Duration::from_secs(u16::from_le_bytes([w[0], w[1]]).into()),
                None => return,
            }
        } else {
            COMMISSIONING_WINDOW
        };
        state.commissioning = Some(Commissioning {
            originator: from,
            until: Instant::now() + window,
            unicast: options & 1 << 5 != 0,
            exit_on_pairing: options & 1 << 2 != 0,
        });
    }
    /// The entries from `start` that fit `room` bytes, and how many entries there are.
    fn entries(&self, start: usize, room: usize) -> (usize, Vec<Vec<u8>>) {
        let state = self.state.lock().unwrap();
        let mut out = vec![];
        let mut used = 0;
        for (source, entry) in state.entries.iter().skip(start) {
            let encoded = entry.encode(*source, state.in_range.contains(source));
            if used + encoded.len() > room {
                break;
            }
            used += encoded.len();
            out.push(encoded);
        }
        (state.entries.len(), out)
    }
    /// GP Proxy Table Response (A.3.3.4.4) to a request by GPD ID or by index; nothing for an
    /// unknown GPD asked in broadcast.
    fn table_response(&self, payload: &[u8], unicast: bool) -> Option<Vec<u8>> {
        let (&options, rest) = payload.split_first()?;
        if options & 0b111 != 0 {
            return None;
        }
        let out = match (options >> 3) & 0b11 {
            0b00 => {
                let source = u32::from_le_bytes(rest.get(..4)?.try_into().ok()?);
                let state = self.state.lock().unwrap();
                let total = state.entries.len() as u8;
                match state.entries.get(&source) {
                    Some(entry) => {
                        let mut out = vec![STATUS_SUCCESS, total, 0xff, 1];
                        out.extend(entry.encode(source, state.in_range.contains(&source)));
                        out
                    }
                    None if unicast => vec![STATUS_NOT_FOUND, total, 0xff, 0],
                    None => return None,
                }
            }
            0b01 => {
                let index = *rest.first()?;
                let (total, entries) = self.entries(usize::from(index), TABLE_ROOM);
                if usize::from(index) >= total {
                    vec![STATUS_NOT_FOUND, total as u8, index, 0]
                } else {
                    let mut out = vec![STATUS_SUCCESS, total as u8, index, entries.len() as u8];
                    out.extend(entries.concat());
                    out
                }
            }
            _ => return None,
        };
        Some(self.zcl(PROXY_TABLE_RESPONSE, out))
    }
    /// Read Attributes Response for the proxy attributes (A.3.4.2): gppMaxProxyTableEntries,
    /// the Proxy Table (only when every entry fits one frame), gppFunctionality and
    /// gppActiveFunctionality.
    fn attributes(&self, payload: &[u8], sequence: u8, from: u16) -> Transmission {
        // General command, client to server, default response disabled.
        let mut out = vec![0x10, sequence, 0x01];
        for id in payload
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
        {
            out.extend(id.to_le_bytes());
            match id {
                0x0010 => out.extend([STATUS_SUCCESS, 0x20, MAX_ENTRIES as u8]),
                0x0011 => {
                    let (total, entries) = self.entries(0, TABLE_ROOM);
                    if entries.len() == total {
                        let table = entries.concat();
                        out.extend([STATUS_SUCCESS, 0x43]);
                        out.extend((table.len() as u16).to_le_bytes());
                        out.extend(table);
                    } else {
                        out.push(STATUS_INSUFFICIENT_SPACE);
                    }
                }
                0x0016 => {
                    out.extend([STATUS_SUCCESS, 0x1a]);
                    out.extend(&FUNCTIONALITY.to_le_bytes()[..3]);
                }
                // Every gppActiveFunctionality bit is set in this specification (Table 29).
                0x0017 => out.extend([STATUS_SUCCESS, 0x1a, 0xff, 0xff, 0xff]),
                _ => out.push(STATUS_UNSUPPORTED_ATTRIBUTE),
            }
        }
        Transmission {
            delay: Duration::ZERO,
            destination: Destination::Unicast(from),
            alias: None,
            radius: None,
            content: Content::Cluster(out),
        }
    }
    /// A device announced itself (A.3.5.2.3): a lightweight sink's new address is taken over
    /// (the returned flag: write the table), and a device whose address is an alias the proxy
    /// uses is told so with a Device_annce on behalf of the GPD (A.3.6.3.4.2), after a random
    /// delay between Dmin and Dmax.
    fn announced(&self, ieee: u64, short: u16) -> (Vec<Transmission>, bool) {
        if ieee == u64::MAX {
            return (vec![], false);
        }
        let mut state = self.state.lock().unwrap();
        let mut changed = false;
        for entry in state.entries.values_mut() {
            for sink in entry.sinks.iter_mut().filter(|(i, _)| *i == ieee) {
                changed |= sink.1 != short;
                sink.1 = short;
            }
        }
        let conflict = state.entries.iter().any(|(source, entry)| {
            let alias = entry.alias(*source);
            (entry.derived && alias == short)
                || entry
                    .groups
                    .iter()
                    .any(|(_, a)| (if *a == 0xffff { alias } else { *a }) == short)
        });
        let transmissions = if conflict {
            // Transaction sequence number, NWKAddr, an invalid IEEE address and a capability
            // of an end device that is not receiving when idle (Figure 88).
            let mut announcement = vec![0];
            announcement.extend(short.to_le_bytes());
            announcement.extend(u64::MAX.to_le_bytes());
            announcement.push(0x00);
            vec![Transmission {
                delay: DMIN_UNIDIRECTIONAL
                    + Duration::from_millis(rand::random_range(0..DMAX_MS - 5)),
                destination: Destination::Broadcast,
                alias: Some((short, 0)),
                radius: None,
                content: Content::DeviceAnnounce(announcement),
            }]
        } else {
            vec![]
        };
        (transmissions, changed)
    }
}
fn take<'a>(data: &mut &'a [u8], n: usize) -> Option<&'a [u8]> {
    let (head, tail) = (data.get(..n)?, data.get(n..)?);
    *data = tail;
    Some(head)
}
/// An optional field: `Some(None)` when absent, `None` when present but truncated.
fn optional<'a>(data: &mut &'a [u8], present: bool, n: usize) -> Option<Option<&'a [u8]>> {
    if present {
        take(data, n).map(Some)
    } else {
        Some(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::radio::Link;

    const KEY: [u8; 16] = [
        0xc0, 0xc1, 0xc2, 0xc3, 0xc4, 0xc5, 0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xcb, 0xcc, 0xcd, 0xce,
        0xcf,
    ];
    /// The SrcID of the specification's security vectors (A.1.5.4.2).
    const GPD: u32 = 0x8765_4321;
    const SINK: u64 = 0x0017_8801_0203_0405;
    const OTHER_SINK: u64 = 0x0017_8801_0203_0406;

    fn volatile() -> Arc<Proxy> {
        Proxy::volatile()
    }
    fn heard(level: u8, counter: u32, command: u8, mic: u32) -> Frame {
        Frame {
            source: GPD,
            level,
            key_type: 0,
            counter,
            command,
            payload: vec![],
            auto_commissioning: false,
            rx_after_tx: false,
            origin: Origin::Direct {
                mic,
                key_bit: Some(false),
            },
            link: Link::default(),
        }
    }
    /// A GP Pairing command from a sink: options, SrcID, then the given fields.
    fn pairing(options: u32, source: u32, fields: &[u8]) -> Vec<u8> {
        let mut zcl = vec![0x19, 0x42, PAIRING];
        zcl.extend(&options.to_le_bytes()[..3]);
        zcl.extend(source.to_le_bytes());
        zcl.extend(fields);
        zcl
    }
    /// Pair GPD at level 2 with a GPD group key (0b011) in lightweight unicast to `sink`.
    fn pair_unicast(sink: u64, short: u16) -> Vec<u8> {
        let options = (1 << 3) | (LIGHTWEIGHT_UNICAST << 5) | (2 << 9) | (3 << 11) | (1 << 14);
        let mut fields = sink.to_le_bytes().to_vec();
        fields.extend(short.to_le_bytes());
        fields.push(0x02);
        fields.extend(1u32.to_le_bytes());
        pairing(options | 1 << 15, GPD, &[fields, KEY.to_vec()].concat())
    }
    fn cluster(t: &Transmission) -> &[u8] {
        match &t.content {
            Content::Cluster(zcl) => zcl,
            Content::DeviceAnnounce(_) => panic!("not a cluster frame"),
        }
    }

    #[test]
    fn aliases_and_link_bytes_follow_the_specification() {
        assert_eq!(derived_alias(0x1234_5678), 0x5678);
        // Reserved low halves: XOR with the high half, then 0x0007 or eight below.
        assert_eq!(derived_alias(0x1234_0000), 0x1234);
        assert_eq!(derived_alias(0x0000_fff9), 0xfff1);
        assert_eq!(derived_alias(0xffff_0000), 0x0007);
        assert_eq!(derived_alias(0x1234_fffc), 0xfffc ^ 0x1234);
        assert_eq!(derived_alias(0x0007_fffc), 0xfff4);
        assert_eq!(derived_alias(0), 0x0007);
        // RSSI from -110 dBm in 2 dB steps, capped to +8..-109; Link quality in the top bits.
        assert_eq!(link(255, -50), 30 | 0b11 << 6);
        assert_eq!(link(160, 20), 59 | 0b10 << 6);
        assert_eq!(link(20, -120), 0);
        assert_eq!(
            tunneling_delay(true, link(20, -60)),
            Duration::from_millis(128)
        );
        assert_eq!(tunneling_delay(false, link(255, -60)), DMIN_UNIDIRECTIONAL);
    }

    #[test]
    fn protected_frames_of_paired_gpds_are_checked_and_forwarded_once() {
        let proxy = volatile();
        // The specification vector: level 2, counter 2, Off, MIC cf787e72 under C0..CF.
        let mic = u32::from_le_bytes([0xcf, 0x78, 0x7e, 0x72]);
        // Unpaired: nothing goes out.
        assert!(
            proxy
                .heard(&heard(2, 2, 0x20, mic), 7, 220, Some(-50))
                .is_empty()
        );
        let answer = proxy.command(&pair_unicast(SINK, 0x1234), 0x1234, false);
        assert_eq!(
            answer,
            Answer {
                transmissions: vec![],
                changed: true
            }
        );
        // The same pairing again changes nothing.
        assert!(
            !proxy
                .command(&pair_unicast(SINK, 0x1234), 0x1234, false)
                .changed
        );
        // No signal strength, a wrong MIC, another security level, or a key bit that does not
        // match the key type: not forwarded.
        assert!(
            proxy
                .heard(&heard(2, 2, 0x20, mic), 7, 220, None)
                .is_empty()
        );
        assert!(
            proxy
                .heard(&heard(2, 2, 0x20, mic ^ 1), 7, 220, Some(-50))
                .is_empty()
        );
        assert!(
            proxy
                .heard(&heard(3, 2, 0x20, mic), 7, 220, Some(-50))
                .is_empty()
        );
        let mut other_key = heard(2, 2, 0x20, mic);
        other_key.origin = Origin::Direct {
            mic,
            key_bit: Some(true),
        };
        assert!(proxy.heard(&other_key, 7, 220, Some(-50)).is_empty());
        let sent = proxy.heard(&heard(2, 2, 0x20, mic), 7, 220, Some(-50));
        assert_eq!(sent.len(), 1);
        let t = &sent[0];
        assert_eq!(
            (t.delay, t.destination, t.alias, t.radius),
            (
                DMIN_UNIDIRECTIONAL,
                Destination::Unicast(0x1234),
                None,
                None
            )
        );
        let zcl = cluster(t);
        assert_eq!((zcl[0], zcl[2]), (0x11, NOTIFICATION));
        // Level 2, key type 0b011, gpTxQueueFull, ProxyInfo; SrcID, counter, Off, no payload,
        // this proxy's address and the link byte.
        let options: u16 = (2 << 6) | (3 << 8) | (1 << 12) | (1 << 14);
        let mut payload = options.to_le_bytes().to_vec();
        payload.extend(GPD.to_le_bytes());
        payload.extend(2u32.to_le_bytes());
        payload.extend([0x20, 0, 0, 0, link(220, -50)]);
        assert_eq!(&zcl[3..], &payload[..]);
        // The counter advanced: the replay is refused, and so is the old pairing counter.
        assert!(
            proxy
                .heard(&heard(2, 2, 0x20, mic), 7, 220, Some(-50))
                .is_empty()
        );
        assert_eq!(proxy.state.lock().unwrap().entries[&GPD].counter, Some(2));
    }

    #[test]
    fn groupcast_pairings_forward_with_aliases_and_the_largest_radius() {
        let proxy = volatile();
        let source = 0x0170_00c3;
        // Derived groupcast, sequence-capable, radius 5 and then 9 from another sink.
        let derived = (1 << 3) | (DERIVED_GROUPCAST << 5) | (1 << 8) | (1 << 14) | (1 << 17);
        for radius in [5u8, 9, 3] {
            let mut fields = derived_alias(source).to_le_bytes().to_vec();
            fields.extend([0x02, 0, 0, 0, 0, radius]);
            proxy.command(&pairing(derived, source, &fields), 0x2222, false);
        }
        // A pre-commissioned group with an assigned alias.
        let commissioned = (1 << 3) | (COMMISSIONED_GROUPCAST << 5) | (1 << 16);
        let mut fields = 0x0a0bu16.to_le_bytes().to_vec();
        fields.push(0x02);
        fields.extend(0x7777u16.to_le_bytes());
        proxy.command(&pairing(commissioned, source, &fields), 0x3333, false);
        let mut frame = heard(0, 0x41, 0x22, 0);
        frame.source = source;
        let sent = proxy.heard(&frame, 0x41, 120, Some(-70));
        assert_eq!(sent.len(), 2);
        assert_eq!(
            (
                sent[0].destination,
                sent[0].alias,
                sent[0].radius,
                sent[0].delay
            ),
            (
                Destination::Group(0x00c3),
                Some((0x00c3, 0x41)),
                Some(9),
                DMIN_UNIDIRECTIONAL
            )
        );
        assert_eq!(
            (sent[1].destination, sent[1].alias),
            (Destination::Group(0x0a0b), Some((0x7777, 0x41 - 9)))
        );
        // Each notification names the other modes the GPD is paired in.
        let options = |t: &Transmission| u16::from_le_bytes([cluster(t)[3], cluster(t)[4]]);
        assert_eq!(options(&sent[0]) & 0b11_1000, 1 << 5);
        assert_eq!(options(&sent[1]) & 0b11_1000, 1 << 4);
        // The same frame within the duplicate timeout is forwarded once.
        assert!(proxy.heard(&frame, 0x41, 120, Some(-70)).is_empty());
        // Removing the derived group leaves the pre-commissioned one; removing that, the entry.
        let removal = DERIVED_GROUPCAST << 5;
        let answer = proxy.command(
            &pairing(removal, source, &derived_alias(source).to_le_bytes()),
            0x2222,
            false,
        );
        assert!(answer.changed);
        let removal = COMMISSIONED_GROUPCAST << 5;
        proxy.command(
            &pairing(removal, source, &0x0a0bu16.to_le_bytes()),
            0x3333,
            false,
        );
        assert!(proxy.state.lock().unwrap().entries.is_empty());
    }

    #[test]
    fn unsupported_or_impossible_pairings_are_refused_only_in_unicast() {
        let proxy = volatile();
        let full = (1 << 3) | (FULL_UNICAST << 5);
        let mut fields = SINK.to_le_bytes().to_vec();
        fields.extend([0x34, 0x12, 0x02]);
        let refused = proxy.command(&pairing(full, GPD, &fields), 0x1234, true);
        assert!(!refused.changed);
        assert_eq!(
            cluster(&refused.transmissions[0]),
            &[0x10, 0x42, 0x0b, PAIRING, STATUS_INVALID_FIELD]
        );
        assert!(
            proxy
                .command(&pairing(full, GPD, &fields), 0x1234, false)
                .transmissions
                .is_empty()
        );
        // A protected pairing without a key, the reserved level, SrcID 0 and AddSink with
        // RemoveGPD create nothing.
        let no_key = (1 << 3) | (LIGHTWEIGHT_UNICAST << 5) | (2 << 9) | (3 << 11);
        let reserved = (1 << 3) | (LIGHTWEIGHT_UNICAST << 5) | (1 << 9);
        let both = (1 << 3) | (1 << 4) | (LIGHTWEIGHT_UNICAST << 5);
        for (options, source) in [
            (no_key, GPD),
            (reserved, GPD),
            (both, GPD),
            (1 << 3 | LIGHTWEIGHT_UNICAST << 5, 0),
        ] {
            assert!(
                !proxy
                    .command(&pairing(options, source, &fields), 0x1234, true)
                    .changed
            );
        }
        // Two sinks per GPD at most; a third is refused for lack of space.
        assert!(
            proxy
                .command(&pair_unicast(SINK, 0x1234), 0x1234, true)
                .changed
        );
        assert!(
            proxy
                .command(&pair_unicast(OTHER_SINK, 0x1235), 0x1235, true)
                .changed
        );
        let third = proxy.command(&pair_unicast(0x0017_8801_0203_0407, 0x1236), 0x1236, true);
        assert_eq!(
            cluster(&third.transmissions[0])[4],
            STATUS_INSUFFICIENT_SPACE
        );
        // The table holds MAX_ENTRIES GPDs.
        let unprotected = (1 << 3) | (LIGHTWEIGHT_UNICAST << 5);
        for source in 1..MAX_ENTRIES as u32 {
            proxy.command(&pairing(unprotected, source, &fields), 0x1234, false);
        }
        let full_table = proxy.command(&pairing(unprotected, 0x0eee_0000, &fields), 0x1234, true);
        assert_eq!(
            cluster(&full_table.transmissions[0])[4],
            STATUS_INSUFFICIENT_SPACE
        );
        assert_eq!(proxy.state.lock().unwrap().entries.len(), MAX_ENTRIES);
        // RemoveGPD drops the GPD with all its sinks.
        assert!(
            proxy
                .command(&pairing(1 << 4, GPD, &[]), 0x1234, false)
                .changed
        );
        assert!(!proxy.state.lock().unwrap().entries.contains_key(&GPD));
    }

    #[test]
    fn commissioning_frames_reach_only_the_sink_that_opened_commissioning() {
        let proxy = volatile();
        // Enter for 30 s, exit on the first pairing, notifications in unicast.
        let enter = [
            0x19,
            1,
            PROXY_COMMISSIONING_MODE,
            0x01 | 0x02 | 0x04 | 0x20,
            30,
            0,
        ];
        proxy.command(&enter, 0x4444, false);
        // Another sink cannot end it.
        proxy.command(&[0x19, 2, PROXY_COMMISSIONING_MODE, 0x00], 0x5555, false);
        let mut commissioning = heard(0, 0x31, COMMISSIONING, 0);
        commissioning.payload = vec![0x02, 0x00];
        let sent = proxy.heard(&commissioning, 0x31, 255, Some(-40));
        assert_eq!(sent.len(), 1);
        assert_eq!(
            (sent[0].destination, sent[0].alias, sent[0].delay),
            (Destination::Unicast(0x4444), None, DMIN_UNIDIRECTIONAL)
        );
        let zcl = cluster(&sent[0]);
        assert_eq!(zcl[2], COMMISSIONING_NOTIFICATION);
        assert_eq!(u16::from_le_bytes([zcl[3], zcl[4]]), 1 << 11);
        assert_eq!(&zcl[5..9], &GPD.to_le_bytes());
        assert_eq!(&zcl[13..16], &[COMMISSIONING, 2, 0x02]);
        // A protected frame the proxy has no key for goes with its MIC, SecurityProcessing
        // Failed set.
        let sealed = heard(2, 9, COMMISSIONING, 0xdead_beef);
        let zcl = cluster(&proxy.heard(&sealed, 9, 255, Some(-40))[0]).to_vec();
        assert_eq!(u16::from_le_bytes([zcl[3], zcl[4]]) & (1 << 9), 1 << 9);
        assert_eq!(&zcl[zcl.len() - 4..], &0xdead_beefu32.to_le_bytes());
        // A Channel Request (a maintenance frame without SrcID) is forwarded with RxAfterTx.
        let mut request = heard(0, 0x50, CHANNEL_REQUEST, 0);
        request.source = 0;
        request.payload = vec![0x44];
        request.rx_after_tx = true;
        let sent = proxy.heard(&request, 0x50, 255, Some(-40));
        assert_eq!(sent[0].delay, DMIN_BIDIRECTIONAL);
        assert_eq!(
            u16::from_le_bytes([cluster(&sent[0])[3], cluster(&sent[0])[4]]) & 0x8,
            0x8
        );
        // The first pairing ends the mode: an unprotected Commissioning GPDF is no longer
        // forwarded.
        proxy.command(&pair_unicast(SINK, 0x4444), 0x4444, false);
        assert!(proxy.heard(&commissioning, 0x32, 255, Some(-40)).is_empty());
        // Broadcast notifications carry the derived alias and sequence number minus 12.
        proxy.command(&[0x19, 3, PROXY_COMMISSIONING_MODE, 0x01], 0x5555, false);
        let sent = proxy.heard(&request, 0x50, 100, Some(-80));
        assert_eq!(
            (sent[0].destination, sent[0].alias, sent[0].delay),
            (
                Destination::Broadcast,
                Some((derived_alias(0), 0x50 - 12)),
                tunneling_delay(true, link(100, -80))
            )
        );
        // In operation a Channel Request is not forwarded.
        proxy.command(&[0x19, 4, PROXY_COMMISSIONING_MODE, 0x00], 0x5555, false);
        assert!(proxy.heard(&request, 0x51, 255, Some(-40)).is_empty());
    }

    #[tokio::test]
    async fn a_change_whose_table_write_fails_is_not_applied_and_a_repeated_one_is() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("network.proxy.json");
        let proxy = Arc::new(Proxy::new(Uuid::nil(), Some(path.clone()), BTreeMap::new()));
        let answer = proxy
            .command_saved(&pair_unicast(SINK, 0x1234), 0x1234, true)
            .await;
        assert_eq!(answer.unwrap(), vec![]);
        let written = std::fs::read(&path).unwrap();
        // The next writes fail: a directory takes the place of their temporary file.
        let blocked = path.with_extension("json.tmp");
        std::fs::create_dir(&blocked).unwrap();
        let toggle = 0x0170_00c3;
        let derived = (1 << 3) | (DERIVED_GROUPCAST << 5);
        let mut fields = derived_alias(toggle).to_le_bytes().to_vec();
        fields.push(0x02);
        let pair_toggle = pairing(derived, toggle, &fields);
        assert!(
            proxy
                .command_saved(&pair_toggle, 0x2222, false)
                .await
                .is_err()
        );
        let mut press = heard(0, 0x41, 0x22, 0);
        press.source = toggle;
        assert!(proxy.heard(&press, 0x41, 220, Some(-50)).is_empty());
        assert!(!proxy.state.lock().unwrap().entries.contains_key(&toggle));
        // A sink's new address is not taken over either.
        assert!(proxy.announced_saved(SINK, 0x4321).await.is_err());
        assert_eq!(
            proxy.state.lock().unwrap().entries[&GPD].sinks,
            [(SINK, 0x1234)]
        );
        assert_eq!(std::fs::read(&path).unwrap(), written);
        // Once writes work again, the repeated pairing is applied, forwarded and written.
        std::fs::remove_dir(&blocked).unwrap();
        assert_eq!(
            proxy
                .command_saved(&pair_toggle, 0x2222, false)
                .await
                .unwrap(),
            vec![]
        );
        let sent = proxy.heard(&press, 0x42, 220, Some(-50));
        assert_eq!(sent.len(), 1);
        assert_eq!(
            sent[0].destination,
            Destination::Group(derived_alias(toggle))
        );
        // A restart reads both pairings from the file.
        let restarted = Arc::new(Proxy::new(
            Uuid::nil(),
            Some(path.clone()),
            read(&path).unwrap(),
        ));
        assert_eq!(restarted.state.lock().unwrap().entries.len(), 2);
        press.counter = 0x43;
        assert_eq!(restarted.heard(&press, 0x43, 220, Some(-50)).len(), 1);
    }

    #[test]
    fn the_table_is_reported_persisted_and_follows_announcements() {
        let proxy = volatile();
        proxy.command(&pair_unicast(SINK, 0x1234), 0x1234, false);
        let derived = (1 << 3) | (DERIVED_GROUPCAST << 5);
        let mut fields = 0x00b2u16.to_le_bytes().to_vec();
        fields.push(0x02);
        proxy.command(&pairing(derived, 0x0170_00b2, &fields), 0x2222, false);
        // By index from 0: both entries, ordered by SrcID.
        let answer = proxy.command(&[0x19, 9, PROXY_TABLE_REQUEST, 0b01 << 3, 0], 0x1234, true);
        let zcl = cluster(&answer.transmissions[0]);
        assert_eq!(
            (zcl[2], zcl[3], zcl[4], zcl[5], zcl[6]),
            (PROXY_TABLE_RESPONSE, 0, 2, 0, 2)
        );
        assert_eq!(&zcl[9..13], &0x0170_00b2u32.to_le_bytes());
        // By SrcID: unknown in unicast is NOT_FOUND, in broadcast unanswered.
        let mut by_id = vec![0x19, 10, PROXY_TABLE_REQUEST, 0];
        by_id.extend(0x0101_0101u32.to_le_bytes());
        let answer = proxy.command(&by_id, 0x1234, true);
        assert_eq!(
            &cluster(&answer.transmissions[0])[3..7],
            &[STATUS_NOT_FOUND, 2, 0xff, 0]
        );
        assert!(
            proxy
                .command(&by_id, 0x1234, false)
                .transmissions
                .is_empty()
        );
        // Attribute reads: the table bound, the functionality and an unsupported attribute.
        let read = [0x08, 11, 0x00, 0x10, 0x00, 0x16, 0x00, 0x99, 0x00];
        let answer = proxy.command(&read, 0x1234, true);
        let mut expected = vec![0x10, 11, 0x01, 0x10, 0x00, 0, 0x20, 64, 0x16, 0x00, 0, 0x1a];
        expected.extend(&FUNCTIONALITY.to_le_bytes()[..3]);
        expected.extend([0x99, 0x00, STATUS_UNSUPPORTED_ATTRIBUTE]);
        assert_eq!(cluster(&answer.transmissions[0]), &expected[..]);
        // The stored form round-trips with the key, and invalid tables are refused.
        let entries = proxy.state.lock().unwrap().entries.clone();
        let bytes = encode(&entries).unwrap();
        assert!(decode(&bytes).unwrap() == entries);
        let text = String::from_utf8(bytes.to_vec()).unwrap();
        assert!(decode(text.replace("\"version\":1", "\"version\":2").as_bytes()).is_err());
        let keyless = text.replace(&format!(",\"key\":\"{}\"", hex::encode(KEY)), "");
        assert!(decode(keyless.as_bytes()).is_err());
        // A sink that moved keeps its pairing; a device at an alias in use is told so.
        assert_eq!(proxy.announced(SINK, 0x4321), (vec![], true));
        assert_eq!(
            proxy.state.lock().unwrap().entries[&GPD].sinks,
            [(SINK, 0x4321)]
        );
        let (sent, changed) = proxy.announced(0x0011_2233_4455_6677, 0x00b2);
        assert!(!changed);
        let mut announcement = vec![0, 0xb2, 0x00];
        announcement.extend([0xff; 8]);
        announcement.push(0);
        assert_eq!(
            (sent[0].destination, sent[0].alias, &sent[0].content),
            (
                Destination::Broadcast,
                Some((0x00b2, 0)),
                &Content::DeviceAnnounce(announcement)
            )
        );
        assert!(
            sent[0].delay >= DMIN_UNIDIRECTIONAL && sent[0].delay < Duration::from_millis(DMAX_MS)
        );
        // Announcements on behalf of GPDs are not conflicts.
        assert_eq!(proxy.announced(u64::MAX, 0x00b2), (vec![], false));
    }
}
