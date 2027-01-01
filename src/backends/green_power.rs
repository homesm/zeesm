//! Green Power Basic sink for one network (GP Basic 1.1.2, CSA 14-0563-19), shared by the
//! backends that carry Green Power frames.
//!
//! The sink keeps a bounded table of commissioned GPDs (DeviceID, security level and key
//! type, key, last security frame counter) in a private owner-only file per network, opens
//! commissioning with the pairing window, and turns GPD commands into application events.
//! Proxies (routers, and coordinator firmware that has one) forward GPD frames in GP
//! (Commissioning) Notifications after checking their security; frames the coordinator's
//! own radio hands over unchecked are authenticated here with the table key. Pairings use
//! lightweight unicast: proxies send notifications to the coordinator's short address, so
//! the sink needs no group membership, alias or Device_annce.
//!
//! Wire layouts follow the specification; the commissioning flow was compared with
//! zigbee-herdsman 4320ae9 (MIT) and zigpy fb63170 (GPL, read only); no code copied.
use super::protocol::Failure;
use crate::{
    green_power::{CLUSTER, ENDPOINT},
    radio::{Event, Link},
};
use aes::Aes128;
use age::secrecy::zeroize::Zeroizing;
use anyhow::{Context, Result, bail, ensure};
use ccm::{
    Ccm,
    aead::{
        AeadInPlace, KeyInit,
        generic_array::{
            GenericArray,
            typenum::{U4, U13},
        },
    },
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, VecDeque},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU8, Ordering},
    },
    time::Duration,
};
use subtle::ConstantTimeEq;
use tokio::time::Instant;
use uuid::Uuid;

/// Green Power cluster commands, client to server (proxy to sink, A.3.3.4) ...
const NOTIFICATION: u8 = 0x00;
const PAIRING_SEARCH: u8 = 0x01;
const COMMISSIONING_NOTIFICATION: u8 = 0x04;
/// ... and server to client (sink to proxies, A.3.3.5).
const PAIRING: u8 = 0x01;
const PROXY_COMMISSIONING_MODE: u8 = 0x02;
const RESPONSE: u8 = 0x06;
/// GPD commands that manage commissioning (A.4.2.1, A.4.2.2).
const COMMISSIONING: u8 = 0xe0;
const DECOMMISSIONING: u8 = 0xe1;
const CHANNEL_REQUEST: u8 = 0xe3;
const COMMISSIONING_REPLY: u8 = 0xf0;
const CHANNEL_CONFIGURATION: u8 = 0xf3;
/// GPD data commands are below the commissioning range.
const DATA_END: u8 = 0xe0;
/// Cluster-specific, server to client, default response disabled (A.3.3.5.2: avoid replies
/// from every node).
const SERVER_TO_CLIENT: u8 = 0x19;
/// The default TC-LK protecting GPD keys exchanged over the air (A.3.3.3.3).
const LINK_KEY: [u8; 16] = *b"ZigBeeAlliance09";
/// gpDuplicateTimeout (A.3.6.1.2.1).
const DUPLICATE_TIMEOUT: Duration = Duration::from_secs(2);
/// Duplicate-filter entries kept: frames from at most this many GPDs within the timeout.
const RECENT: usize = 64;
/// Advanced frame counters are written at most this often; commissioning and removal are
/// written before they take effect.
const COUNTER_WRITE: Duration = Duration::from_secs(1);
/// Upper bound of the private table file.
const BYTES: u64 = 512 * 1024;
/// Lightweight unicast (Table 27): proxies tunnel to the sink's short address.
const LIGHTWEIGHT_UNICAST: u32 = 0b11;
/// Exit commissioning on the sink's GP Proxy Commissioning Mode exit (Figure 57).
const EXIT_ON_COMMAND: u8 = 0b10;

type Cipher = Ccm<Aes128, U4, U13>;

static DIRECTORY: OnceLock<PathBuf> = OnceLock::new();
/// Set once at startup to `<data_dir>/green-power`.
pub fn set_directory(path: PathBuf) {
    let _ = DIRECTORY.set(path);
}
pub fn path(network: Uuid) -> Option<PathBuf> {
    DIRECTORY.get().map(|d| d.join(format!("{network}.json")))
}
/// The network's Green Power proxy table (`green_power_proxy`), beside the sink table.
pub fn proxy_path(network: Uuid) -> Option<PathBuf> {
    DIRECTORY
        .get()
        .map(|d| d.join(format!("{network}.proxy.json")))
}

/// Who delivered a GPDF and what was checked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    /// The coordinator's own radio, whose firmware may not have checked security: a
    /// protected frame's MIC is checked here, over a level 3 payload as sent or as the
    /// firmware decrypted it. `key_bit` is the frame's SecurityKey sub-field where the
    /// radio reports it; otherwise the commissioned key type's.
    Direct { mic: u32, key_bit: Option<bool> },
    /// A proxy that checked security; the GPD command and payload are in the clear
    /// (A.3.5.2.3).
    Proxy { address: Option<u16> },
    /// A proxy in commissioning mode that could not check security (no key yet); the
    /// frame is as the GPD sent it.
    Unchecked {
        address: Option<u16>,
        mic: u32,
        key_bit: bool,
    },
}
/// A GPDF from a SrcID-addressed GPD.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub source: u32,
    /// Security level: 0, 2 or 3.
    pub level: u8,
    /// The key type the proxy used, or as the frame's SecurityKey bit implies.
    pub key_type: u8,
    /// The security frame counter, or the MAC sequence number at level 0.
    pub counter: u32,
    pub command: u8,
    pub payload: Vec<u8>,
    pub auto_commissioning: bool,
    pub rx_after_tx: bool,
    pub origin: Origin,
    pub link: Link,
}
impl Frame {
    fn proxy(&self) -> Option<u16> {
        match self.origin {
            Origin::Proxy { address } | Origin::Unchecked { address, .. } => address,
            Origin::Direct { .. } => None,
        }
    }
}
/// Link quality of a GPP-GPD link byte (Figure 27): RSSI in 2 dB steps from -110 dBm.
pub fn link_byte(value: u8) -> Link {
    Link {
        lqi: None,
        rssi: Some(((value & 0x3f) as i16 * 2 - 110) as i8),
    }
}

