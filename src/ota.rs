//! Zigbee OTA Upgrade cluster (0x0019) server: image validation, frame codecs and one
//! bounded device-driven transfer job. Independently implemented from the ZCL OTA Upgrade
//! wire format (file header, sub-elements, Query Next Image, Image Block and Upgrade End).
use crate::{
    device_events::{ClusterCommand, CommandReply},
    radio::{Event, events::Sender},
};
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use tokio::{
    sync::{mpsc, oneshot},
    time::{Duration, Instant},
};
use uuid::Uuid;

pub const CLUSTER: u16 = 0x0019;
/// Longest accepted OTA operation: a 1 MiB image at the background block share takes about
/// 70 minutes; slower sleepy devices need more.
pub const TIMEOUT_MAX_MS: u64 = 4 * 60 * 60 * 1000;
const MAGIC: u32 = 0x0BEE_F11E;
const HEADER_VERSION: u16 = 0x0100;
/// Block data per response. Fits every backend's unfragmented APS payload budget.
pub const MAX_BLOCK: usize = 48;
/// Legrand blocks: the size its newer firmware asks for.
const LEGRAND_BLOCK: usize = 64;
/// Bytes of one Image Page request served; a larger page is cut here and the device asks for
/// the rest again, as it does for blocks it missed.
const PAGE_BYTES: u32 = 1024;
/// Most bytes in one Image Block Response for the manufacturer's devices and what the device
/// asked for. Insta (0x117A) and dresden elektronik (0x1135) devices only update with blocks
/// of at most 40 bytes; Legrand (0x1021) devices of newer firmware need the 64-byte blocks
/// they ask for. Behavioral references: zigbee-herdsman
/// 4320ae9432a91414c3fc023a42ad39e7d64e364f, src/controller/helpers/ota.ts,
/// buildImageBlockPayload; zigpy fb63170d520e42c77ecd73e9dfc3061f980fc20d, zigpy/ota/manager.py,
/// _image_block_size_for_manufacturer (facts only, no code copied).
fn block_size(manufacturer: u16, maximum: u8) -> usize {
    let limit = match manufacturer {
        0x117a | 0x1135 => 40,
        0x1021 => LEGRAND_BLOCK,
        _ => MAX_BLOCK,
    };
    limit.min(usize::from(maximum))
}
const MAX_ELEMENTS: usize = 64;
/// One transfer per network uses at most this many block responses per second: a fifth
/// of a conservative 25-frame/s coordinator budget, leaving foreground control the rest.
const BLOCKS_PER_SECOND: u32 = 5;
/// About how long a transfer of an image of `size` bytes takes at the gateway's block rate
/// ([`MAX_BLOCK`] bytes, [`BLOCKS_PER_SECOND`] a second), in whole seconds: a device that asks
/// more slowly, or for smaller blocks, takes longer.
pub fn transfer_seconds(size: u64) -> u64 {
    size.div_ceil(MAX_BLOCK as u64 * u64::from(BLOCKS_PER_SECOND))
}
/// Ask the device to retry after this delay when the background share is spent.
const WAIT_SECONDS: u32 = 1;
/// Image Notify goes out again after the device has been silent this long: before it first
/// asks, and when it stops asking mid-transfer (a sleepy device that slept through its
/// parent's buffer or abandoned the download asks again after a notify).
const RENOTIFY: Duration = Duration::from_secs(60);
/// After Upgrade End the device reboots; await its next query for this long.
const CONFIRM: Duration = Duration::from_secs(600);
/// The job's silence and confirmation periods; tests shorten them.
#[derive(Clone, Copy)]
struct Timers {
    renotify: Duration,
    confirm: Duration,
}
const TIMERS: Timers = Timers {
    renotify: RENOTIFY,
    confirm: CONFIRM,
};

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Image {
    pub manufacturer_code: u16,
    pub image_type: u16,
    pub file_version: u32,
    pub zigbee_stack_version: u16,
    pub header_string: String,
    pub size: u32,
    pub minimum_hardware_version: Option<u16>,
    pub maximum_hardware_version: Option<u16>,
    /// Device-specific image destination; the image applies only to this IEEE address.
    pub destination: Option<String>,
    pub sha256: String,
}

fn u16_at(b: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([b[i], b[i + 1]])
}
fn u32_at(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes(b[i..i + 4].try_into().unwrap())
}

/// Parse the fixed header and return the image description plus the header length.
pub fn parse_header(head: &[u8], file_length: u64) -> Result<(Image, usize)> {
    ensure!(head.len() >= 56, "OTA file shorter than its header");
    ensure!(u32_at(head, 0) == MAGIC, "not a Zigbee OTA file");
    ensure!(
        u16_at(head, 4) == HEADER_VERSION,
        "unsupported OTA header version"
    );
    let length = u16_at(head, 6) as usize;
    let control = u16_at(head, 8);
    ensure!(control & !0x0007 == 0, "unknown OTA header fields");
    let expected = 56
        + if control & 1 != 0 { 1 } else { 0 }
        + if control & 2 != 0 { 8 } else { 0 }
        + if control & 4 != 0 { 4 } else { 0 };
    ensure!(
        length == expected && head.len() >= length,
        "OTA header length mismatch"
    );
    let size = u32_at(head, 52);
    ensure!(
        u64::from(size) == file_length,
        "OTA total image size differs from the file length"
    );
    let header_string = head[20..52]
        .iter()
        .take_while(|b| **b != 0)
        .map(|b| {
            if b.is_ascii_graphic() || *b == b' ' {
                *b as char
            } else {
                '?'
            }
        })
        .collect();
    let mut at = 56;
    if control & 1 != 0 {
        at += 1;
    }
    let destination = (control & 2 != 0).then(|| {
        let mut ieee = [0u8; 8];
        ieee.copy_from_slice(&head[at..at + 8]);
        ieee.reverse();
        at += 8;
        format!("0x{}", hex::encode(ieee))
    });
    let (minimum, maximum) = if control & 4 != 0 {
        let range = (u16_at(head, at), u16_at(head, at + 2));
        ensure!(range.0 <= range.1, "invalid OTA hardware range");
        (Some(range.0), Some(range.1))
    } else {
        (None, None)
    };
    Ok((
        Image {
            manufacturer_code: u16_at(head, 10),
            image_type: u16_at(head, 12),
            file_version: u32_at(head, 14),
            zigbee_stack_version: u16_at(head, 18),
            header_string,
            size,
            minimum_hardware_version: minimum,
            maximum_hardware_version: maximum,
            destination,
            sha256: String::new(),
        },
        length,
    ))
}

/// Validate a staged image on the blocking pool: header, exact sub-element tiling with at
/// least one upgrade image, and the staged length/digest. Returns the open file for
/// positioned block reads, so the validated bytes are the bytes served.
pub fn validate(path: &Path, length: u64, sha256: &str) -> Result<(Image, std::fs::File)> {
    use sha2::{Digest, Sha256};
    use std::io::{Read, Seek, SeekFrom};
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = options.open(path).context("staged OTA image unavailable")?;
    let stat = file.metadata()?;
    ensure!(
        stat.is_file() && stat.len() == length,
        "staged OTA image length changed"
    );
    let mut head = vec![0; length.min(69) as usize];
    file.read_exact(&mut head)?;
    let (mut image, header) = parse_header(&head, length)?;
    elements(&mut file, header as u64, length)?;
    file.seek(SeekFrom::Start(0))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    let digest = hex::encode(hasher.finalize());
    ensure!(digest == sha256, "staged OTA image digest changed");
    image.sha256 = digest;
    Ok((image, file))
}

/// The sub-elements from `start` (after the header) tile the file exactly to `end`, at most
/// `MAX_ELEMENTS` of them, and one is a non-empty upgrade image. Reads six bytes per element.
pub(crate) fn elements(file: &mut std::fs::File, start: u64, end: u64) -> Result<()> {
    use std::io::{Read, Seek, SeekFrom};
    let mut at = start;
    let mut upgrade = false;
    for _ in 0..MAX_ELEMENTS {
        if at == end {
            break;
        }
        ensure!(end - at >= 6, "truncated OTA sub-element");
        file.seek(SeekFrom::Start(at))?;
        let mut element = [0u8; 6];
        file.read_exact(&mut element)?;
        let tag = u16_at(&element, 0);
        let size = u64::from(u32_at(&element, 2));
        ensure!(size <= end - at - 6, "OTA sub-element exceeds the file");
        upgrade |= tag == 0 && size > 0;
        at += 6 + size;
    }
    ensure!(at == end, "OTA sub-elements do not tile the file");
    ensure!(upgrade, "OTA file has no upgrade image");
    Ok(())
}

/// Validate an in-memory data image (device settings delivered through the OTA transfer,
/// such as the W600 weekly schedule): header and exact sub-element tiling; it carries no
/// firmware upgrade image.
pub fn validate_data(bytes: &[u8]) -> Result<Image> {
    use sha2::{Digest, Sha256};
    let length = bytes.len() as u64;
    let (mut image, header) = parse_header(bytes, length)?;
    let mut at = header;
    for _ in 0..MAX_ELEMENTS {
        if at == bytes.len() {
            break;
        }
        ensure!(bytes.len() - at >= 6, "truncated OTA sub-element");
        let size = u32_at(bytes, at + 2) as usize;
        ensure!(
            size <= bytes.len() - at - 6,
            "OTA sub-element exceeds the image"
        );
        at += 6 + size;
    }
    ensure!(at == bytes.len(), "OTA sub-elements do not tile the image");
    image.sha256 = hex::encode(Sha256::digest(bytes));
    Ok(image)
}
/// Where served blocks come from: a validated staged file or an in-memory data image.
enum Source {
    File(std::sync::Arc<std::fs::File>),
    Memory(std::sync::Arc<[u8]>),
}
impl Source {
    /// `length` bytes from `offset`, inside the validated image.
    async fn read(&self, offset: u32, length: usize) -> Result<Vec<u8>> {
        Ok(match self {
            Self::Memory(bytes) => {
                let offset = offset as usize;
                bytes[offset..offset + length].to_vec()
            }
            Self::File(file) => {
                let file = file.clone();
                tokio::task::spawn_blocking(move || read_at(&file, offset.into(), length)).await??
            }
        })
    }
}

fn read_at(file: &std::fs::File, offset: u64, length: usize) -> Result<Vec<u8>> {
    let mut bytes = vec![0; length];
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileExt;
        file.read_exact_at(&mut bytes, offset)?;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileExt;
        let mut done = 0;
        while done < length {
            let read = file.seek_read(&mut bytes[done..], offset + done as u64)?;
            ensure!(read > 0, "OTA image ended early");
            done += read;
        }
    }
    Ok(bytes)
}