fn take<'a>(data: &mut &'a [u8], n: usize) -> Option<&'a [u8]> {
    let (head, tail) = (data.get(..n)?, data.get(n..)?);
    *data = tail;
    Some(head)
}
fn u16_le(data: &mut &[u8]) -> Option<u16> {
    take(data, 2).map(|b| u16::from_le_bytes([b[0], b[1]]))
}
fn u32_le(data: &mut &[u8]) -> Option<u32> {
    take(data, 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

/// A Green Power cluster command a proxy sent to the sink.
#[derive(Debug, PartialEq, Eq)]
pub enum Tunneled {
    Frame(Frame),
    /// A proxy asks for the pairing of one GPD (A.3.3.4.2): counter and key requested.
    PairingSearch {
        source: u32,
        counter: bool,
        key: bool,
    },
}
/// Parse a ZCL frame received on the Green Power endpoint. `None` for other commands,
/// IEEE-addressed GPDs and malformed frames.
pub fn tunneled(zcl: &[u8], link: Link) -> Option<Tunneled> {
    let packet = super::zcl::parse(zcl).ok()?;
    if packet.frame_type != 1 || packet.server_to_client || packet.manufacturer.is_some() {
        return None;
    }
    let mut p = packet.payload.as_slice();
    match packet.command {
        NOTIFICATION | COMMISSIONING_NOTIFICATION => {
            let commissioning = packet.command == COMMISSIONING_NOTIFICATION;
            let options = u16_le(&mut p)?;
            if options & 0x7 != 0 {
                return None;
            }
            let source = u32_le(&mut p)?;
            let counter = u32_le(&mut p)?;
            let command = take(&mut p, 1)?[0];
            let length = take(&mut p, 1)?[0];
            // 0xff marks an unspecified payload.
            let payload = if length == 0xff {
                vec![]
            } else {
                take(&mut p, length.into())?.to_vec()
            };
            let (level, key_type, rx_after_tx, failed, proxy_info) = if commissioning {
                (
                    ((options >> 4) & 0x3) as u8,
                    ((options >> 6) & 0x7) as u8,
                    options & 0x8 != 0,
                    options & 0x200 != 0,
                    options & 0x800 != 0,
                )
            } else {
                (
                    ((options >> 6) & 0x3) as u8,
                    ((options >> 8) & 0x7) as u8,
                    options & 0x800 != 0,
                    false,
                    options & 0x4000 != 0,
                )
            };
            let (address, link) = if proxy_info {
                let address = u16_le(&mut p)?;
                let quality = take(&mut p, 1)?[0];
                (Some(address), link_byte(quality))
            } else {
                (None, link)
            };
            let origin = if failed {
                Origin::Unchecked {
                    address,
                    mic: u32_le(&mut p)?,
                    key_bit: key_type & 0x4 != 0,
                }
            } else {
                Origin::Proxy { address }
            };
            Some(Tunneled::Frame(Frame {
                source,
                level,
                key_type,
                counter,
                command,
                payload,
                auto_commissioning: false,
                rx_after_tx,
                origin,
                link,
            }))
        }
        PAIRING_SEARCH => {
            let options = u16_le(&mut p)?;
            // Only lightweight unicast pairings exist here.
            if options & 0x7 != 0 || options & 0x8 == 0 {
                return None;
            }
            Some(Tunneled::PairingSearch {
                source: u32_le(&mut p)?,
                counter: options & 0x40 != 0,
                key: options & 0x80 != 0,
            })
        }
        _ => None,
    }
}

/// The over-the-air GPDF header protected by its MIC (A.1.5.3.3), for a SrcID GPD.
fn header(frame: &Frame, key_bit: bool) -> [u8; 10] {
    let control = 0x8c | if frame.auto_commissioning { 0x40 } else { 0 };
    let extended = (frame.level << 3)
        | if key_bit { 0x20 } else { 0 }
        | if frame.rx_after_tx { 0x40 } else { 0 };
    let mut out = [0; 10];
    out[0] = control;
    out[1] = extended;
    out[2..6].copy_from_slice(&frame.source.to_le_bytes());
    out[6..10].copy_from_slice(&frame.counter.to_le_bytes());
    out
}
/// CCM* nonce of a frame sent by a SrcID GPD (A.1.5.3.2).
fn nonce(source: u32, counter: u32) -> [u8; 13] {
    let mut out = [0; 13];
    out[..4].copy_from_slice(&source.to_le_bytes());
    out[4..8].copy_from_slice(&source.to_le_bytes());
    out[8..12].copy_from_slice(&counter.to_le_bytes());
    out[12] = 0x05;
    out
}
/// Authenticate a frame received without security processing and decrypt a level 3
/// command, returning the GPD command and payload in the clear. A level 3 frame whose
/// command a radio already decrypted is accepted when the MIC matches its plaintext.
pub(super) fn open(
    key: &[u8; 16],
    frame: &Frame,
    mic: u32,
    key_bit: bool,
) -> Option<(u8, Vec<u8>)> {
    let cipher = Cipher::new(GenericArray::from_slice(key));
    let header = header(frame, key_bit);
    let nonce = nonce(frame.source, frame.counter);
    let tag = mic.to_le_bytes();
    let mut message = Zeroizing::new(vec![frame.command]);
    message.extend_from_slice(&frame.payload);
    match frame.level {
        2 => {
            let mut aad = header.to_vec();
            aad.extend_from_slice(&message);
            let mut empty: [u8; 0] = [];
            cipher
                .decrypt_in_place_detached(
                    GenericArray::from_slice(&nonce),
                    &aad,
                    &mut empty,
                    GenericArray::from_slice(&tag),
                )
                .ok()?;
        }
        3 => {
            let mut clear = message.clone();
            let opened = cipher
                .decrypt_in_place_detached(
                    GenericArray::from_slice(&nonce),
                    &header,
                    &mut clear,
                    GenericArray::from_slice(&tag),
                )
                .is_ok();
            if opened {
                message = clear;
            } else {
                let mut sealed = message.clone();
                let computed = cipher
                    .encrypt_in_place_detached(
                        GenericArray::from_slice(&nonce),
                        &header,
                        &mut sealed,
                    )
                    .ok()?;
                if !bool::from(computed.as_slice().ct_eq(&tag)) {
                    return None;
                }
            }
        }
        _ => return None,
    }
    Some((message[0], message[1..].to_vec()))
}
/// Unwrap a GPD key protected with the TC-LK in a Commissioning GPDF (A.3.7.1.2.3): the
/// SrcID is the header and its frame counter.
fn unwrap_key(source: u32, protected: &[u8; 16], mic: [u8; 4]) -> Option<Zeroizing<[u8; 16]>> {
    let cipher = Cipher::new(GenericArray::from_slice(&LINK_KEY));
    let mut key = Zeroizing::new(*protected);
    cipher
        .decrypt_in_place_detached(
            GenericArray::from_slice(&nonce(source, source)),
            &source.to_le_bytes(),
            key.as_mut_slice(),
            GenericArray::from_slice(&mic),
        )
        .ok()?;
    Some(key)
}

/// The fields of a GPD Commissioning command the sink uses (A.4.2.1.1).
struct Commissioning {
    device_id: u8,
    sequence_capable: bool,
    rx_on: bool,
    fixed: bool,
    level: u8,
    key_type: u8,
    key: Option<Zeroizing<[u8; 16]>>,
    key_request: bool,
    counter: Option<u32>,
}
fn commissioning(source: u32, payload: &[u8]) -> Option<Commissioning> {
    let mut p = payload;
    let device_id = take(&mut p, 1)?[0];
    let options = take(&mut p, 1)?[0];
    let extended = if options & 0x80 != 0 {
        take(&mut p, 1)?[0]
    } else {
        0
    };
    let level = extended & 0x3;
    let key_present = extended & 0x20 != 0;
    let encrypted = extended & 0x40 != 0;
    let key = if key_present && level != 0 {
        let bytes: [u8; 16] = take(&mut p, 16)?.try_into().ok()?;
        let protected = Zeroizing::new(bytes);
        Some(if encrypted {
            let mic: [u8; 4] = take(&mut p, 4)?.try_into().ok()?;
            unwrap_key(source, &protected, mic)?
        } else {
            protected
        })
    } else {
        None
    };
    let counter = if extended & 0x80 != 0 && level != 0 {
        Some(u32_le(&mut p)?)
    } else {
        None
    };
    Some(Commissioning {
        device_id,
        sequence_capable: options & 0x1 != 0,
        rx_on: options & 0x2 != 0,
        fixed: options & 0x40 != 0,
        level,
        key_type: (extended >> 2) & 0x7,
        key,
        key_request: options & 0x20 != 0,
        counter,
    })
}

/// One commissioned GPD.
#[derive(Clone, PartialEq, Eq)]
struct Entry {
    device_id: u8,
    level: u8,
    key_type: u8,
    key: Option<Zeroizing<[u8; 16]>>,
    /// The last accepted security frame counter (levels 2 and 3).
    counter: Option<u32>,
    sequence_capable: bool,
    rx_on: bool,
    fixed: bool,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    version: u32,
    devices: Vec<StoredEntry>,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct StoredEntry {
    source: u32,
    device_id: u8,
    level: u8,
    key_type: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    counter: Option<u32>,
    #[serde(default)]
    sequence_capable: bool,
    #[serde(default)]
    rx_on: bool,
    #[serde(default)]
    fixed: bool,
}
fn encode(entries: &BTreeMap<u32, Entry>) -> Result<Zeroizing<Vec<u8>>> {
    let stored = Stored {
        version: 1,
        devices: entries
            .iter()
            .map(|(source, e)| StoredEntry {
                source: *source,
                device_id: e.device_id,
                level: e.level,
                key_type: e.key_type,
                key: e.key.as_ref().map(|k| hex::encode(k.as_slice())),
                counter: e.counter,
                sequence_capable: e.sequence_capable,
                rx_on: e.rx_on,
                fixed: e.fixed,
            })
            .collect(),
    };
    let bytes = Zeroizing::new(serde_json::to_vec(&stored)?);
    // Clear the hexadecimal key copies.
    for key in stored.devices.into_iter().filter_map(|d| d.key) {
        drop(Zeroizing::new(key));
    }
    Ok(bytes)
}
fn decode(bytes: &[u8], limit: usize) -> Result<BTreeMap<u32, Entry>> {
    let stored: Stored = serde_json::from_slice(bytes).context("Green Power table is not valid")?;
    ensure!(stored.version == 1, "unsupported Green Power table version");
    ensure!(
        stored.devices.len() <= limit,
        "Green Power table exceeds the device limit"
    );
    let mut entries = BTreeMap::new();
    for d in stored.devices {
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
        ensure!(
            crate::green_power::valid_source(d.source)
                && matches!(d.level, 0 | 2 | 3)
                && d.key_type <= 7
                && (d.level == 0 || key.is_some()),
            "invalid Green Power table entry"
        );
        entries.insert(
            d.source,
            Entry {
                device_id: d.device_id,
                level: d.level,
                key_type: d.key_type,
                key,
                counter: d.counter,
                sequence_capable: d.sequence_capable,
                rx_on: d.rx_on,
                fixed: d.fixed,
            },
        );
    }
    Ok(entries)
}
fn read(path: &Path, limit: usize) -> Result<BTreeMap<u32, Entry>> {
    let file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(e) => return Err(e.into()),
    };
    ensure!(
        file.metadata()?.len() <= BYTES,
        "Green Power table exceeds 512 KiB"
    );
    let mut bytes = Zeroizing::new(Vec::new());
    std::io::Read::read_to_end(&mut std::io::Read::take(file, BYTES), &mut bytes)?;
    decode(&bytes, limit)
}
/// Write through a synced owner-only temporary file renamed into place.
pub(super) fn write(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    ensure!(
        bytes.len() as u64 <= BYTES,
        "Green Power table exceeds 512 KiB"
    );
    let directory = path.parent().context("table path has no directory")?;
    // Owner-only like the keys it holds; a looser existing directory is corrected.
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        builder.mode(0o700);
        builder.create(directory)?;
        let metadata = std::fs::symlink_metadata(directory)?;
        ensure!(
            metadata.is_dir(),
            "Green Power table directory must be a directory"
        );
        if metadata.permissions().mode() & 0o077 != 0 {
            std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700))?;
        }
    }
    #[cfg(not(unix))]
    builder.create(directory)?;
    let temporary = path.with_extension("json.tmp");
    // A new owner-only file each time: a leftover (or a planted link) never lends its mode.
    match std::fs::remove_file(&temporary) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
        _ => {}
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = options.open(&temporary)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&temporary, path)?;
    #[cfg(unix)]
    std::fs::File::open(directory)?.sync_all()?;
    Ok(())
}
/// Remove a network's sink and proxy tables with the network; absence is success.
pub fn remove(network: Uuid) -> Result<()> {
    let (Some(path), Some(proxy)) = (path(network), proxy_path(network)) else {
        return Ok(());
    };
    for file in [
        path.with_extension("json.tmp"),
        path,
        proxy.with_extension("json.tmp"),
        proxy,
    ] {
        match std::fs::remove_file(&file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
    }
    Ok(())
}

/// What the backend does after the sink handled a frame or request.
#[derive(Default)]
pub struct Outcome {
    /// Green Power cluster frames to broadcast from and to the Green Power endpoint.
    pub broadcasts: Vec<Vec<u8>>,
    pub events: Vec<Event>,
}
/// How a backend broadcasts a Green Power cluster frame: from the Green Power endpoint to
/// the Green Power endpoint of every RxOnWhenIdle device (0xFFFD), A.3.6.1.1.
pub trait Radio: Send + Sync {
    fn green_power_broadcast(
        &self,
        zcl: Vec<u8>,
        expires: Instant,
    ) -> impl std::future::Future<Output = Result<(), Failure>> + Send;
}

struct State {
    entries: BTreeMap<u32, Entry>,
    /// Commissioning mode lasts until then.
    commissioning: Option<Instant>,
    /// Recently accepted frames (source, command, counter, time) for duplicate filtering.
    recent: VecDeque<(u32, u8, u32, Instant)>,
    /// Counters changed since the table was written.
    dirty: bool,
    /// Commissioning frames the coordinator heard itself but cannot answer (no gpTxQueue),
    /// with when they arrived: a proxy's copy of one gets the reply.
    unanswered: VecDeque<(u32, u32, Instant)>,
    /// A deferred write is scheduled.
    pending: bool,
}
pub struct Sink {
    network: Uuid,
    path: Option<PathBuf>,
    limit: usize,
    coordinator_ieee: u64,
    /// The coordinator's radio delivers the GPDFs a GP Response names it for (a gpTxQueue in
    /// its firmware). Without one, only a proxy that forwarded a GPD's frame answers the GPD.
    answers_directly: bool,
    channel: AtomicU8,
    sequence: AtomicU8,
    state: Mutex<State>,
    /// Held from a table change until its write ended, and for each counter write: no other
    /// write runs between a change and the write that makes it durable, so a failed write can
    /// be undone without undoing anything another write made durable.
    writes: tokio::sync::Mutex<()>,
    /// The newest GP Proxy Commissioning Mode frame for the backend's broadcast task
    /// (`broadcasts`); a pairing window never waits for its broadcast.
    commissioning: tokio::sync::watch::Sender<Option<Vec<u8>>>,
}
impl Sink {
    /// Load a network's table. `limit` bounds it like the device inventory. An unreadable
    /// table is left untouched and the sink runs without saving, so its GPDs work again
    /// once the file is repaired; commissioning then lasts only until the next restart.
    pub async fn open(
        network: Uuid,
        limit: usize,
        coordinator_ieee: u64,
        channel: u8,
        answers_directly: bool,
    ) -> Arc<Self> {
        let mut path = path(network);
        let entries = match path.clone() {
            Some(p) => match tokio::task::spawn_blocking(move || read(&p, limit))
                .await
                .map_err(anyhow::Error::from)
                .and_then(|read| read)
            {
                Ok(entries) => entries,
                Err(error) => {
                    tracing::warn!(error=%format!("{error:#}"), %network,
                        "Green Power table unreadable; commissioning will not be saved");
                    path = None;
                    BTreeMap::new()
                }
            },
            None => BTreeMap::new(),
        };
        Arc::new(Self::new(
            network,
            path,
            limit,
            coordinator_ieee,
            channel,
            answers_directly,
            entries,
        ))
    }
    /// A sink whose table is never saved.
    pub fn volatile(network: Uuid, limit: usize, coordinator_ieee: u64, channel: u8) -> Arc<Self> {
        Arc::new(Self::new(
            network,
            None,
            limit,
            coordinator_ieee,
            channel,
            true,
            BTreeMap::new(),
        ))
    }
    fn new(
        network: Uuid,
        path: Option<PathBuf>,
        limit: usize,
        coordinator_ieee: u64,
        channel: u8,
        answers_directly: bool,
        entries: BTreeMap<u32, Entry>,
    ) -> Self {
        Self {
            network,
            path,
            limit,
            coordinator_ieee,
            answers_directly,
            channel: AtomicU8::new(channel),
            sequence: AtomicU8::new(rand::random()),
            state: Mutex::new(State {
                entries,
                commissioning: None,
                recent: VecDeque::new(),
                dirty: false,
                unanswered: VecDeque::new(),
                pending: false,
            }),
            writes: tokio::sync::Mutex::new(()),
            commissioning: tokio::sync::watch::Sender::new(None),
        }
    }
    /// The coordinator moved to `channel`; channel configuration replies name it.
    pub fn set_channel(&self, channel: u8) {
        self.channel.store(channel, Ordering::Relaxed);
    }
    /// Whether `ieee` is a GPD this sink commissioned.
    pub fn knows(&self, ieee: &str) -> bool {
        crate::green_power::source(ieee)
            .is_some_and(|s| self.state.lock().unwrap().entries.contains_key(&s))
    }
    /// The descriptor of a commissioned GPD, for an explicit interview.
    pub fn descriptor(&self, ieee: &str) -> Option<crate::radio::Descriptor> {
        let source = crate::green_power::source(ieee)?;
        let device_id = self.state.lock().unwrap().entries.get(&source)?.device_id;
        Some(crate::green_power::descriptor(source, device_id))
    }
    fn frame(&self, command: u8, payload: Vec<u8>) -> Vec<u8> {
        let mut out = vec![
            SERVER_TO_CLIENT,
            self.sequence.fetch_add(1, Ordering::Relaxed),
            command,
        ];
        out.extend(payload);
        out
    }
    /// GP Pairing (A.3.3.5.2) adding a lightweight unicast pairing to this sink, or removing
    /// the GPD.
    fn pairing(&self, source: u32, entry: Option<&Entry>, counter: bool, key: bool) -> Vec<u8> {
        let mut options: u32 = 0;
        let mut payload = vec![];
        match entry {
            Some(e) => {
                let counter =
                    counter && (e.level >= 2 || e.sequence_capable) && e.counter.is_some();
                let key = key && e.level >= 2 && e.key.is_some();
                options |= 1 << 3
                    | LIGHTWEIGHT_UNICAST << 5
                    | u32::from(e.fixed) << 7
                    | u32::from(e.sequence_capable) << 8
                    | u32::from(e.level) << 9
                    | u32::from(e.key_type) << 11
                    | u32::from(counter) << 14
                    | u32::from(key) << 15;
                payload.extend(source.to_le_bytes());
                payload.extend(self.coordinator_ieee.to_le_bytes());
                payload.extend(0u16.to_le_bytes());
                payload.push(e.device_id);
                if counter {
                    payload.extend(e.counter.unwrap_or(0).to_le_bytes());
                }
                if key && let Some(k) = &e.key {
                    payload.extend_from_slice(k.as_slice());
                }
            }
            None => {
                options |= 1 << 4 | LIGHTWEIGHT_UNICAST << 5;
                payload.extend(source.to_le_bytes());
            }
        }
        let mut out = options.to_le_bytes()[..3].to_vec();
        out.extend(payload);
        self.frame(PAIRING, out)
    }
    /// GP Response (A.3.3.5.4) asking `sender` to deliver one GPD command on `channel`.
    fn response(
        &self,
        sender: u16,
        channel: u8,
        source: u32,
        command: u8,
        payload: &[u8],
    ) -> Vec<u8> {
        let mut out = vec![0];
        out.extend(sender.to_le_bytes());
        out.push(channel.saturating_sub(11) & 0x0f);
        out.extend(source.to_le_bytes());
        out.push(command);
        out.push(payload.len() as u8);
        out.extend_from_slice(payload);
        self.frame(RESPONSE, out)
    }
    /// Enter (`seconds` > 0) or leave commissioning mode, and the GP Proxy Commissioning
    /// Mode command (A.3.3.5.3) that takes proxies along: they leave on its exit and send
    /// commissioning notifications in unicast to the coordinator.
    pub fn window(&self, seconds: u8) -> Vec<u8> {
        let mut state = self.state.lock().unwrap();
        state.commissioning =
            (seconds > 0).then(|| Instant::now() + Duration::from_secs(seconds.into()));
        drop(state);
        let payload = if seconds > 0 {
            let mut p = vec![0x01 | 0x02 | (EXIT_ON_COMMAND << 2) | 0x20];
            p.extend(u16::from(seconds).to_le_bytes());
            p
        } else {
            vec![0x00]
        };
        self.frame(PROXY_COMMISSIONING_MODE, payload)
    }
    /// Open (`seconds` > 0) or close commissioning for a pairing window: the sink accepts
    /// commissioning at once, and the proxies' GP Proxy Commissioning Mode broadcast is handed
    /// to the backend's commissioning task without waiting for it.
    pub fn set_commissioning(&self, seconds: u8) {
        self.commissioning.send_replace(Some(self.window(seconds)));
    }
    /// The frames for `broadcasts`, from the next one on.
    pub fn commissioning_frames(&self) -> tokio::sync::watch::Receiver<Option<Vec<u8>>> {
        self.commissioning.subscribe()
    }
    /// Remove a GPD's pairing (as a device leave): proxies drop it and its frames are
    /// ignored. Returns `None` for a GPD this sink does not know.
    /// When the table cannot be written the GPD stays paired and the error is returned.
    pub async fn remove(self: &Arc<Self>, ieee: &str) -> Result<Option<Vec<u8>>> {
        let Some(source) = crate::green_power::source(ieee) else {
            return Ok(None);
        };
        let _write = self.writes.lock().await;
        let Some(removed) = self.state.lock().unwrap().entries.remove(&source) else {
            return Ok(None);
        };
        if let Err(error) = self.save().await {
            self.state.lock().unwrap().entries.insert(source, removed);
            return Err(error.context("Green Power table not written; the GPD stays paired"));
        }
        Ok(Some(self.pairing(source, None, false, false)))
    }
    async fn save(&self) -> Result<()> {
        let Some(path) = self.path.clone() else {
            return Ok(());
        };
        let bytes = {
            let mut state = self.state.lock().unwrap();
            state.dirty = false;
            encode(&state.entries)?
        };
        tokio::task::spawn_blocking(move || write(&path, &bytes)).await?
    }
    /// Write advanced counters soon, coalescing frames that arrive meanwhile.
    fn save_later(self: &Arc<Self>) {
        let mut state = self.state.lock().unwrap();
        state.dirty = true;
        if std::mem::replace(&mut state.pending, true) {
            return;
        }
        drop(state);
        let sink = self.clone();
        crate::logging::spawn(async move {
            tokio::time::sleep(COUNTER_WRITE).await;
            let _write = sink.writes.lock().await;
            sink.state.lock().unwrap().pending = false;
            if let Err(error) = sink.save().await {
                tracing::warn!(%error, network=%sink.network, "Green Power counters not written");
            }
        });
    }
    /// Whether this frame repeats one accepted within gpDuplicateTimeout; records it if not.
    fn duplicate(state: &mut State, frame: &Frame) -> bool {
        let now = Instant::now();
        while state
            .recent
            .front()
            .is_some_and(|r| now.duration_since(r.3) >= DUPLICATE_TIMEOUT)
        {
            state.recent.pop_front();
        }
        let key = (frame.source, frame.command, frame.counter);
        if state.recent.iter().any(|r| (r.0, r.1, r.2) == key) {
            return true;
        }
        if state.recent.len() >= RECENT {
            state.recent.pop_front();
        }
        state.recent.push_back((key.0, key.1, key.2, now));
        false
    }
    /// Handle one GPDF. Frames the sink does not accept produce nothing (A.3.5.2.5: dropped
    /// silently).
    pub async fn receive(self: &Arc<Self>, frame: Frame) -> Result<Outcome> {
        // A Channel Request travels in a maintenance frame, which carries no SrcID (A.3.9.1
        // steps 6b and 7).
        let maintenance = frame.source == 0 && frame.command == CHANNEL_REQUEST;
        if !(crate::green_power::valid_source(frame.source) || maintenance)
            || !matches!(frame.level, 0 | 2 | 3)
            || (frame.auto_commissioning && frame.rx_after_tx)
        {
            return Ok(Outcome::default());
        }
        match frame.command {
            COMMISSIONING => self.commission(frame).await,
            DECOMMISSIONING => self.decommission(frame).await,
            CHANNEL_REQUEST => Ok(self.channel_request(&frame)),
            command if command < DATA_END => Ok(self.data(frame)),
            _ => Ok(Outcome::default()),
        }
    }
    /// Check a frame from a commissioned GPD against its entry: security level and key
    /// type, freshness, and the MIC where no proxy checked it. Returns the command and
    /// payload in the clear and the counter to store.
    fn check(entry: &Entry, frame: &Frame) -> Option<(u8, Vec<u8>, Option<u32>)> {
        if frame.level != entry.level {
            return None;
        }
        let key_bit = matches!(entry.key_type, 4 | 7);
        let (mic, bit) = match frame.origin {
            Origin::Proxy { .. } => (None, Some(key_bit)),
            Origin::Direct { mic, key_bit: bit } => (Some(mic), bit),
            Origin::Unchecked {
                mic, key_bit: bit, ..
            } => (Some(mic), Some(bit)),
        };
        let clear = match mic {
            _ if frame.level == 0 => (frame.command, frame.payload.clone()),
            None if frame.key_type == entry.key_type => (frame.command, frame.payload.clone()),
            Some(mic) if bit.is_none_or(|b| b == key_bit) => {
                open(entry.key.as_ref()?, frame, mic, key_bit)?
            }
            _ => return None,
        };
        if frame.level == 0 {
            return Some((clear.0, clear.1, entry.counter));
        }
        // Rollover is not supported (A.3.6.1.3).
        if entry.counter.is_some_and(|c| frame.counter <= c) {
            return None;
        }
        Some((clear.0, clear.1, Some(frame.counter)))
    }
    fn data(self: &Arc<Self>, frame: Frame) -> Outcome {
        let mut state = self.state.lock().unwrap();
        let source = frame.source;
        let Some(entry) = state.entries.get(&frame.source).cloned() else {
            tracing::debug!(source, "Green Power frame from an unpaired device ignored");
            return Outcome::default();
        };
        if frame.level == 0 && Self::duplicate(&mut state, &frame) {
            return Outcome::default();
        }
        let Some((command, payload, counter)) = Self::check(&entry, &frame) else {
            tracing::debug!(
                source,
                level = frame.level,
                counter = frame.counter,
                "Green Power frame refused: security level, key type, counter or MIC"
            );
            return Outcome::default();
        };
        tracing::debug!(
            source,
            command,
            counter = frame.counter,
            "Green Power command accepted"
        );
        let advanced = counter != entry.counter;
        if let Some(e) = state.entries.get_mut(&frame.source) {
            e.counter = counter;
        }
        drop(state);
        if advanced {
            self.save_later();
        }
        if command >= DATA_END {
            return Outcome::default();
        }
        let command = crate::device_events::ClusterCommand {
            ieee: crate::green_power::ieee(frame.source),
            endpoint: ENDPOINT,
            cluster: CLUSTER,
            command,
            sequence: frame.counter as u8,
            server_to_client: false,
            manufacturer: None,
            payload,
        };
        if !command.valid() {
            return Outcome::default();
        }
        Outcome {
            broadcasts: vec![],
            events: vec![Event::ClusterCommand {
                network: self.network,
                command,
                response: None,
                link: frame.link,
            }],
        }
    }
    fn commissioning_mode(&self) -> bool {
        let mut state = self.state.lock().unwrap();
        match state.commissioning {
            Some(until) if Instant::now() < until => true,
            Some(_) => {
                state.commissioning = None;
                false
            }
            None => false,
        }
    }
    /// A Commissioning GPDF while commissioning is open (A.3.9.1 step 13): store the GPD,
    /// pair it with every proxy and describe it to the application.
    async fn commission(self: &Arc<Self>, frame: Frame) -> Result<Outcome> {
        if !self.commissioning_mode() || frame.auto_commissioning {
            tracing::debug!(
                source = frame.source,
                "Green Power commissioning outside a pairing window ignored"
            );
            return Ok(Outcome::default());
        }
        // A protected Commissioning GPDF is checked with the key it carries or the one
        // already stored; a level 3 one cannot be read without the stored key.
        let known = self
            .state
            .lock()
            .unwrap()
            .entries
            .get(&frame.source)
            .cloned();
        let unchecked = match frame.origin {
            Origin::Direct { mic, key_bit } => Some((mic, key_bit)),
            Origin::Unchecked { mic, key_bit, .. } => Some((mic, Some(key_bit))),
            Origin::Proxy { .. } => None,
        };
        let payload = match (unchecked, frame.level) {
            (_, 0) | (None, _) => frame.payload.clone(),
            (Some((mic, key_bit)), level) => {
                let stored = known.as_ref().and_then(|e| e.key.clone());
                let carried = if level == 2 {
                    commissioning(frame.source, &frame.payload).and_then(|c| c.key)
                } else {
                    None
                };
                // The frame's own SecurityKey sub-field where reported, otherwise both.
                let bits = key_bit.map_or(vec![false, true], |b| vec![b]);
                let opened = [stored, carried]
                    .into_iter()
                    .flatten()
                    .find_map(|key| bits.iter().find_map(|bit| open(&key, &frame, mic, *bit)));
                match opened {
                    Some((COMMISSIONING, payload)) => payload,
                    _ => return Ok(Outcome::default()),
                }
            }
        };
        let Some(c) = commissioning(frame.source, &payload) else {
            return Ok(Outcome::default());
        };
        // Reserved security level, or a protected GPD that neither brings a key nor has one.
        if c.level == 1
            || (c.level >= 2 && c.key.is_none() && known.as_ref().is_none_or(|e| e.key.is_none()))
        {
            return Ok(Outcome::default());
        }
        let key = c.key.or_else(|| known.as_ref().and_then(|e| e.key.clone()));
        let entry = Entry {
            device_id: c.device_id,
            level: c.level,
            key_type: if c.level == 0 { 0 } else { c.key_type },
            key: if c.level == 0 { None } else { key },
            counter: if c.level == 0 {
                None
            } else {
                c.counter
                    .or((frame.level >= 2).then_some(frame.counter))
                    .or(known.as_ref().and_then(|e| e.counter))
            },
            sequence_capable: c.sequence_capable,
            rx_on: c.rx_on,
            fixed: c.fixed,
        };
        // A GPD that receives after transmitting waits for a Commissioning Reply carrying its
        // own security settings (step 13.j, no key or PAN ID supplied); the forwarding proxy,
        // or the coordinator for a direct frame where its radio can deliver GPDFs, sends it.
        let reply = c.rx_on && frame.rx_after_tx && !c.key_request;
        let reply_options = (entry.level << 3) | (entry.key_type << 5);
        // Every Commissioning GPDF carries a new outgoing counter; only another device or
        // other security settings make it a new commissioning for the application.
        let write = self.writes.lock().await;
        let (changed, new, previous) = {
            let mut state = self.state.lock().unwrap();
            if Self::duplicate(&mut state, &frame) {
                // A proxy's copy of a frame the coordinator heard but could not answer: that
                // proxy delivers the reply.
                if let Some(proxy) = frame.proxy()
                    && reply
                    && Self::answered(&mut state, frame.source, frame.counter)
                {
                    return Ok(Outcome {
                        broadcasts: vec![self.response(
                            proxy,
                            self.channel.load(Ordering::Relaxed),
                            frame.source,
                            COMMISSIONING_REPLY,
                            &[reply_options],
                        )],
                        events: vec![],
                    });
                }
                return Ok(Outcome::default());
            }
            if !state.entries.contains_key(&frame.source) && state.entries.len() >= self.limit {
                bail!("Green Power table is full");
            }
            let previous = state.entries.insert(frame.source, entry.clone());
            let new = previous.as_ref().is_none_or(|p| {
                Entry {
                    counter: entry.counter,
                    ..p.clone()
                } != entry
            });
            (previous.as_ref() != Some(&entry), new, previous)
        };
        // A table that cannot be written leaves the GPD as it was, and forgets this frame so
        // the GPD's next try is handled again; nothing is sent for it.
        if changed && let Err(error) = self.save().await {
            let mut state = self.state.lock().unwrap();
            match previous {
                Some(previous) => state.entries.insert(frame.source, previous),
                None => state.entries.remove(&frame.source),
            };
            state
                .recent
                .retain(|r| (r.0, r.1, r.2) != (frame.source, frame.command, frame.counter));
            return Err(error.context("Green Power table not written; commissioning not applied"));
        }
        drop(write);
        let mut outcome = Outcome::default();
        if reply {
            match self.sender(&frame) {
                Some(sender) => outcome.broadcasts.push(self.response(
                    sender,
                    self.channel.load(Ordering::Relaxed),
                    frame.source,
                    COMMISSIONING_REPLY,
                    &[reply_options],
                )),
                None => {
                    let mut state = self.state.lock().unwrap();
                    if state.unanswered.len() >= RECENT {
                        state.unanswered.pop_front();
                    }
                    state
                        .unanswered
                        .push_back((frame.source, frame.counter, Instant::now()));
                }
            }
        }
        outcome
            .broadcasts
            .push(self.pairing(frame.source, Some(&entry), true, true));
        if new {
            outcome.events.push(Event::Device {
                network: self.network,
                descriptor: crate::green_power::descriptor(frame.source, entry.device_id),
                reports: vec![],
                joined: true,
                started: chrono::Utc::now(),
            });
        }
        Ok(outcome)
    }
    /// A Decommissioning GPDF from a known GPD (A.3.5.2.5): remove it and its pairings.
    async fn decommission(self: &Arc<Self>, frame: Frame) -> Result<Outcome> {
        let entry = self
            .state
            .lock()
            .unwrap()
            .entries
            .get(&frame.source)
            .cloned();
        let Some(entry) = entry else {
            return Ok(Outcome::default());
        };
        if !matches!(Self::check(&entry, &frame), Some((DECOMMISSIONING, _, _))) {
            return Ok(Outcome::default());
        }
        let _write = self.writes.lock().await;
        let Some(removed) = self.state.lock().unwrap().entries.remove(&frame.source) else {
            return Ok(Outcome::default());
        };
        // A table that cannot be written keeps the GPD paired; nothing is sent.
        if let Err(error) = self.save().await {
            self.state
                .lock()
                .unwrap()
                .entries
                .insert(frame.source, removed);
            return Err(error.context("Green Power table not written; the GPD stays paired"));
        }
        Ok(Outcome {
            broadcasts: vec![self.pairing(frame.source, None, false, false)],
            events: vec![Event::Left {
                network: self.network,
                ieee: crate::green_power::ieee(frame.source),
            }],
        })
    }
    /// A GPD looking for the network's channel while commissioning is open: the proxy that
    /// heard it, or the coordinator, answers on the channel the GPD listens on next with the
    /// operational channel (Channel Configuration, A.4.2.2.3; Basic sink).
    fn channel_request(&self, frame: &Frame) -> Outcome {
        let Some(&request) = frame.payload.first() else {
            return Outcome::default();
        };
        if !self.commissioning_mode() {
            return Outcome::default();
        }
        let channel = self.channel.load(Ordering::Relaxed);
        if !(11..=26).contains(&channel) {
            return Outcome::default();
        }
        let Some(sender) = self.sender(frame) else {
            return Outcome::default();
        };
        let configuration = ((channel - 11) & 0x0f) | 0x10;
        Outcome {
            broadcasts: vec![self.response(
                sender,
                (request & 0x0f) + 11,
                frame.source,
                CHANNEL_CONFIGURATION,
                &[configuration],
            )],
            events: vec![],
        }
    }
    /// Who delivers a reply to the GPD that sent `frame` (the TempMaster of a GP Response):
    /// the proxy that forwarded it, or the coordinator (0x0000) for a frame its own radio
    /// heard when that radio can transmit GPDFs; `None` when nobody here can.
    fn sender(&self, frame: &Frame) -> Option<u16> {
        match frame.proxy() {
            Some(proxy) => Some(proxy),
            None if self.answers_directly => Some(0),
            None => None,
        }
    }
    /// Whether a reply for this frame is still owed; it is owed once, within
    /// gpDuplicateTimeout of the frame.
    fn answered(state: &mut State, source: u32, counter: u32) -> bool {
        let now = Instant::now();
        state
            .unanswered
            .retain(|u| now.duration_since(u.2) < DUPLICATE_TIMEOUT);
        match state
            .unanswered
            .iter()
            .position(|u| (u.0, u.1) == (source, counter))
        {
            Some(at) => state.unanswered.remove(at).is_some(),
            None => false,
        }
    }
    /// Answer a proxy's GP Pairing Search with the GPD's pairing.
    pub fn pairing_search(&self, source: u32, counter: bool, key: bool) -> Option<Vec<u8>> {
        let entry = self.state.lock().unwrap().entries.get(&source).cloned()?;
        Some(self.pairing(source, Some(&entry), counter, key))
    }
    /// Handle a Green Power cluster frame a proxy sent to the coordinator.
    pub async fn tunneled(self: &Arc<Self>, zcl: &[u8], link: Link) -> Result<Outcome> {
        match tunneled(zcl, link) {
            Some(Tunneled::Frame(frame)) => self.receive(frame).await,
            Some(Tunneled::PairingSearch {
                source,
                counter,
                key,
            }) => Ok(Outcome {
                broadcasts: self
                    .pairing_search(source, counter, key)
                    .into_iter()
                    .collect(),
                events: vec![],
            }),
            None => Ok(Outcome::default()),
        }
    }
}

/// Actions on a commissioned GPD, which has no network address: a leave removes its
/// pairing from this sink and every proxy, an interview returns the description its
/// commissioning gave. `None` for other actions and other devices.
pub async fn execute<R: Radio>(
    radio: &R,
    sink: &Arc<Sink>,
    command: &crate::radio::Command,
) -> Option<Result<serde_json::Value, Failure>> {
    let ieee = command.ieee.as_deref()?;
    crate::green_power::source(ieee)?;
    match command.request.action.as_str() {
        "device.leave" => Some(
            async {
                let zcl = sink
                    .remove(ieee)
                    .await
                    .map_err(Failure::unknown)?
                    .ok_or_else(|| {
                        Failure::rejected("this Green Power device is not paired here")
                    })?;
                // The table no longer holds it, so its frames are ignored even if a proxy
                // misses the removal.
                radio
                    .green_power_broadcast(zcl, command.deadline)
                    .await
                    .map_err(|e| Failure::unknown(e.message))?;
                Ok(
                    serde_json::json!({"source":"green_power","leave_requested":true,
                    "pairing_removed":true,"departure_observed":false,
                    "local_record_retained":true,"rejoin":false}),
                )
            }
            .await,
        ),
        "device.interview" => Some(
            sink.descriptor(ieee)
                .map(|d| {
                    serde_json::json!({"source":"green_power","descriptor":d,
                        "confirmation":"green_power_commissioning"})
                })
                .ok_or_else(|| Failure::rejected("this Green Power device is not paired here")),
        ),
        _ => None,
    }
}

/// Describe the commissioned GPDs among the devices the gateway knows, as interviews do after
/// an attach: a GPD answers nothing, so its stored commissioning describes it.
pub async fn describe_known(
    sink: &Sink,
    events: &crate::radio::events::Sender,
    known: &[crate::radio::Descriptor],
) -> Result<()> {
    for d in known
        .iter()
        .filter(|d| crate::green_power::is_descriptor(d))
    {
        if let Some(descriptor) = sink.descriptor(&d.ieee) {
            events
                .send(Event::Device {
                    network: sink.network,
                    descriptor,
                    reports: vec![],
                    joined: false,
                    started: chrono::Utc::now(),
                })
                .await?;
        }
    }
    Ok(())
}

/// The longest a commissioning broadcast waits for the radio's confirmation.
const COMMISSIONING_WAIT: Duration = Duration::from_secs(2);
/// Green Power broadcasts (GP Response, GP Pairing and the like) waiting for the radio. Each is
/// a small frame dropped at its deadline, so the queue bounds both memory and staleness.
pub const BROADCASTS_QUEUED: usize = 8;
/// How long after its frame arrived a Green Power broadcast may still go out.
const BROADCAST_DEADLINE: Duration = Duration::from_secs(5);
/// The frame observer's end of a session's Green Power broadcast queue.
pub struct Broadcasts {
    queue: tokio::sync::mpsc::Sender<(Vec<u8>, Instant)>,
    dropped: std::sync::atomic::AtomicU64,
}
/// The broadcast task's end of the queue.
pub type Queued = tokio::sync::mpsc::Receiver<(Vec<u8>, Instant)>;
pub fn queue() -> (Broadcasts, Queued) {
    let (queue, queued) = tokio::sync::mpsc::channel(BROADCASTS_QUEUED);
    (
        Broadcasts {
            queue,
            dropped: Default::default(),
        },
        queued,
    )
}
impl Broadcasts {
    /// Queue a broadcast; a full queue drops it, which is counted and logged. The next
    /// commissioning frame or pairing search repeats what it carried.
    fn offer(&self, zcl: Vec<u8>) {
        if self
            .queue
            .try_send((zcl, Instant::now() + BROADCAST_DEADLINE))
            .is_ok()
        {
            return;
        }
        let dropped = self
            .dropped
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            + 1;
        tracing::warn!(dropped, "Green Power broadcast dropped: the queue is full");
    }
}
/// A backend's Green Power broadcast task: sends the pairing windows' and the frame observer's
/// Green Power broadcasts, one at a time. GP Proxy Commissioning Mode frames come from
/// `windows`: when windows change faster than the radio confirms, only the newest frame waits,
/// so a close that follows an open still goes out last. The frame observer's broadcasts come
/// from `queued` in order, each until its deadline. A refused or unconfirmed broadcast is
/// logged; the window it followed is already open or closed. Ends when the sink and the
/// observer's queue are both gone.
pub async fn broadcasts<R: Radio>(
    radio: &R,
    mut windows: tokio::sync::watch::Receiver<Option<Vec<u8>>>,
    mut queued: Queued,
) {
    let (mut sink, mut observer) = (true, true);
    while sink || observer {
        tokio::select! {
            changed = windows.changed(), if sink => {
                if changed.is_err() {
                    sink = false;
                    continue;
                }
                let Some(zcl) = windows.borrow_and_update().clone() else {
                    continue;
                };
                let expires = Instant::now() + COMMISSIONING_WAIT;
                match tokio::time::timeout_at(expires, radio.green_power_broadcast(zcl, expires)).await {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => tracing::warn!(%error, "Green Power commissioning mode not sent"),
                    Err(_) => {
                        tracing::warn!("Green Power commissioning mode broadcast not confirmed in time")
                    }
                }
            }
            next = queued.recv(), if observer => {
                let Some((zcl, expires)) = next else {
                    observer = false;
                    continue;
                };
                match tokio::time::timeout_at(expires, radio.green_power_broadcast(zcl, expires)).await {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => tracing::warn!(%error, "Green Power broadcast failed"),
                    Err(_) => tracing::warn!("Green Power broadcast not sent before its deadline"),
                }
            }
        }
    }
}

/// Carry out an outcome without waiting for the radio: broadcasts are queued first, ahead of
/// the frames that follow, then events are handed to the gateway. Only a closed event channel
/// (or an event the queue cannot take within its bound) is an error.
pub async fn apply(
    broadcasts: &Broadcasts,
    events: &crate::radio::events::Sender,
    outcome: Outcome,
) -> Result<()> {
    for zcl in outcome.broadcasts {
        broadcasts.offer(zcl);
    }
    for event in outcome.events {
        events.send(event).await?;
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;

    const KEY: [u8; 16] = [
        0xc0, 0xc1, 0xc2, 0xc3, 0xc4, 0xc5, 0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xcb, 0xcc, 0xcd, 0xce,
        0xcf,
    ];
    fn seal(key: &[u8; 16], frame: &Frame, key_bit: bool) -> (Vec<u8>, u32) {
        let cipher = Cipher::new(GenericArray::from_slice(key));
        let header = header(frame, key_bit);
        let nonce = nonce(frame.source, frame.counter);
        let mut message = vec![frame.command];
        message.extend(&frame.payload);
        let tag = if frame.level == 2 {
            let mut aad = header.to_vec();
            aad.extend(&message);
            cipher
                .encrypt_in_place_detached(GenericArray::from_slice(&nonce), &aad, &mut [0u8; 0])
                .unwrap()
        } else {
            cipher
                .encrypt_in_place_detached(GenericArray::from_slice(&nonce), &header, &mut message)
                .unwrap()
        };
        (message, u32::from_le_bytes(tag.into()))
    }
    fn direct(level: u8, counter: u32, command: u8, payload: Vec<u8>) -> Frame {
        Frame {
            source: 0x8765_4321,
            level,
            key_type: 0,
            counter,
            command,
            payload,
            auto_commissioning: false,
            rx_after_tx: false,
            origin: Origin::Direct {
                mic: 0,
                key_bit: Some(false),
            },
            link: Link::default(),
        }
    }

    #[test]
    fn specification_vectors_authenticate_and_decrypt() {
        // A.1.5.4.2: level 2, SrcID 0x87654321, counter 2, Off (0x20) under key C0..CF.
        let frame = direct(2, 2, 0x20, vec![]);
        assert_eq!(header(&frame, false)[..2], [0x8c, 0x10]);
        assert_eq!(
            seal(&KEY, &frame, false).1.to_le_bytes(),
            [0xcf, 0x78, 0x7e, 0x72]
        );
        let mic = u32::from_le_bytes([0xcf, 0x78, 0x7e, 0x72]);
        assert_eq!(open(&KEY, &frame, mic, false), Some((0x20, vec![])));
        assert_eq!(open(&KEY, &frame, mic ^ 1, false), None);
        // A.1.5.4.3: level 3 encrypts the command into 0x83.
        let mut frame = direct(3, 2, 0x83, vec![]);
        assert_eq!(header(&frame, false)[1], 0x18);
        let mic = u32::from_le_bytes([0xca, 0x43, 0x24, 0xdd]);
        assert_eq!(open(&KEY, &frame, mic, false), Some((0x20, vec![])));
        frame.counter = 3;
        assert_eq!(open(&KEY, &frame, mic, false), None);
        // A.1.5.8.1: a key protected with the TC-LK in a Commissioning GPDF.
        let protected = hex::decode("7d177bd29ea0fda6b017036587dc2600").unwrap();
        let key = unwrap_key(
            0x1234_5678,
            &protected.clone().try_into().unwrap(),
            [0x61, 0xf1, 0x63, 0xa9],
        )
        .unwrap();
        assert_eq!(*key, KEY);
        assert!(
            unwrap_key(
                0x1234_5679,
                &protected.try_into().unwrap(),
                [0x61, 0xf1, 0x63, 0xa9]
            )
            .is_none()
        );
    }

    #[test]
    fn notifications_parse_with_proxy_information() {
        // GP Notification: options level 2, key type 4, proxy info; SrcID, counter 7,
        // Toggle, no payload, proxy 0x1234 with link 0xc8.
        let options: u16 = (2 << 6) | (4 << 8) | 0x4000;
        let mut zcl = vec![0x01, 9, NOTIFICATION];
        zcl.extend(options.to_le_bytes());
        zcl.extend(0x0170_0001u32.to_le_bytes());
        zcl.extend(7u32.to_le_bytes());
        zcl.extend([0x22, 0, 0x34, 0x12, 0xc8]);
        let Some(Tunneled::Frame(frame)) = tunneled(&zcl, Link::default()) else {
            panic!("notification");
        };
        assert_eq!(
            (frame.source, frame.level, frame.key_type, frame.counter),
            (0x0170_0001, 2, 4, 7)
        );
        assert_eq!(frame.command, 0x22);
        assert_eq!(
            frame.origin,
            Origin::Proxy {
                address: Some(0x1234)
            }
        );
        assert_eq!(frame.link.rssi, Some(-94));
        // IEEE-addressed GPDs and truncated frames are refused.
        let mut ieee = zcl.clone();
        ieee[3] |= 2;
        assert!(tunneled(&ieee, Link::default()).is_none());
        assert!(tunneled(&zcl[..zcl.len() - 1], Link::default()).is_none());
    }

    fn sink() -> Arc<Sink> {
        sink_answering(true)
    }
    fn sink_answering(answers_directly: bool) -> Arc<Sink> {
        Arc::new(Sink {
            network: Uuid::nil(),
            path: None,
            limit: 4,
            coordinator_ieee: 0x00124b0001abcdef,
            answers_directly,
            channel: AtomicU8::new(15),
            sequence: AtomicU8::new(0),
            state: Mutex::new(State {
                entries: BTreeMap::new(),
                commissioning: None,
                recent: VecDeque::new(),
                dirty: false,
                unanswered: VecDeque::new(),
                pending: false,
            }),
            writes: tokio::sync::Mutex::new(()),
            commissioning: tokio::sync::watch::Sender::new(None),
        })
    }
    /// A level 2 commissioning payload with the key protected by the TC-LK.
    fn commissioning_payload(source: u32, counter: u32) -> Vec<u8> {
        let cipher = Cipher::new(GenericArray::from_slice(&LINK_KEY));
        let mut key = KEY;
        let mic = cipher
            .encrypt_in_place_detached(
                GenericArray::from_slice(&nonce(source, source)),
                &source.to_le_bytes(),
                &mut key,
            )
            .unwrap();
        // On/off switch, sequence capable and fixed, extended options: level 2, key type 4,
        // key present and protected, outgoing counter present.
        let mut out = vec![
            0x02,
            0x80 | 0x40 | 0x01,
            0x02 | (4 << 2) | 0x20 | 0x40 | 0x80,
        ];
        out.extend(key);
        out.extend(mic);
        out.extend(counter.to_le_bytes());
        out
    }

    /// A radio boundary that reports each broadcast and confirms or refuses it only when the
    /// test releases it.
    struct Held {
        sent: tokio::sync::mpsc::UnboundedSender<Vec<u8>>,
        release: tokio::sync::Semaphore,
        refuse: bool,
    }
    impl Radio for Held {
        async fn green_power_broadcast(
            &self,
            zcl: Vec<u8>,
            expires: Instant,
        ) -> Result<(), Failure> {
            self.sent.send(zcl).unwrap();
            match tokio::time::timeout_at(expires, self.release.acquire()).await {
                Ok(permit) => permit.unwrap().forget(),
                Err(_) => return Err(Failure::unknown("Zigbee response deadline elapsed")),
            }
            if self.refuse {
                Err(Failure::rejected(
                    "Z-Stack refused the Green Power broadcast",
                ))
            } else {
                Ok(())
            }
        }
    }
    /// The next broadcast the radio was handed.
    async fn next(broadcasts: &mut tokio::sync::mpsc::UnboundedReceiver<Vec<u8>>) -> Vec<u8> {
        tokio::time::timeout(Duration::from_secs(5), broadcasts.recv())
            .await
            .unwrap()
            .unwrap()
    }
    /// Whether a GP Proxy Commissioning Mode frame enters commissioning.
    fn enters(frame: &[u8]) -> bool {
        assert_eq!(frame[2], PROXY_COMMISSIONING_MODE);
        frame[3] & 1 == 1
    }

    #[tokio::test]
    async fn pairing_windows_never_wait_for_their_commissioning_broadcasts() {
        for refuse in [false, true] {
            let sink = Sink::volatile(Uuid::nil(), 8, 0x00124b0000000001, 15);
            let (sent, mut broadcasts) = tokio::sync::mpsc::unbounded_channel();
            let radio = Arc::new(Held {
                sent,
                release: tokio::sync::Semaphore::new(0),
                refuse,
            });
            // No frame observer: its queue is closed from the start.
            let (_, queued) = queue();
            let task = tokio::spawn({
                let (radio, frames) = (radio.clone(), sink.commissioning_frames());
                async move { super::broadcasts(radio.as_ref(), frames, queued).await }
            });
            // Opening returns at once: the sink accepts commissioning while its broadcast
            // still waits for the radio.
            sink.set_commissioning(60);
            assert!(sink.commissioning_mode());
            assert!(enters(&next(&mut broadcasts).await));
            // Windows that change meanwhile leave only the newest frame waiting: the close
            // goes out after the open, the reopening in between never.
            sink.set_commissioning(0);
            sink.set_commissioning(30);
            sink.set_commissioning(0);
            assert!(!sink.commissioning_mode());
            assert!(broadcasts.try_recv().is_err());
            radio.release.add_permits(1);
            assert!(!enters(&next(&mut broadcasts).await));
            radio.release.add_permits(1);
            // A refused broadcast does not stop the next window's.
            sink.set_commissioning(10);
            assert!(enters(&next(&mut broadcasts).await));
            radio.release.add_permits(1);
            drop(sink);
            tokio::time::timeout(Duration::from_secs(5), task)
                .await
                .unwrap()
                .unwrap();
            assert!(broadcasts.try_recv().is_err(), "refuse {refuse}");
        }
    }

    /// The frame observer queues an outcome's broadcasts and hands its events to the gateway
    /// without waiting for the radio; the broadcast task sends them in order as the radio
    /// confirms. A full queue drops and counts, and only a closed event channel is an error.
    #[tokio::test]
    async fn outcomes_queue_their_broadcasts_and_never_wait_for_the_radio() {
        let (hub, mut incoming) = crate::radio::events::channel();
        let events = hub.network();
        let sink = Sink::volatile(Uuid::nil(), 8, 0x00124b0000000001, 15);
        let (sent, mut radio_sent) = tokio::sync::mpsc::unbounded_channel();
        let radio = Arc::new(Held {
            sent,
            release: tokio::sync::Semaphore::new(0),
            refuse: false,
        });
        let (observer, queued) = queue();
        let task = tokio::spawn({
            let (radio, windows) = (radio.clone(), sink.commissioning_frames());
            async move { broadcasts(radio.as_ref(), windows, queued).await }
        });
        let left = || Event::Left {
            network: Uuid::nil(),
            ieee: "0x0000000001700001".into(),
        };
        let outcome = Outcome {
            broadcasts: vec![vec![1, 1, PAIRING], vec![1, 2, PAIRING]],
            events: vec![left()],
        };
        tokio::time::timeout(
            Duration::from_millis(500),
            apply(&observer, &events, outcome),
        )
        .await
        .expect("the outcome waited for the radio")
        .unwrap();
        // The event reached the gateway while the first broadcast still waits for the radio.
        assert!(matches!(
            incoming.recv().await.unwrap().event,
            Event::Left { .. }
        ));
        assert_eq!(next(&mut radio_sent).await, [1, 1, PAIRING]);
        assert!(radio_sent.try_recv().is_err());
        radio.release.add_permits(1);
        assert_eq!(next(&mut radio_sent).await, [1, 2, PAIRING]);
        radio.release.add_permits(1);
        // Eleven at once: the queue takes eight, the rest are dropped and counted.
        let burst = Outcome {
            broadcasts: (0..BROADCASTS_QUEUED as u8 + 3)
                .map(|i| vec![i, 3, PAIRING])
                .collect(),
            events: vec![],
        };
        apply(&observer, &events, burst).await.unwrap();
        assert_eq!(
            observer.dropped.load(std::sync::atomic::Ordering::Relaxed),
            3
        );
        for i in 0..BROADCASTS_QUEUED as u8 {
            assert_eq!(next(&mut radio_sent).await, [i, 3, PAIRING]);
            radio.release.add_permits(1);
        }
        assert!(radio_sent.try_recv().is_err());
        // The gateway stopped receiving: the outcome fails, which ends the link.
        drop(incoming);
        let closed = Outcome {
            broadcasts: vec![],
            events: vec![left()],
        };
        assert!(apply(&observer, &events, closed).await.is_err());
        drop((observer, sink));
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn commissioning_pairs_once_and_data_frames_are_checked() {
        let sink = sink();
        let source = 0x0170_0001;
        let commissioning = Frame {
            source,
            level: 0,
            key_type: 0,
            counter: 5,
            command: COMMISSIONING,
            payload: commissioning_payload(source, 100),
            auto_commissioning: false,
            rx_after_tx: false,
            origin: Origin::Proxy {
                address: Some(0x1234),
            },
            link: Link::default(),
        };
        // Outside commissioning mode the frame is dropped.
        assert!(
            sink.receive(commissioning.clone())
                .await
                .unwrap()
                .events
                .is_empty()
        );
        let mode = sink.window(60);
        assert_eq!(mode[2..], [PROXY_COMMISSIONING_MODE, 0x2b, 60, 0]);
        let outcome = sink.receive(commissioning.clone()).await.unwrap();
        let [
            Event::Device {
                descriptor,
                joined: true,
                ..
            },
        ] = outcome.events.as_slice()
        else {
            panic!("device event");
        };
        assert_eq!(descriptor.ieee, "0x0000000001700001");
        // The pairing carries lightweight unicast, the sink address, the counter and key.
        let pairing = &outcome.broadcasts[0];
        assert_eq!(pairing[..3], [SERVER_TO_CLIENT, 1, PAIRING]);
        let options = u32::from_le_bytes([pairing[3], pairing[4], pairing[5], 0]);
        assert_eq!(options & 0x7f, 0x08 | 0x60);
        assert_eq!((options >> 9) & 3, 2);
        assert_eq!((options >> 11) & 7, 4);
        assert_ne!(options & 0xc000, 0);
        assert_eq!(pairing[pairing.len() - 16..], KEY);
        assert_eq!(
            pairing[pairing.len() - 20..pairing.len() - 16],
            100u32.to_le_bytes()
        );
        // A repeated commissioning frame changes nothing.
        assert!(sink.receive(commissioning).await.unwrap().events.is_empty());

        // A tunneled data frame newer than the commissioning counter is an event once.
        let data = |counter: u32| Frame {
            source,
            level: 2,
            key_type: 4,
            counter,
            command: 0x10,
            payload: vec![],
            auto_commissioning: false,
            rx_after_tx: false,
            origin: Origin::Proxy {
                address: Some(0x1234),
            },
            link: Link::default(),
        };
        let events = sink.receive(data(101)).await.unwrap().events;
        let [Event::ClusterCommand { command, .. }] = events.as_slice() else {
            panic!("command event");
        };
        assert_eq!(
            (command.endpoint, command.cluster, command.command),
            (242, 0x21, 0x10)
        );
        assert!(sink.receive(data(101)).await.unwrap().events.is_empty());
        assert!(sink.receive(data(50)).await.unwrap().events.is_empty());
        // Another key type or security level is refused.
        let mut wrong = data(102);
        wrong.key_type = 1;
        assert!(sink.receive(wrong).await.unwrap().events.is_empty());
        // A frame the coordinator heard itself must carry a valid MIC.
        let mut heard = data(103);
        let (_, mic) = seal(&KEY, &heard, true);
        heard.origin = Origin::Direct {
            mic: mic ^ 1,
            key_bit: Some(true),
        };
        assert!(sink.receive(heard.clone()).await.unwrap().events.is_empty());
        // The radio may not report the SecurityKey sub-field; the stored key type's is used.
        heard.origin = Origin::Direct { mic, key_bit: None };
        assert_eq!(sink.receive(heard).await.unwrap().events.len(), 1);
        // Removal sends a RemoveGPD pairing and forgets the key.
        let removal = sink.remove("0x0000000001700001").await.unwrap().unwrap();
        assert_eq!(removal[3] & 0x10, 0x10);
        assert!(!sink.knows("0x0000000001700001"));
        assert!(sink.receive(data(200)).await.unwrap().events.is_empty());
    }

    #[tokio::test]
    async fn without_a_transmit_queue_the_proxy_that_forwarded_a_frame_answers_the_gpd() {
        let sink = sink_answering(false);
        sink.window(60);
        let source = 0x0170_0002;
        // Receives after transmitting: it waits for a Commissioning Reply.
        let mut payload = commissioning_payload(source, 100);
        payload[1] |= 0x02;
        let direct = Frame {
            source,
            level: 0,
            key_type: 0,
            counter: 5,
            command: COMMISSIONING,
            payload,
            auto_commissioning: false,
            rx_after_tx: true,
            origin: Origin::Direct {
                mic: 0,
                key_bit: Some(false),
            },
            link: Link::default(),
        };
        // The coordinator heard it first: it pairs the GPD but cannot answer it.
        let outcome = sink.receive(direct.clone()).await.unwrap();
        assert_eq!(outcome.events.len(), 1);
        assert_eq!(
            outcome.broadcasts.iter().map(|b| b[2]).collect::<Vec<_>>(),
            [PAIRING]
        );
        // The proxy's copy gets the reply through that proxy, once.
        let proxied = Frame {
            origin: Origin::Proxy {
                address: Some(0x1234),
            },
            ..direct
        };
        let outcome = sink.receive(proxied.clone()).await.unwrap();
        let [response] = outcome.broadcasts.as_slice() else {
            panic!("one GP Response");
        };
        assert_eq!(response[2], RESPONSE);
        assert_eq!(response[4..6], 0x1234u16.to_le_bytes());
        assert_eq!(response[11], COMMISSIONING_REPLY);
        assert!(outcome.events.is_empty());
        assert!(sink.receive(proxied).await.unwrap().broadcasts.is_empty());
        // A Channel Request carries no SrcID; only a proxy's copy is answered here, on the
        // channel the GPD listens on next.
        let request = |origin| Frame {
            source: 0,
            level: 0,
            key_type: 0,
            counter: 0x50,
            command: CHANNEL_REQUEST,
            payload: vec![0x44],
            auto_commissioning: false,
            rx_after_tx: true,
            origin,
            link: Link::default(),
        };
        let direct_origin = Origin::Direct {
            mic: 0,
            key_bit: Some(false),
        };
        assert!(
            sink.receive(request(direct_origin))
                .await
                .unwrap()
                .broadcasts
                .is_empty()
        );
        let outcome = sink
            .receive(request(Origin::Proxy {
                address: Some(0x2222),
            }))
            .await
            .unwrap();
        let [response] = outcome.broadcasts.as_slice() else {
            panic!("one GP Response");
        };
        assert_eq!(response[4..7], [0x22, 0x22, 15 - 11]);
        assert_eq!(
            response[11..14],
            [CHANNEL_CONFIGURATION, 1, (15 - 11) | 0x10]
        );
        // A coordinator whose radio transmits GPDFs answers its own copy.
        let answering = sink_answering(true);
        answering.window(60);
        let outcome = answering.receive(request(direct_origin)).await.unwrap();
        assert_eq!(outcome.broadcasts[0][4..6], [0, 0]);
    }

    /// A frame of a commissioned GPD as a proxy forwards it: level 2, individual key.
    fn proxied(source: u32, counter: u32, command: u8) -> Frame {
        Frame {
            source,
            level: 2,
            key_type: 4,
            counter,
            command,
            payload: vec![],
            auto_commissioning: false,
            rx_after_tx: false,
            origin: Origin::Proxy {
                address: Some(0x1234),
            },
            link: Link::default(),
        }
    }
    fn commissioning_frame(source: u32) -> Frame {
        Frame {
            source,
            level: 0,
            key_type: 0,
            counter: 5,
            command: COMMISSIONING,
            payload: commissioning_payload(source, 100),
            auto_commissioning: false,
            rx_after_tx: false,
            origin: Origin::Proxy {
                address: Some(0x1234),
            },
            link: Link::default(),
        }
    }

    #[tokio::test]
    async fn a_change_whose_table_write_fails_leaves_the_table_and_memory_as_they_were() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("network.json");
        let sink = Arc::new(Sink::new(
            Uuid::nil(),
            Some(path.clone()),
            4,
            0x00124b0001abcdef,
            15,
            true,
            BTreeMap::new(),
        ));
        sink.window(60);
        let (first, second) = (0x0170_0001, 0x0170_0002);
        let commissioned = sink.receive(commissioning_frame(first)).await.unwrap();
        assert_eq!(commissioned.events.len(), 1);
        let written = std::fs::read(&path).unwrap();
        // Writes fail from now on: a directory takes the place of their temporary file.
        let blocked = path.with_extension("json.tmp");
        std::fs::create_dir(&blocked).unwrap();
        // A new GPD's commissioning is refused: it stays unpaired.
        assert!(sink.receive(commissioning_frame(second)).await.is_err());
        assert!(!sink.knows("0x0000000001700002"));
        let unpaired = sink.receive(proxied(second, 101, 0x10)).await.unwrap();
        assert!(unpaired.events.is_empty() && unpaired.broadcasts.is_empty());
        // Decommissioning and removing the first GPD are refused: it stays paired.
        assert!(
            sink.receive(proxied(first, 101, DECOMMISSIONING))
                .await
                .is_err()
        );
        assert!(sink.remove("0x0000000001700001").await.is_err());
        assert!(sink.knows("0x0000000001700001"));
        assert_eq!(std::fs::read(&path).unwrap(), written);
        assert_eq!(
            sink.receive(proxied(first, 102, 0x10))
                .await
                .unwrap()
                .events
                .len(),
            1
        );
        // Once writes work again, the GPD's repeated commissioning frame is applied, and so
        // is the first GPD's decommissioning.
        std::fs::remove_dir(&blocked).unwrap();
        let repeated = sink.receive(commissioning_frame(second)).await.unwrap();
        assert_eq!(
            repeated.events.len(),
            1,
            "commissioning applied once writes work"
        );
        assert_eq!(repeated.broadcasts.len(), 1, "one GP Pairing");
        let left = sink
            .receive(proxied(first, 103, DECOMMISSIONING))
            .await
            .unwrap();
        assert!(matches!(left.events.as_slice(), [Event::Left { .. }]));
        // A restart reads the second GPD and not the first.
        let entries = read(&path, 4).unwrap();
        assert_eq!(entries.keys().copied().collect::<Vec<_>>(), [second]);
    }

    #[test]
    fn tables_round_trip_and_reject_invalid_entries() {
        let mut entries = BTreeMap::new();
        entries.insert(
            0x0170_0001,
            Entry {
                device_id: 2,
                level: 2,
                key_type: 4,
                key: Some(Zeroizing::new(KEY)),
                counter: Some(9),
                sequence_capable: true,
                rx_on: false,
                fixed: true,
            },
        );
        let bytes = encode(&entries).unwrap();
        assert!(decode(&bytes, 4).unwrap() == entries);
        assert!(decode(&bytes, 0).is_err());
        let broken = String::from_utf8(bytes.to_vec())
            .unwrap()
            .replace("\"level\":2", "\"level\":1");
        assert!(decode(broken.as_bytes(), 4).is_err());
        let directory = std::env::temp_dir().join(format!("gp-table-{}", Uuid::new_v4()));
        let path = directory.join("n.json");
        assert!(read(&path, 4).unwrap().is_empty());
        write(&path, &bytes).unwrap();
        assert!(read(&path, 4).unwrap() == entries);
        std::fs::remove_dir_all(directory).unwrap();
    }
}