/// Device-reported identity from Query Next Image (0x01).
pub struct Query {
    pub manufacturer_code: u16,
    pub image_type: u16,
    pub file_version: u32,
    pub hardware_version: Option<u16>,
}
pub fn parse_query(p: &[u8]) -> Result<Query> {
    ensure!(p.len() >= 9, "short Query Next Image request");
    let hardware = p[0] & 1 != 0;
    ensure!(
        p.len() == if hardware { 11 } else { 9 },
        "invalid Query Next Image length"
    );
    Ok(Query {
        manufacturer_code: u16_at(p, 1),
        image_type: u16_at(p, 3),
        file_version: u32_at(p, 5),
        hardware_version: hardware.then(|| u16_at(p, 9)),
    })
}
pub struct Block {
    pub manufacturer_code: u16,
    pub image_type: u16,
    pub file_version: u32,
    pub offset: u32,
    pub maximum: u8,
}
pub fn parse_block(p: &[u8]) -> Result<Block> {
    ensure!(p.len() >= 14, "short Image Block request");
    let expected = 14 + if p[0] & 1 != 0 { 8 } else { 0 } + if p[0] & 2 != 0 { 2 } else { 0 };
    ensure!(p.len() == expected, "invalid Image Block request length");
    Ok(Block {
        manufacturer_code: u16_at(p, 1),
        image_type: u16_at(p, 3),
        file_version: u32_at(p, 5),
        offset: u32_at(p, 9),
        maximum: p[13],
    })
}
/// Image Page Request (0x04): the device asks for `page_size` bytes from `offset`, sent as
/// Image Block Responses at least `spacing` milliseconds apart.
pub struct Page {
    pub manufacturer_code: u16,
    pub image_type: u16,
    pub file_version: u32,
    pub offset: u32,
    pub maximum: u8,
    pub page_size: u16,
    pub spacing: u16,
}
pub fn parse_page(p: &[u8]) -> Result<Page> {
    ensure!(p.len() >= 18, "short Image Page request");
    let expected = 18 + if p[0] & 1 != 0 { 8 } else { 0 };
    ensure!(p.len() == expected, "invalid Image Page request length");
    Ok(Page {
        manufacturer_code: u16_at(p, 1),
        image_type: u16_at(p, 3),
        file_version: u32_at(p, 5),
        offset: u32_at(p, 9),
        maximum: p[13],
        page_size: u16_at(p, 14),
        spacing: u16_at(p, 16),
    })
}
pub struct End {
    pub status: u8,
    pub manufacturer_code: u16,
    pub image_type: u16,
    pub file_version: u32,
}
pub fn parse_end(p: &[u8]) -> Result<End> {
    ensure!(p.len() == 9, "invalid Upgrade End request length");
    Ok(End {
        status: p[0],
        manufacturer_code: u16_at(p, 1),
        image_type: u16_at(p, 3),
        file_version: u32_at(p, 5),
    })
}
fn identity(image: &Image) -> Vec<u8> {
    let mut out = image.manufacturer_code.to_le_bytes().to_vec();
    out.extend(image.image_type.to_le_bytes());
    out.extend(image.file_version.to_le_bytes());
    out
}
fn frame(command: u8, payload: Vec<u8>) -> CommandReply {
    CommandReply::Frame { command, payload }
}
pub fn query_response(image: Option<&Image>) -> CommandReply {
    match image {
        Some(image) => {
            let mut p = vec![0x00];
            p.extend(identity(image));
            p.extend(image.size.to_le_bytes());
            frame(0x02, p)
        }
        // NO_IMAGE_AVAILABLE
        None => frame(0x02, vec![0x98]),
    }
}
/// The payload of a successful Image Block Response.
fn block_payload(image: &Image, offset: u32, data: &[u8]) -> Vec<u8> {
    let mut p = vec![0x00];
    p.extend(identity(image));
    p.extend(offset.to_le_bytes());
    p.push(data.len() as u8);
    p.extend(data);
    p
}
pub fn block_response(image: &Image, offset: u32, data: &[u8]) -> CommandReply {
    frame(0x05, block_payload(image, offset, data))
}
/// WAIT_FOR_DATA with a relative request time (current time zero) and minimum block period.
pub fn wait_response(seconds: u32) -> CommandReply {
    let mut p = vec![0x97];
    p.extend(0u32.to_le_bytes());
    p.extend(seconds.to_le_bytes());
    p.extend((1000 / BLOCKS_PER_SECOND as u16).to_le_bytes());
    frame(0x05, p)
}
pub fn abort_response() -> CommandReply {
    frame(0x05, vec![0x95])
}
/// Upgrade End Response with current and upgrade time zero: apply immediately.
pub fn end_response(image: &Image) -> CommandReply {
    let mut p = identity(image);
    p.extend([0; 8]);
    frame(0x07, p)
}
/// The radio command arguments for the rest of an Image Page.
pub fn page_arguments_json(sequence: u8, spacing_ms: u16, blocks: &[Vec<u8>]) -> Value {
    json!({"sequence":sequence,"spacing_ms":spacing_ms,
        "blocks":blocks.iter().map(hex::encode).collect::<Vec<_>>()})
}
/// Read them back: the sequence, the spacing and the Image Block Response payloads, each a
/// successful block of at most 255 data bytes.
pub fn page_arguments(arguments: &Value) -> Result<(u8, Duration, Vec<Vec<u8>>)> {
    let sequence = arguments["sequence"]
        .as_u64()
        .and_then(|v| u8::try_from(v).ok())
        .context("page sequence")?;
    let spacing = arguments["spacing_ms"]
        .as_u64()
        .filter(|v| (1..=u64::from(u16::MAX)).contains(v))
        .context("page spacing")?;
    let blocks = arguments["blocks"]
        .as_array()
        .filter(|b| !b.is_empty() && b.len() <= PAGE_BYTES as usize)
        .context("page blocks")?
        .iter()
        .map(|b| {
            let bytes = hex::decode(b.as_str().context("page block")?)?;
            ensure!(
                bytes.len() >= 14 && bytes[0] == 0 && bytes.len() == 14 + bytes[13] as usize,
                "invalid page block"
            );
            Ok(bytes)
        })
        .collect::<Result<Vec<_>>>()?;
    Ok((sequence, Duration::from_millis(spacing), blocks))
}
/// Image Notify payload (server-to-client command 0x00): jitter only, query jitter 100.
pub fn notify_payload() -> Vec<u8> {
    vec![0x00, 100]
}

/// Longest fast polling a Poll Control check-in answer asks for while an update waits for
/// its device or transfers: long enough for the device to collect the Image Notify sent
/// right after its check-in and to start asking, short enough that a lost Fast Poll Stop
/// costs little battery. Never longer than the update has left.
pub const FAST_POLL: Duration = Duration::from_secs(30);
/// The internal radio action that sends Fast Poll Stop to the device of a finished update.
pub const FAST_POLL_STOP: &str = "device.poll_control.stop";
/// The device a network's firmware update asks to poll fast at its check-ins, and the
/// update's deadline. The gateway sets it while the update waits for the device or
/// transfers; the network's radio session reads it when a check-in arrives and answers at
/// once, without waiting for the gateway.
#[derive(Default)]
pub struct FastPoll(std::sync::Mutex<Option<(String, Instant)>>);
impl FastPoll {
    pub fn set(&self, target: Option<(String, Instant)>) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = target;
    }
    /// The Check-in Response payload for `ieee` at `now`: start fast polling, and the fast
    /// poll timeout in quarter-seconds (at most [`FAST_POLL`] and the update's time left).
    /// Any other device, or no update, gets "do not start fast polling".
    pub fn check_in_response(&self, ieee: &str, now: Instant) -> [u8; 3] {
        let target = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let quarters = target
            .as_ref()
            .filter(|(device, _)| device.eq_ignore_ascii_case(ieee))
            .map_or(0, |(_, deadline)| {
                (deadline
                    .saturating_duration_since(now)
                    .min(FAST_POLL)
                    .as_millis()
                    / 250) as u16
            });
        let [low, high] = quarters.to_le_bytes();
        [u8::from(quarters > 0), low, high]
    }
}

pub struct Job {
    pub id: Uuid,
    pub network: Uuid,
    pub ieee: String,
    pub path: PathBuf,
    pub length: u64,
    pub sha256: String,
    pub allow_downgrade: bool,
    /// An in-memory data image instead of the staged file: any device version may take it,
    /// and the device's successful Upgrade End completes the transfer (it does not restart
    /// with a new firmware version).
    pub data: Option<std::sync::Arc<[u8]>>,
    pub deadline: Instant,
    pub events: Sender,
    /// Pins the staged image against expiry cleanup for the job's lifetime.
    pub lease: Box<dyn Send + Sync>,
}
pub enum Message {
    Command {
        command: ClusterCommand,
        reply: oneshot::Sender<CommandReply>,
    },
    /// Stop before the device is told to apply the image; `false` once it was.
    Cancel { reply: oneshot::Sender<bool> },
}
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum Update {
    /// Image validated; the actor sends Image Notify.
    Validated { image: Image },
    /// Ask the actor to send Image Notify again.
    Notify,
    Finished {
        status: String,
        result: Value,
        error: Option<Value>,
    },
    /// An index image was downloaded, verified and staged; the ordinary transfer follows.
    Staged { artifact: Value, provenance: Value },
    /// The rest of an Image Page: Image Block Response payloads the actor sends through the
    /// radio queue under the request's sequence number, `spacing_ms` apart.
    Page {
        sequence: u8,
        spacing_ms: u16,
        blocks: Vec<Vec<u8>>,
    },
    /// A firmware check finished its index lookup.
    Checked { report: crate::ota_index::Report },
}
impl Update {
    /// Owned bytes, for the coordinator event budget.
    pub fn cost(&self) -> usize {
        match self {
            Self::Checked { report } => 2048 + report.cost(),
            Self::Staged {
                artifact,
                provenance,
            } => {
                2048 + crate::app::scheduling::value_cost(artifact)
                    + crate::app::scheduling::value_cost(provenance)
            }
            Self::Page { blocks, .. } => {
                2048 + blocks
                    .iter()
                    .map(|b| b.capacity() + std::mem::size_of::<Vec<u8>>())
                    .sum::<usize>()
            }
            _ => 2048,
        }
    }
}
fn error(code: &str, message: &str) -> Option<Value> {
    Some(json!({"code":code,"message":message}))
}

/// `previous` is the device-reported version; a resumed transfer may not have reported it.
enum Phase {
    Waiting,
    Transferring {
        previous: Option<u32>,
    },
    Confirming {
        previous: Option<u32>,
        since: Instant,
    },
}
/// What the device asked for and was sent, for its outcome: how far it got, which data it
/// asked for again after missing it, and when it last asked.
#[derive(Default)]
struct Transfer {
    /// The furthest image byte served.
    bytes: u64,
    /// Image Block Responses with data, in answer to Image Block Requests.
    blocks: u32,
    /// Of those, blocks whose data had already been served: the device missed it.
    repeated_blocks: u32,
    /// Image Page Requests answered with data, and the blocks of those pages (the first one
    /// and the rest offered to the radio queue).
    pages: u32,
    page_blocks: u32,
    /// WAIT_FOR_DATA answers.
    waits: u32,
    last_request_at: Option<chrono::DateTime<chrono::Utc>>,
}
impl Transfer {
    fn json(&self, size: u32) -> Value {
        json!({"sent_bytes":self.bytes,"image_size":size,"blocks":self.blocks,
            "repeated_blocks":self.repeated_blocks,"pages":self.pages,"page_blocks":self.page_blocks,
            "waits":self.waits,"last_request_at":self.last_request_at.map(|at| at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))})
    }
    /// Count data served from `offset`; returns the furthest byte served so far.
    fn served(&mut self, offset: u32, length: usize) -> u64 {
        self.bytes = self.bytes.max(u64::from(offset) + length as u64);
        self.bytes
    }
}
struct Budget {
    tokens: u32,
    refill: Instant,
}
impl Budget {
    fn take(&mut self) -> bool {
        let now = Instant::now();
        if now >= self.refill {
            self.tokens = BLOCKS_PER_SECOND;
            self.refill = now + Duration::from_secs(1);
        }
        if self.tokens == 0 {
            return false;
        }
        self.tokens -= 1;
        true
    }
}

/// One device-driven transfer. The device chooses offsets; the job serves exactly the
/// validated bytes, rate-limited, and reports a terminal outcome once.
pub async fn run(job: Job, requests: mpsc::Receiver<Message>) {
    run_with(job, requests, TIMERS).await;
}
async fn run_with(job: Job, mut requests: mpsc::Receiver<Message>, timers: Timers) {
    let events = job.events.clone();
    let (id, network) = (job.id, job.network);
    let (status, result, error) = execute(job, &mut requests, timers)
        .await
        .unwrap_or_else(|e| {
            (
                "failed".into(),
                Value::Null,
                error("ota_failed", &format!("{e:#}")),
            )
        });
    let _ = events
        .send(Event::Ota {
            network,
            id,
            update: Update::Finished {
                status,
                result,
                error,
            },
        })
        .await;
}

type Outcome = (String, Value, Option<Value>);

async fn execute(
    job: Job,
    requests: &mut mpsc::Receiver<Message>,
    timers: Timers,
) -> Result<Outcome> {
    let data_image = job.data.is_some();
    let validated = match job.data.clone() {
        Some(bytes) => validate_data(&bytes).map(|image| (image, Source::Memory(bytes))),
        None => {
            let (path, length, sha256) = (job.path.clone(), job.length, job.sha256.clone());
            tokio::task::spawn_blocking(move || validate(&path, length, &sha256))
                .await?
                .map(|(image, file)| (image, Source::File(std::sync::Arc::new(file))))
        }
    };
    let (image, source) = match validated {
        Ok(v) => v,
        Err(e) => {
            return Ok((
                "failed".into(),
                Value::Null,
                error("image_invalid", &format!("{e:#}")),
            ));
        }
    };
    if image
        .destination
        .as_ref()
        .is_some_and(|d| !d.eq_ignore_ascii_case(&job.ieee))
    {
        return Ok((
            "failed".into(),
            json!({"image":image}),
            error(
                "image_not_applicable",
                "The image is addressed to a different device.",
            ),
        ));
    }
    send(
        &job,
        Update::Validated {
            image: image.clone(),
        },
    )
    .await?;
    progress(&job, "waiting_for_device", 0).await;
    let mut phase = Phase::Waiting;
    let mut budget = Budget {
        tokens: BLOCKS_PER_SECOND,
        refill: Instant::now(),
    };
    let mut transfer = Transfer::default();
    let mut reported = 0u16;
    let mut renotify = Instant::now() + timers.renotify;
    // Until then the rest of the last Image Page is still being sent.
    let mut page_until = Instant::now();
    let base = |previous: Option<u32>, transfer: &Transfer| json!({"image":image,"previous_file_version":previous,"transfer":transfer.json(image.size)});
    loop {
        let wake = match phase {
            Phase::Confirming { since, .. } => (since + timers.confirm).min(renotify),
            _ => renotify,
        }
        .min(job.deadline);
        let message = tokio::select! {
            m = requests.recv() => Some(m.context("OTA job channel closed")?),
            _ = tokio::time::sleep_until(wake) => None,
        };
        let now = Instant::now();
        if let Some(Message::Cancel { reply }) = message {
            // Ordered with the device's requests: an image already accepted for applying
            // cannot be withdrawn, so the outcome stays with version confirmation.
            let previous = match phase {
                Phase::Confirming { .. } => {
                    let _ = reply.send(false);
                    continue;
                }
                Phase::Waiting => None,
                Phase::Transferring { previous } => previous,
            };
            let _ = reply.send(true);
            return Ok((
                "cancelled".into(),
                base(previous, &transfer),
                error(
                    "cancelled",
                    "Cancelled before the device applied the image; its next block request is answered with ABORT.",
                ),
            ));
        }
        let Some(Message::Command { command, reply }) = message else {
            if now >= job.deadline {
                return Ok(match phase {
                    Phase::Waiting => (
                        "failed".into(),
                        json!({"image":image}),
                        error(
                            "device_not_responding",
                            "The device did not query the offered image before the deadline.",
                        ),
                    ),
                    Phase::Transferring { previous } => (
                        "unknown".into(),
                        base(previous, &transfer),
                        error(
                            "transfer_interrupted",
                            &format!(
                                "The transfer did not finish before the deadline, after {} of {} bytes were sent; the device may resume with a fresh request.",
                                transfer.bytes, image.size
                            ),
                        ),
                    ),
                    Phase::Confirming { previous, .. } => (
                        "unknown".into(),
                        base(previous, &transfer),
                        error(
                            "upgrade_unconfirmed",
                            "The device accepted the image but did not report the new version before the deadline.",
                        ),
                    ),
                });
            }
            if let Phase::Confirming { previous, since } = phase
                && now >= since + timers.confirm
            {
                return Ok((
                    "unknown".into(),
                    base(previous, &transfer),
                    error(
                        "upgrade_unconfirmed",
                        "The device accepted the image but did not report the new version.",
                    ),
                ));
            }
            // The device has been silent since the last notify or request: before it first
            // asks, after it stopped asking mid-transfer, or after it restarted with the image.
            if now >= renotify {
                renotify = now + timers.renotify;
                send(&job, Update::Notify).await?;
            }
            continue;
        };
        if !command.ieee.eq_ignore_ascii_case(&job.ieee) || command.server_to_client {
            let _ = reply.send(CommandReply::Status(0x81));
            continue;
        }
        // The device is awake and asking; a notify follows only after it falls silent again.
        transfer.last_request_at = Some(chrono::Utc::now());
        if !matches!(phase, Phase::Confirming { .. }) {
            renotify = now + timers.renotify;
        }
        match command.command {
            0x01 => {
                let Ok(query) = parse_query(&command.payload) else {
                    let _ = reply.send(CommandReply::Status(0x80));
                    continue;
                };
                if let Phase::Confirming { previous, .. } = phase {
                    let _ = reply.send(query_response(None));
                    let mut result = base(previous, &transfer);
                    result["file_version"] = json!(query.file_version);
                    return Ok(if query.file_version == image.file_version {
                        result["confirmation"] = json!("device_query");
                        ("succeeded".into(), result, None)
                    } else {
                        (
                            "failed".into(),
                            result,
                            error(
                                "upgrade_not_applied",
                                "The device restarted with a different firmware version.",
                            ),
                        )
                    });
                }
                let applicable = query.manufacturer_code == image.manufacturer_code
                    && query.image_type == image.image_type
                    && query.hardware_version.is_none_or(|hw| {
                        image.minimum_hardware_version.is_none_or(|m| hw >= m)
                            && image.maximum_hardware_version.is_none_or(|m| hw <= m)
                    });
                let version = if data_image {
                    None
                } else if query.file_version == image.file_version {
                    Some((
                        "already_current",
                        "The device already runs this image version.",
                    ))
                } else if query.file_version > image.file_version && !job.allow_downgrade {
                    Some((
                        "downgrade_refused",
                        "The image is older than the device firmware; downgrade was not requested.",
                    ))
                } else {
                    None
                };
                if !applicable || version.is_some() {
                    let _ = reply.send(query_response(None));
                    let (code, message) = version.unwrap_or((
                        "image_not_applicable",
                        "The device's manufacturer, image type or hardware version does not match the image.",
                    ));
                    return Ok((
                        "failed".into(),
                        json!({"image":image,"device_file_version":query.file_version}),
                        error(code, message),
                    ));
                }
                let _ = reply.send(query_response(Some(&image)));
                if !matches!(phase, Phase::Transferring { .. }) {
                    phase = Phase::Transferring {
                        previous: Some(query.file_version),
                    };
                    progress(&job, "transferring", 0).await;
                }
            }
            0x03 => {
                let Ok(block) = parse_block(&command.payload) else {
                    let _ = reply.send(CommandReply::Status(0x80));
                    continue;
                };
                if matches!(phase, Phase::Confirming { .. }) {
                    let _ = reply.send(abort_response());
                    continue;
                }
                if block.manufacturer_code != image.manufacturer_code
                    || block.image_type != image.image_type
                    || block.file_version != image.file_version
                    || block.offset >= image.size
                    || block.maximum == 0
                {
                    let _ = reply.send(abort_response());
                    continue;
                }
                if !budget.take() {
                    transfer.waits += 1;
                    let _ = reply.send(wait_response(WAIT_SECONDS));
                    continue;
                }
                let size = block_size(image.manufacturer_code, block.maximum)
                    .min((image.size - block.offset) as usize);
                let data = source.read(block.offset, size).await?;
                let _ = reply.send(block_response(&image, block.offset, &data));
                // A device resuming a matching image after interruption continues here.
                if matches!(phase, Phase::Waiting) {
                    phase = Phase::Transferring { previous: None };
                }
                transfer.blocks += 1;
                if u64::from(block.offset) < transfer.bytes {
                    transfer.repeated_blocks += 1;
                }
                let served = transfer.served(block.offset, size);
                let permille = (served * 1000 / u64::from(image.size)) as u16;
                if permille >= reported + 20 || permille == 1000 {
                    reported = permille;
                    progress(&job, "transferring", permille).await;
                }
            }
            0x04 => {
                let Ok(page) = parse_page(&command.payload) else {
                    let _ = reply.send(CommandReply::Status(0x80));
                    continue;
                };
                if matches!(phase, Phase::Confirming { .. })
                    || page.manufacturer_code != image.manufacturer_code
                    || page.image_type != image.image_type
                    || page.file_version != image.file_version
                    || page.offset >= image.size
                    || page.maximum == 0
                    || page.page_size == 0
                {
                    let _ = reply.send(abort_response());
                    continue;
                }
                // One page at a time, inside the same background share as single blocks.
                if now < page_until || !budget.take() {
                    transfer.waits += 1;
                    let _ = reply.send(wait_response(WAIT_SECONDS));
                    continue;
                }
                let end = (image.size - page.offset)
                    .min(u32::from(page.page_size))
                    .min(PAGE_BYTES);
                let data = source.read(page.offset, end as usize).await?;
                let size = block_size(image.manufacturer_code, page.maximum);
                let mut blocks = data.chunks(size).enumerate().map(|(i, piece)| {
                    block_payload(&image, page.offset + (i * size) as u32, piece)
                });
                // The first block answers the request; the rest follow through the radio queue.
                if let Some(first) = blocks.next() {
                    let _ = reply.send(frame(0x05, first));
                }
                let rest: Vec<Vec<u8>> = blocks.collect();
                transfer.pages += 1;
                transfer.page_blocks += 1 + rest.len() as u32;
                let spacing = page.spacing.max(1000 / BLOCKS_PER_SECOND as u16);
                page_until = now + Duration::from_millis(u64::from(spacing) * rest.len() as u64);
                if !rest.is_empty() {
                    send(
                        &job,
                        Update::Page {
                            sequence: command.sequence,
                            spacing_ms: spacing,
                            blocks: rest,
                        },
                    )
                    .await?;
                }
                if matches!(phase, Phase::Waiting) {
                    phase = Phase::Transferring { previous: None };
                }
                let served = transfer.served(page.offset, end as usize);
                let permille = (served * 1000 / u64::from(image.size)) as u16;
                if permille >= reported + 20 || permille == 1000 {
                    reported = permille;
                    progress(&job, "transferring", permille).await;
                }
            }
            0x06 => {
                let Ok(end) = parse_end(&command.payload) else {
                    let _ = reply.send(CommandReply::Status(0x80));
                    continue;
                };
                let previous = match phase {
                    Phase::Transferring { previous } | Phase::Confirming { previous, .. } => {
                        previous
                    }
                    Phase::Waiting => {
                        let _ = reply.send(CommandReply::Status(0x01));
                        continue;
                    }
                };
                if end.status != 0 {
                    let _ = reply.send(CommandReply::Status(0x00));
                    let mut result = base(previous, &transfer);
                    result["device_status"] = json!(end.status);
                    return Ok((
                        "failed".into(),
                        result,
                        error(
                            "device_rejected_image",
                            "The device reported that the transferred image is invalid or could not be applied.",
                        ),
                    ));
                }
                if end.manufacturer_code != image.manufacturer_code
                    || end.image_type != image.image_type
                    || end.file_version != image.file_version
                {
                    let _ = reply.send(CommandReply::Status(0x01));
                    continue;
                }
                let _ = reply.send(end_response(&image));
                if data_image {
                    let mut result = base(previous, &transfer);
                    result["confirmation"] = json!("upgrade_end");
                    result["outcome"] = json!("delivered");
                    return Ok(("succeeded".into(), result, None));
                }
                phase = Phase::Confirming {
                    previous,
                    since: Instant::now(),
                };
                renotify = Instant::now() + Duration::from_secs(30);
                progress(&job, "confirming_version", 1000).await;
            }
            _ => {
                let _ = reply.send(CommandReply::Status(0x81));
            }
        }
    }
}
async fn send(job: &Job, update: Update) -> Result<()> {
    job.events
        .send(Event::Ota {
            network: job.network,
            id: job.id,
            update,
        })
        .await
}
async fn progress(job: &Job, stage: &str, permille: u16) {
    let _ = job
        .events
        .send(Event::Progress {
            id: job.id,
            progress: crate::model::Progress {
                stage: stage.into(),
                completed: permille,
                total: 1000,
            },
        })
        .await;
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Build a minimal valid OTA file for tests and fixtures.
    pub fn image(manufacturer: u16, kind: u16, version: u32, payload: &[u8]) -> Vec<u8> {
        let mut out = MAGIC.to_le_bytes().to_vec();
        out.extend(HEADER_VERSION.to_le_bytes());
        out.extend(56u16.to_le_bytes());
        out.extend(0u16.to_le_bytes());
        out.extend(manufacturer.to_le_bytes());
        out.extend(kind.to_le_bytes());
        out.extend(version.to_le_bytes());
        out.extend(2u16.to_le_bytes());
        let mut name = [0u8; 32];
        name[..10].copy_from_slice(b"zeesm test");
        out.extend(name);
        let total = 56 + 6 + payload.len() as u32;
        out.extend(total.to_le_bytes());
        out.extend(0u16.to_le_bytes());
        out.extend((payload.len() as u32).to_le_bytes());
        out.extend(payload);
        out
    }

    #[test]
    fn header_parsing_rejects_corruption_and_reads_identity() {
        let bytes = image(0x1234, 0x5678, 0x0100_0002, &[7; 100]);
        let (image, length) = parse_header(&bytes, bytes.len() as u64).unwrap();
        assert_eq!(length, 56);
        assert_eq!(image.manufacturer_code, 0x1234);
        assert_eq!(image.image_type, 0x5678);
        assert_eq!(image.file_version, 0x0100_0002);
        assert_eq!(image.header_string, "zeesm test");
        assert!(parse_header(&bytes, bytes.len() as u64 + 1).is_err());
        let mut bad = bytes.clone();
        bad[0] ^= 1;
        assert!(parse_header(&bad, bad.len() as u64).is_err());
        let mut fields = bytes.clone();
        fields[8] = 0x08;
        assert!(parse_header(&fields, fields.len() as u64).is_err());
    }

    #[test]
    fn validation_requires_tiled_elements_upgrade_image_and_digest() {
        use sha2::{Digest, Sha256};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("image.ota");
        let bytes = image(1, 2, 3, &[9; 70]);
        std::fs::write(&path, &bytes).unwrap();
        let digest = hex::encode(Sha256::digest(&bytes));
        let (image_info, file) = validate(&path, bytes.len() as u64, &digest).unwrap();
        assert_eq!(image_info.sha256, digest);
        assert_eq!(read_at(&file, 60, 10).unwrap(), bytes[60..70]);
        assert!(validate(&path, bytes.len() as u64, &"0".repeat(64)).is_err());
        let mut truncated = bytes.clone();
        let declared = truncated.len() as u32 - 1;
        truncated.pop();
        truncated[52..56].copy_from_slice(&declared.to_le_bytes());
        std::fs::write(&path, &truncated).unwrap();
        let digest = hex::encode(Sha256::digest(&truncated));
        assert!(validate(&path, truncated.len() as u64, &digest).is_err());
    }

    #[test]
    fn data_images_need_no_upgrade_element() {
        let mut bytes = image(0x115f, 0x1400, 0x100, b"SCH2\x00");
        // Tag 0xF006 instead of an upgrade image.
        bytes[56..58].copy_from_slice(&0xf006u16.to_le_bytes());
        let parsed = validate_data(&bytes).unwrap();
        assert_eq!(
            (parsed.manufacturer_code, parsed.image_type),
            (0x115f, 0x1400)
        );
        bytes.push(0);
        assert!(validate_data(&bytes).is_err());
    }

    #[test]
    fn a_transfer_takes_its_size_at_five_blocks_of_48_bytes_a_second() {
        assert_eq!(transfer_seconds(0), 0);
        assert_eq!(transfer_seconds(1), 1);
        assert_eq!(transfer_seconds(240), 1);
        assert_eq!(transfer_seconds(241), 2);
        // A 300 kB light image: about 21 minutes.
        assert_eq!(transfer_seconds(300_000), 1250);
    }
    #[test]
    fn block_sizes_follow_the_manufacturer_quirks_and_the_request() {
        assert_eq!(block_size(0x117a, 64), 40);
        assert_eq!(block_size(0x1135, 64), 40);
        assert_eq!(block_size(0x1234, 64), MAX_BLOCK);
        // Legrand's newer firmware asks for and needs 64-byte blocks, never more.
        assert_eq!(block_size(0x1021, 64), 64);
        assert_eq!(block_size(0x1021, 200), 64);
        // The device's own maximum always bounds the block.
        assert_eq!(block_size(0x1021, 12), 12);
        assert_eq!(block_size(0x1234, 32), 32);
    }

    #[test]
    fn page_arguments_carry_whole_successful_blocks() {
        let image = Image {
            manufacturer_code: 1,
            image_type: 2,
            file_version: 3,
            zigbee_stack_version: 2,
            header_string: String::new(),
            size: 200,
            minimum_hardware_version: None,
            maximum_hardware_version: None,
            destination: None,
            sha256: String::new(),
        };
        let blocks = vec![
            block_payload(&image, 48, &[7; 48]),
            block_payload(&image, 96, &[8; 4]),
        ];
        let (sequence, spacing, decoded) =
            page_arguments(&page_arguments_json(9, 200, &blocks)).unwrap();
        assert_eq!((sequence, spacing), (9, Duration::from_millis(200)));
        assert_eq!(decoded, blocks);
        // A truncated block, a zero spacing or no blocks are refused.
        let mut cut = page_arguments_json(9, 200, &blocks);
        cut["blocks"][1] = json!(hex::encode(&blocks[1][..15]));
        assert!(page_arguments(&cut).is_err());
        assert!(page_arguments(&page_arguments_json(9, 0, &blocks)).is_err());
        assert!(page_arguments(&page_arguments_json(9, 200, &[])).is_err());
    }

    #[test]
    fn image_page_requests_parse_with_and_without_the_node_address() {
        let mut p = vec![0];
        p.extend(1u16.to_le_bytes());
        p.extend(2u16.to_le_bytes());
        p.extend(3u32.to_le_bytes());
        p.extend(128u32.to_le_bytes());
        p.push(48);
        p.extend(256u16.to_le_bytes());
        p.extend(50u16.to_le_bytes());
        let page = parse_page(&p).unwrap();
        assert_eq!(
            (page.offset, page.maximum, page.page_size, page.spacing),
            (128, 48, 256, 50)
        );
        assert!(parse_page(&p[..17]).is_err());
        let mut addressed = p.clone();
        addressed[0] = 1;
        assert!(parse_page(&addressed).is_err());
        addressed.extend([0; 8]);
        assert_eq!(parse_page(&addressed).unwrap().page_size, 256);
    }

    const DEVICE: &str = "0x00124b0000000001";
    fn request(command: u8, payload: Vec<u8>) -> ClusterCommand {
        ClusterCommand {
            ieee: DEVICE.into(),
            endpoint: 1,
            cluster: CLUSTER,
            command,
            sequence: 7,
            server_to_client: false,
            manufacturer: None,
            payload,
        }
    }
    async fn ask(requests: &mpsc::Sender<Message>, command: u8, payload: Vec<u8>) -> CommandReply {
        let (reply, answer) = oneshot::channel();
        requests
            .send(Message::Command {
                command: request(command, payload),
                reply,
            })
            .await
            .unwrap();
        answer.await.unwrap()
    }
    fn identity_payload(version: u32) -> Vec<u8> {
        let mut p = 0x1234u16.to_le_bytes().to_vec();
        p.extend(0x5678u16.to_le_bytes());
        p.extend(version.to_le_bytes());
        p
    }
    fn block_request(offset: u32) -> Vec<u8> {
        let mut p = vec![0];
        p.extend(identity_payload(0x0100_0005));
        p.extend(offset.to_le_bytes());
        p.push(48);
        p
    }
    /// The job's next OTA update, skipping progress reports.
    async fn next_update(incoming: &mut mpsc::Receiver<crate::radio::events::Queued>) -> Update {
        loop {
            match incoming.recv().await.unwrap().event {
                Event::Ota { update, .. } => return update,
                Event::Progress { .. } => {}
                _ => panic!("unexpected coordinator event"),
            }
        }
    }

    fn job(bytes: &[u8], path: PathBuf, deadline: Instant, events: Sender) -> Job {
        use sha2::{Digest, Sha256};
        std::fs::write(&path, bytes).unwrap();
        Job {
            id: Uuid::nil(),
            network: Uuid::nil(),
            ieee: DEVICE.into(),
            path,
            length: bytes.len() as u64,
            sha256: hex::encode(Sha256::digest(bytes)),
            allow_downgrade: false,
            data: None,
            deadline,
            events,
            lease: Box::new(()),
        }
    }
    /// Short silence and confirmation periods, so the test runs in seconds.
    const SHORT: Timers = Timers {
        renotify: Duration::from_millis(1500),
        confirm: Duration::from_secs(10),
    };

    #[tokio::test]
    async fn a_silent_transfer_is_notified_again_and_its_outcome_says_how_far_it_got() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = image(0x1234, 0x5678, 0x0100_0005, &[7; 200]);
        let (hub, mut incoming) = crate::radio::events::channel();
        let (requests, receiver) = mpsc::channel(4);
        let started = Instant::now();
        let deadline = started + Duration::from_secs(5);
        let path = dir.path().join("image.ota");
        let task = tokio::spawn(run_with(
            job(&bytes, path, deadline, hub.network()),
            receiver,
            SHORT,
        ));
        assert!(matches!(
            next_update(&mut incoming).await,
            Update::Validated { .. }
        ));
        let mut query = vec![0];
        query.extend(identity_payload(0x0100_0000));
        let CommandReply::Frame {
            command: 0x02,
            payload,
        } = ask(&requests, 0x01, query).await
        else {
            panic!("query response");
        };
        assert_eq!(payload[0], 0x00);
        // A device that keeps asking is not notified.
        let mut asked = Instant::now();
        for offset in [0, 48] {
            tokio::time::sleep_until(asked + Duration::from_millis(250)).await;
            // The silence starts when the gateway handles the request, which is after it was
            // sent: measured from the send, the wait below is a lower bound under any load.
            let sent = Instant::now();
            let CommandReply::Frame {
                command: 0x05,
                payload,
            } = ask(&requests, 0x03, block_request(offset)).await
            else {
                panic!("block response");
            };
            let at = u32::from_le_bytes(payload[9..13].try_into().unwrap());
            assert_eq!((payload[0], at), (0, offset));
            asked = sent;
        }
        while let Ok(queued) = incoming.try_recv() {
            assert!(
                !matches!(
                    queued.event,
                    Event::Ota {
                        update: Update::Notify,
                        ..
                    }
                ),
                "notified while the device was asking"
            );
        }
        // It falls silent mid-transfer: Image Notify goes out once the silence period passed.
        let notify = tokio::time::timeout(Duration::from_secs(10), next_update(&mut incoming))
            .await
            .unwrap();
        assert!(matches!(notify, Update::Notify));
        assert!(Instant::now() - asked >= SHORT.renotify);
        // It wakes, asks for the next block and once more for one it missed, then sleeps
        // through the deadline; the silence brings another notify before it.
        ask(&requests, 0x03, block_request(96)).await;
        ask(&requests, 0x03, block_request(48)).await;
        let mut notifies = 0;
        let (status, result, error) = loop {
            let update = tokio::time::timeout(Duration::from_secs(10), next_update(&mut incoming))
                .await
                .unwrap();
            match update {
                Update::Notify => notifies += 1,
                Update::Finished {
                    status,
                    result,
                    error,
                } => break (status, result, error.unwrap()),
                other => panic!("unexpected update {other:?}"),
            }
        };
        task.await.unwrap();
        assert!(Instant::now() >= deadline);
        assert!(notifies >= 1, "{result}");
        assert_eq!(status, "unknown");
        assert_eq!(error["code"], "transfer_interrupted");
        assert_eq!(
            error["message"],
            "The transfer did not finish before the deadline, after 144 of 262 bytes were sent; the device may resume with a fresh request."
        );
        let transfer = &result["transfer"];
        assert_eq!(
            [
                &transfer["sent_bytes"],
                &transfer["image_size"],
                &transfer["blocks"],
                &transfer["repeated_blocks"],
                &transfer["waits"],
                &transfer["pages"]
            ],
            [
                &json!(144),
                &json!(262),
                &json!(4),
                &json!(1),
                &json!(0),
                &json!(0)
            ]
        );
        assert!(transfer["last_request_at"].is_string());
        assert_eq!(result["previous_file_version"], 0x0100_0000);
    }

    #[tokio::test]
    async fn pages_and_waits_are_counted_in_the_transfer() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = image(0x1234, 0x5678, 0x0100_0005, &[3; 300]);
        let (hub, mut incoming) = crate::radio::events::channel();
        let (requests, receiver) = mpsc::channel(4);
        let deadline = Instant::now() + Duration::from_secs(30);
        let path = dir.path().join("image.ota");
        let task = tokio::spawn(run_with(
            job(&bytes, path, deadline, hub.network()),
            receiver,
            SHORT,
        ));
        assert!(matches!(
            next_update(&mut incoming).await,
            Update::Validated { .. }
        ));
        // 128 bytes per page with one second between blocks.
        let page = |offset: u32| {
            let mut p = vec![0];
            p.extend(identity_payload(0x0100_0005));
            p.extend(offset.to_le_bytes());
            p.push(48);
            p.extend(128u16.to_le_bytes());
            p.extend(1000u16.to_le_bytes());
            p
        };
        // The first block answers; the other two follow through the radio queue.
        let CommandReply::Frame {
            command: 0x05,
            payload,
        } = ask(&requests, 0x04, page(0)).await
        else {
            panic!("page response");
        };
        assert_eq!(payload[0], 0);
        let Update::Page {
            spacing_ms, blocks, ..
        } = next_update(&mut incoming).await
        else {
            panic!("rest of the page");
        };
        assert_eq!((spacing_ms, blocks.len()), (1000, 2));
        let sent = Instant::now();
        // While the rest is on its way, the next page waits.
        let CommandReply::Frame {
            command: 0x05,
            payload,
        } = ask(&requests, 0x04, page(128)).await
        else {
            panic!("wait response");
        };
        assert_eq!(payload[0], 0x97);
        tokio::time::sleep_until(sent + Duration::from_millis(2200)).await;
        let CommandReply::Frame {
            command: 0x05,
            payload,
        } = ask(&requests, 0x04, page(128)).await
        else {
            panic!("second page response");
        };
        assert_eq!(payload[0], 0);
        let (reply, cancelled) = oneshot::channel();
        requests.send(Message::Cancel { reply }).await.unwrap();
        assert!(cancelled.await.unwrap());
        task.await.unwrap();
        let result = loop {
            if let Update::Finished { status, result, .. } = next_update(&mut incoming).await {
                assert_eq!(status, "cancelled");
                break result;
            }
        };
        let transfer = &result["transfer"];
        assert_eq!(
            [
                &transfer["pages"],
                &transfer["page_blocks"],
                &transfer["waits"],
                &transfer["sent_bytes"],
                &transfer["repeated_blocks"],
                &transfer["blocks"]
            ],
            [
                &json!(2),
                &json!(6),
                &json!(1),
                &json!(256),
                &json!(0),
                &json!(0)
            ]
        );
    }

    #[test]
    fn request_parsers_enforce_exact_lengths() {
        let mut q = vec![1];
        q.extend(1u16.to_le_bytes());
        q.extend(2u16.to_le_bytes());
        q.extend(3u32.to_le_bytes());
        q.extend(9u16.to_le_bytes());
        let parsed = parse_query(&q).unwrap();
        assert_eq!(parsed.hardware_version, Some(9));
        assert!(parse_query(&q[..10]).is_err());
        let mut b = vec![0];
        b.extend(1u16.to_le_bytes());
        b.extend(2u16.to_le_bytes());
        b.extend(3u32.to_le_bytes());
        b.extend(64u32.to_le_bytes());
        b.push(48);
        assert_eq!(parse_block(&b).unwrap().offset, 64);
        b.push(0);
        assert!(parse_block(&b).is_err());
        assert!(parse_end(&[0; 8]).is_err());
    }
}
