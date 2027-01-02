//! Shared on-demand coordinator recovery. Secret payloads never enter JSON APIs.
use crate::{
    app::{Action, App},
    backup_radio,
    config::NetworkConfig,
    configuration_apply::Command,
    coordinator_migration as migration,
    model::*,
    recovery::{Change, Checkpoint, Intent, Metadata, Outcome},
};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::OnceLock,
};
use tokio::{sync::oneshot, time::Instant};
use uuid::Uuid;
pub struct Snapshot {
    pub network: Network,
    pub config: NetworkConfig,
    pub pending: Option<Intent>,
    pub deadline: Instant,
    /// The router (1) or end-device (2) role interviews recorded for the network's devices,
    /// for a record moving to the host stack and for the order in which devices keep their
    /// own key on a radio whose tables hold fewer keys.
    pub roles: BTreeMap<crate::coordinator_backup::Hex<8>, u8>,
    /// The network's devices that have not left, Green Power devices aside: a record moving
    /// to the host stack holds those it does not name.
    pub recorded: BTreeSet<crate::coordinator_backup::Hex<8>>,
}
impl Snapshot {
    /// The order in which `record`'s devices keep their own key ([`migration::key_priority`]).
    fn key_priority(
        &self,
        record: &crate::coordinator_backup::Backup,
    ) -> Vec<crate::coordinator_backup::Hex<8>> {
        migration::key_priority(&record.devices, &self.roles)
    }
}
/// A coordinator backup another application wrote, to import into a network without a
/// coordinator identity.
pub struct ImportRequest {
    pub imported: crate::coordinator_import::Imported,
    /// Report what the import would do without writing anything.
    pub check_only: bool,
    /// The uploaded file; a completed import removes it, since it holds the network key in
    /// the clear. A data directory read from a folder has none.
    pub artifact: Option<Uuid>,
    /// The devices, names, groups and reporting of a Zigbee2MQTT data directory.
    pub records: Option<Box<crate::z2m_import::Records>>,
    /// The data directory's part of the report.
    pub zigbee2mqtt: Option<Value>,
}
impl std::fmt::Debug for ImportRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImportRequest")
            .field("check_only", &self.check_only)
            .finish_non_exhaustive()
    }
}
/// The operation that imports another application's coordinator backup.
pub const IMPORT: &str = "backup.import_coordinator";
pub enum Control {
    Snapshot {
        id: Uuid,
        expected: i64,
        reply: oneshot::Sender<Snapshot>,
    },
    Check {
        id: Uuid,
        expected: i64,
    },
    /// Checks authority as `Check` does and saves with the pinned intent what an attempt of
    /// the restore spent: with `running`, an attempt about to write starts from `counters` now;
    /// without, `counters` are above everything a failed attempt used, measured once its radio
    /// stopped ([`crate::recovery::Attempts`]).
    Attempt {
        id: Uuid,
        expected: i64,
        counters: crate::backup_native_ember::CounterBound,
        running: bool,
    },
    /// The network a `replace_network` request names, checked against the requester's
    /// authority, and the restoring network's previous radio (`previous_radio`).
    Partner {
        id: Uuid,
        expected: i64,
        network: Uuid,
        previous_radio: Option<Uuid>,
        reply: oneshot::Sender<Partner>,
    },
    /// Another network of this gateway, loaded or saved, whose coordinator identity is
    /// `identity`: an `erase_other_network` request never erases one (`replace_network` keeps it
    /// restorable instead).
    Holder {
        id: Uuid,
        expected: i64,
        identity: CoordinatorIdentity,
        reply: oneshot::Sender<Option<Uuid>>,
    },
    Begin {
        id: Uuid,
        expected: i64,
        source: Metadata,
        /// A source derived from the saved snapshot (a backup-radio switch) or converted for
        /// another radio type or from an imported backup; journaled as is.
        derived: Option<Box<Checkpoint>>,
        /// The target radio's own address when it does not take the coordinator's.
        target_ieee: Option<String>,
        /// The unfinished restore (its operation) this one replaces: a move reviewed again
        /// after its radio was found holding nothing of it.
        replaces: Option<Uuid>,
    },
    Finish {
        id: Uuid,
        expected: i64,
        checkpoint: Box<Checkpoint>,
        /// Devices the restore could not bring back completely; the restore is then partial.
        incomplete: Vec<String>,
        /// Facts the result adds: a radio move or import report, an address written.
        details: Value,
    },
    /// A host-stack network whose state this host holds moved to another radio
    /// co-processor; `checkpoint` is the stopped record read back after the move.
    Moved {
        id: Uuid,
        expected: i64,
        checkpoint: Box<Checkpoint>,
        radio: String,
    },
    /// An imported backup gives the network its coordinator identity and device records
    /// before the radio is written.
    Prepare {
        id: Uuid,
        expected: i64,
        identity: CoordinatorIdentity,
        channel: u8,
        /// IEEE address (`0x…`) and network address of every device the backup names.
        devices: Vec<(String, Option<u16>)>,
        /// What a Zigbee2MQTT data directory adds: interviews, names, groups and reporting.
        records: Option<Box<crate::z2m_import::Records>>,
    },
    /// An imported backup describes the network the radio already holds: the network takes
    /// its identity, device records and a capture of the radio, which was not written.
    Adopted {
        id: Uuid,
        expected: i64,
        identity: CoordinatorIdentity,
        devices: Vec<(String, Option<u16>)>,
        records: Option<Box<crate::z2m_import::Records>>,
        checkpoint: Box<Checkpoint>,
        details: Value,
    },
    /// A check-only import: its report, with nothing changed.
    Checked {
        id: Uuid,
        expected: i64,
        result: Value,
    },
    /// The restore's writer failed before its first radio write: the intent this recovery
    /// journaled is removed and the recovery ends failed with `error`.
    Release {
        id: Uuid,
        error: Value,
    },
}
impl Control {
    pub fn cost(&self) -> usize {
        let base = std::mem::size_of::<Self>();
        match self {
            Self::Begin {
                source, derived, ..
            } => {
                base + metadata_cost(source)
                    + derived.as_ref().map_or(0, |c| c.allocation_cost())
                    + 32
            }
            Self::Finish {
                checkpoint,
                incomplete,
                details,
                ..
            } => base + checkpoint.allocation_cost() + incomplete.len() * 24 + value_cost(details),
            Self::Moved {
                checkpoint, radio, ..
            } => base + checkpoint.allocation_cost() + radio.capacity(),
            Self::Prepare {
                devices, records, ..
            } => base + devices.len() * 48 + records.as_ref().map_or(0, |r| r.cost()),
            Self::Adopted {
                devices,
                records,
                checkpoint,
                details,
                ..
            } => {
                base + devices.len() * 48
                    + records.as_ref().map_or(0, |r| r.cost())
                    + checkpoint.allocation_cost()
                    + value_cost(details)
            }
            Self::Checked { result, .. } | Self::Release { error: result, .. } => {
                base + value_cost(result)
            }
            Self::Holder { identity, .. } => {
                base + identity.coordinator_ieee.capacity() + identity.extended_pan_id.capacity()
            }
            _ => base,
        }
    }
}
/// A bounded estimate of a small JSON report's allocation.
fn value_cost(value: &Value) -> usize {
    serde_json::to_vec(value).map_or(0, |v| v.len() * 2)
}
fn metadata_cost(m: &Metadata) -> usize {
    m.backend.capacity() + m.firmware.capacity() + m.captured_at.capacity() + m.sha256.capacity()
}
pub fn fingerprint(config: &NetworkConfig, coordinator: Uuid) -> String {
    use sha2::{Digest, Sha256};
    let value = serde_json::json!({"network":config.id,"coordinator":coordinator,"backend":config.backend,"transport":config.transport,"mode":config.mode,"serial":config.serial,"tls":config.tls,"xbee":config.xbee});
    hex::encode(Sha256::digest(
        serde_json::to_vec(&value).expect("typed coordinator settings"),
    ))
}
pub(crate) async fn control(app: &App, command: Control) -> ApiResult<Value> {
    app.call(
        "admin",
        Action::ConfigurationControl(Command::Recovery(command)),
    )
    .await
}
pub(crate) fn fail(code: &str, message: &str) -> ApiError {
    ApiError::new(409, code, message)
}
/// A recovery's authority (its operation and configuration revision) and what became of a
/// coordinator writer's `authorize` check under it. Each writer calls the check after its
/// read-only checks and immediately before its first radio write, so a writer that failed
/// before the check passed left the radio as it found it.
pub(crate) struct Authorization {
    id: Uuid,
    expected: i64,
    /// Set by the check: granted, or the refusal that stopped the writer.
    checked: OnceLock<ApiResult<()>>,
    /// When a writer that runs the network under its key passed its check, which saved the
    /// attempt's start with the pinned intent ([`Self::begin`]).
    started: OnceLock<Instant>,
}
impl Authorization {
    pub(crate) fn new((id, expected): (Uuid, i64)) -> Self {
        Self {
            id,
            expected,
            checked: OnceLock::new(),
            started: OnceLock::new(),
        }
    }
    /// The writer's `authorize` check: the recovery still holds its authority.
    async fn check(&self, app: &App) -> anyhow::Result<()> {
        let checked = control(
            app,
            Control::Check {
                id: self.id,
                expected: self.expected,
            },
        )
        .await
        .map(drop);
        self.checked_once(checked)
    }
    /// The `authorize` check of a writer that runs the network under its key before its
    /// readback: with the authority, the attempt's start from `counters` is saved with the
    /// pinned intent, so even an attempt that ends without a measurement leaves what it may
    /// have used.
    async fn begin(
        &self,
        app: &App,
        counters: crate::backup_native_ember::CounterBound,
    ) -> anyhow::Result<()> {
        // Before the record is saved, and so before the first write.
        let at = Instant::now();
        let checked = begin_attempt(app, (self.id, self.expected), counters).await;
        self.checked_once(checked)?;
        self.started.get_or_init(|| at);
        Ok(())
    }
    fn checked_once(&self, checked: ApiResult<()>) -> anyhow::Result<()> {
        let granted = checked.is_ok();
        // A writer checks once; a second check would mean it wrote between the two.
        anyhow::ensure!(
            self.checked.set(checked).is_ok(),
            "restore authority checked twice"
        );
        anyhow::ensure!(granted, "current recovery authority unavailable");
        Ok(())
    }
    fn granted(&self) -> bool {
        matches!(self.checked.get(), Some(Ok(())))
    }
    /// When the attempt that [`Self::begin`] authorized started.
    fn started(&self) -> Option<Instant> {
        self.started.get().copied()
    }
    /// The recovery's error for a writer that failed with `error`: once authorized, the radio
    /// may hold part of the restore; before, the writer's own check or the refused authority
    /// stopped it.
    fn failure(&self, error: &anyhow::Error) -> ApiError {
        let id = self.id;
        match self.checked.get() {
            Some(Ok(())) => {
                tracing::warn!(error = %format!("{error:#}"), operation = %id, "coordinator restore write or readback did not complete");
                fail(
                    "coordinator_restore_uncertain",
                    "Coordinator write or independent readback did not complete; retain the intent and retry recovery.",
                )
            }
            Some(Err(refused)) => {
                tracing::warn!(code = %refused.code, operation = %id, "the restore's authority was refused before anything was written");
                refused.clone()
            }
            None => {
                tracing::warn!(error = %format!("{error:#}"), operation = %id, "the radio failed the restore's checks before anything was written");
                fail(
                    "restore_incompatible",
                    &format!(
                        "The radio did not pass the restore's checks: {error}. Nothing was written."
                    ),
                )
            }
        }
    }
}
/// A restore onto firmware other than the checkpoint's, naming both firmware identities
/// exactly as the refusal reported them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FirmwareChange {
    pub from: String,
    pub to: String,
}
/// What a recovery request accepts beyond an exact restore: devices it cannot restore
/// completely, a change of coordinator firmware, and a host-stack network moving to another
/// radio co-processor. Automatic restores accept none of them.
#[derive(Clone, Debug, Default)]
pub struct Acceptance {
    pub devices: Vec<String>,
    pub firmware: Option<FirmwareChange>,
    /// The radio co-processor (its own address, `0x` and 16 lowercase hexadecimal digits) a
    /// host-stack network may move to, keeping its coordinator address.
    pub radio: Option<String>,
    /// Another stopped network of this gateway whose copy the target radio holds: erased
    /// first, when that network's own checkpoint keeps it (`replace_network`).
    pub replace: Option<Uuid>,
    /// A Zigbee network the target radio holds that no network of this gateway owns, named as
    /// the radio reports it (`erase_other_network`): erased first, after the restore was
    /// planned against the radio as it will be once blank.
    pub erase: Option<CoordinatorIdentity>,
    /// The requester states that the radio the network ran on no longer transmits
    /// (`source_retired`): a checkpoint captured while the network ran, or one the network ran
    /// on after, then restores with its counters raised by the time since it was captured
    /// ([`running_bound`]).
    pub source_retired: bool,
}
pub(crate) fn acceptance(request: &OperationRequest) -> ApiResult<Acceptance> {
    let change = &request.arguments["accept_firmware_change"];
    let erase = match request.arguments.get("erase_other_network") {
        None => None,
        Some(named) => Some(
            serde_json::from_value::<CoordinatorIdentity>(named.clone()).map_err(|_| {
                ApiError::invalid(
                    "erase_other_network names the coordinator address, extended PAN ID and PAN ID the radio holds.",
                )
            })?,
        ),
    };
    if erase.is_some() && request.arguments.get("replace_network").is_some() {
        return Err(ApiError::invalid(
            "replace_network and erase_other_network exclude each other: one names a network of this gateway, the other a network no network of this gateway owns.",
        ));
    }
    Ok(Acceptance {
        devices: accepted_devices(request),
        firmware: match (change["from"].as_str(), change["to"].as_str()) {
            (Some(from), Some(to)) => Some(FirmwareChange {
                from: from.into(),
                to: to.into(),
            }),
            _ => None,
        },
        radio: request.arguments["adopt_radio"]
            .as_str()
            .map(|r| r.to_ascii_lowercase()),
        replace: request.arguments["replace_network"]
            .as_str()
            .and_then(|n| n.parse().ok()),
        source_retired: request.arguments["source_retired"] == true,
        erase,
    })
}
/// One coordinator identity named as another reports it: the addresses compare without regard
/// to the case of their hexadecimal digits.
pub(crate) fn same_identity(a: &CoordinatorIdentity, b: &CoordinatorIdentity) -> bool {
    a.pan_id == b.pan_id
        && a.coordinator_ieee.eq_ignore_ascii_case(&b.coordinator_ieee)
        && a.extended_pan_id.eq_ignore_ascii_case(&b.extended_pan_id)
}
/// The time a restored record's counters allow for the reading of the capture itself: the
/// capture read its counters within this window before it was stamped.
const RUNNING_READ_WINDOW_MS: u64 = 60_000;
/// Frames the source radio held queued when it stopped (more than any coordinator's buffers).
const RUNNING_QUEUED_FRAMES: u64 = 1_024;
/// A checkpoint whose counters may be behind the ones its network used, made restorable once
/// the requester states that the source radio no longer transmits: a live capture (taken while
/// the network ran, so never stopped-source evidence) or a stopped capture the network started
/// from again. Every outgoing NWK and APS counter (the network frame counter, each link key's
/// transmit counter, an EmberZNet capture's APS counter and measured bound) is raised to one
/// value above all the source can have used, by the rule of Zigbee2MQTT imports
/// ([`crate::coordinator_import::Imported::bound`]): the capture's own bound (its highest counter
/// and its family's saving margin), plus one counter per started millisecond from the capture
/// to now, plus the reading window and the frames still queued. The bound is safe because a
/// radio cannot send more than one secured frame per millisecond (one takes more than 2 ms of
/// 2.4 GHz airtime), so between the capture and its retirement, which came before now, the
/// source used fewer counters than milliseconds passed. Counters only have to grow under one
/// network key: skipping ahead costs counter space and nothing else. A clock behind the
/// capture, or a bound past the end of the counter range, refuses the restore.
pub(crate) fn running_bound(
    mut checkpoint: Box<Checkpoint>,
    now: chrono::DateTime<chrono::Utc>,
) -> ApiResult<Box<Checkpoint>> {
    let captured = chrono::DateTime::parse_from_rfc3339(&checkpoint.metadata.captured_at)
        .map_err(|_| ApiError::unavailable())?
        .with_timezone(&chrono::Utc);
    let elapsed = now.signed_duration_since(captured).num_milliseconds();
    if elapsed < 0 {
        return Err(fail(
            "restore_clock_behind",
            "The clock is behind the time the checkpoint was captured, so the counters its network used since cannot be bounded. Correct the clock and retry; nothing was written.",
        ));
    }
    let value = migration::counter_floor(&checkpoint)
        + elapsed as u64
        + RUNNING_READ_WINDOW_MS
        + RUNNING_QUEUED_FRAMES
        + 1;
    let value = u32::try_from(value)
        .ok()
        .filter(|v| *v < u32::MAX)
        .ok_or_else(|| {
            fail(
                "counter_range_exhausted",
                "The checkpoint is too old: its frame counters cannot be raised far enough to cover the time since it was captured. Nothing was written.",
            )
        })?;
    let bound = crate::backup_native_ember::CounterBound {
        network: value,
        aps: value,
    };
    match checkpoint.native.as_mut() {
        // An EmberZNet record keeps its readings; its measured bound, which the EmberZNet
        // writer takes as the floor of every counter it writes, is raised above them.
        Some(native) => {
            native.counter_bound = Some(native.counter_bound.map_or(bound, |b| b.higher(bound)));
        }
        // Other records start from their recorded counters, to which writers add their own
        // margin (Z-Stack's 2,500).
        None => migration::raise_record(&mut checkpoint.security, bound),
    }
    checkpoint.metadata.restorable = true;
    checkpoint
        .encoded()
        .map_err(|_| ApiError::invalid("The bounded coordinator state is not valid."))?;
    Ok(checkpoint)
}
/// The network a `replace_network` request names, as the actor holds it.
pub struct Partner {
    pub network: Network,
    /// The radio that network is assigned to now, if any.
    pub coordinator: Option<Uuid>,
    /// The radio the restoring network's checkpoint was taken on, when it is another registered
    /// radio than its current one, and whether a running network uses it.
    pub previous: Option<(NetworkConfig, bool)>,
}
/// A host-stack network runs on the radio co-processor whose address it uses as its
/// coordinator address, or on the one it was moved to. Any other radio serves it only when
/// the request names that radio (`adopt_radio`); the network keeps its
/// coordinator address there. Automatic restores never move a network.
pub(crate) fn radio_change(
    coordinator: &str,
    recorded: Option<&str>,
    observed: &backup_radio::Inspection,
    accepted: &Acceptance,
) -> ApiResult<()> {
    let radio = observed.coordinator_ieee.as_str();
    let named = |value: Option<&str>| value.is_some_and(|v| v.eq_ignore_ascii_case(radio));
    if named(Some(coordinator)) || named(recorded) || named(accepted.radio.as_deref()) {
        return Ok(());
    }
    Err(ApiError::new(
        409,
        "radio_changed",
        format!(
            "This network's coordinator address is {coordinator}, and the radio co-processor attached now is {radio}. The host stack can move the network to it, keeping the coordinator address, so devices stay paired: repeat the request with adopt_radio naming {radio}; nothing was written."
        ),
    )
    .with_details(serde_json::json!({"radio_change":{"coordinator_ieee":coordinator,"radio":radio}})))
}
/// A checkpoint taken with other coordinator firmware than the target runs. EmberZNet native
/// checkpoints restore onto any supported EZSP version, and Z-Stack checkpoints onto any other
/// Z-Stack 3.x.0 build, once the requester names both versions (`accept_firmware_change`);
/// other drivers, and automatic restores, need the same firmware. An interrupted restore was
/// accepted when it began.
fn firmware_change(
    checkpoint: &Checkpoint,
    config: &NetworkConfig,
    to: &str,
    accepted: Option<&FirmwareChange>,
    resuming: bool,
) -> ApiResult<()> {
    let from = &checkpoint.metadata.firmware;
    let ember = matches!(config.backend.as_str(), "ezsp" | "ember")
        && checkpoint.native.is_some()
        && from.starts_with("EZSP/")
        && to.starts_with("EZSP/");
    // The Z-Stack writer forms the network on the target and writes its tables at the target's
    // own sizes and layout, so the source build does not restrict it.
    let zstack = config.backend == "znp" && from.starts_with("ZNP/") && to.starts_with("ZNP/");
    // deCONZ and ESPZB writers set protocol parameters, which every firmware of the protocol
    // takes alike.
    let parameters = backup_radio::parameters(&config.backend)
        && [("deconz", "deconz/"), ("espzb", "espzb/")]
            .iter()
            .any(|(backend, prefix)| {
                config.backend == *backend && from.starts_with(prefix) && to.starts_with(prefix)
            });
    let restorable = ember || zstack || parameters;
    let label = |raw: &str| crate::firmware_label::label(raw).unwrap_or_else(|| raw.to_owned());
    let details = serde_json::json!({"firmware_change":{"from":from,"to":to,"restorable":restorable,"from_label":label(from),"to_label":label(to)}});
    if !restorable {
        return Err(ApiError::new(
            409,
            "firmware_changed",
            format!(
                "This backup was taken with coordinator firmware {from}; the coordinator now runs {to}. Restoring onto other firmware is supported for EmberZNet, Z-Stack 3.x.0, deCONZ and ESPZB coordinators only, so install {from} again to restore; nothing was written."
            ),
        )
        .with_details(details));
    }
    if resuming || accepted.is_some_and(|f| f.from == *from && f.to == to) {
        return Ok(());
    }
    Err(ApiError::new(
        409,
        "firmware_changed",
        format!(
            "This backup was taken with coordinator firmware {from}; the coordinator now runs {to}. The network key, counters and whatever devices, link keys and children the snapshot holds can be written onto the new firmware: repeat the request with accept_firmware_change naming both versions; nothing was written."
        ),
    )
    .with_details(details))
}
/// The devices a recovery or switch request accepts as not completely restorable.
pub(crate) fn accepted_devices(request: &OperationRequest) -> Vec<String> {
    request.arguments["accept_incomplete_devices"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}
/// Devices the checkpoint cannot restore completely (Zigbee 4.0 authentication tokens left
/// out, frame counter synchronization not importable), in address order.
pub(crate) fn incomplete_devices(checkpoint: &Checkpoint) -> Vec<String> {
    checkpoint
        .native
        .as_ref()
        .map(|n| {
            n.incomplete()
                .iter()
                .map(crate::backup_native_ember::ieee_text)
                .collect()
        })
        .unwrap_or_default()
}
/// A restore that leaves devices incomplete needs the requester to name exactly those devices
/// (`accept_incomplete_devices`). Automatic restores
/// name none, so they never proceed with an incomplete checkpoint.
pub(crate) fn accept_incomplete(
    checkpoint: &Checkpoint,
    accepted: &[String],
) -> ApiResult<Vec<String>> {
    accept_devices(incomplete_devices(checkpoint), accepted)
}
/// `devices` (in address order) can be restored only incompletely; the requester must name
/// exactly them.
fn accept_devices(devices: Vec<String>, accepted: &[String]) -> ApiResult<Vec<String>> {
    let mut named = accepted
        .iter()
        .map(|d| d.to_ascii_lowercase())
        .collect::<Vec<_>>();
    named.sort();
    named.dedup();
    if devices.is_empty() || named == devices {
        return Ok(devices);
    }
    let shown = devices
        .iter()
        .take(8)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    let more = devices.len().saturating_sub(8);
    let list = if more > 0 {
        format!("{shown} and {more} more")
    } else {
        shown
    };
    Err(ApiError::new(
        409,
        "checkpoint_incomplete",
        format!(
            "The snapshot cannot restore {} Zigbee 4.0 device(s) completely: {list}. Their authentication token or frame counter synchronization cannot be written back, so they may need pairing again. Everything else can be restored: repeat the request with accept_incomplete_devices naming exactly these devices; nothing was written.",
            devices.len()
        ),
    )
    .with_details(serde_json::json!({ "incomplete_devices": devices })))
}
/// The lowest outgoing counters a retry of the unfinished restore `intent` writes, taken once
/// its radio was inspected: above every counter its failed attempts used or may have used
/// ([`crate::recovery::Attempts::floor`]). None before its first attempt.
pub(crate) fn retry_floor(
    intent: Option<&Intent>,
) -> ApiResult<Option<crate::backup_native_ember::CounterBound>> {
    let Some(attempts) = intent.and_then(|i| i.attempts.as_ref()) else {
        return Ok(None);
    };
    attempts
        .floor(chrono::Utc::now())
        .map(Some)
        .map_err(|code| match code {
            "restore_clock_behind" => fail(
                code,
                "The clock is behind the time an earlier attempt of this restore began writing, so the counters that attempt may have used cannot be bounded. Correct the clock and retry; nothing was written.",
            ),
            "counter_range_exhausted" => fail(
                code,
                "Earlier attempts of this restore may have used counters so close to the end of their range that the network cannot continue under its network key; nothing was written.",
            ),
            _ => ApiError::unavailable(),
        })
}
/// The outgoing counters `record` starts from: its network frame counter, and for APS the
/// highest of it and every link key's transmit counter.
fn record_counters(
    record: &crate::coordinator_backup::Backup,
) -> crate::backup_native_ember::CounterBound {
    let network = record.network_key.frame_counter;
    let aps = record
        .devices
        .iter()
        .filter_map(|d| d.link_key.as_ref().map(|k| k.tx_counter))
        .fold(network, u32::max);
    crate::backup_native_ember::CounterBound { network, aps }
}
/// The authorization before an attempt's first radio write that may transmit under the network
/// key: authority is checked and the attempt's start from `counters` saved with the pinned
/// intent, so even an attempt that ends without a measurement leaves what it may have used.
async fn begin_attempt(
    app: &App,
    (id, expected): (Uuid, i64),
    counters: crate::backup_native_ember::CounterBound,
) -> ApiResult<()> {
    control(
        app,
        Control::Attempt {
            id,
            expected,
            counters,
            running: true,
        },
    )
    .await
    .map(|_| ())
}
/// Saves with the pinned intent limits measured above every counter a failed attempt used, once
/// its radio's network stopped. When they cannot be saved, the attempt's start stays recorded
/// and a later attempt starts above it by the time since, the conservative rule; that is logged.
async fn record_spent(
    app: &App,
    (id, expected): (Uuid, i64),
    counters: crate::backup_native_ember::CounterBound,
) {
    if let Err(error) = control(
        app,
        Control::Attempt {
            id,
            expected,
            counters,
            running: false,
        },
    )
    .await
    {
        tracing::warn!(operation=%id, code=%error.code, "the counters a failed restore attempt used were not saved; a later attempt starts above them by the time since that attempt began");
    }
}
/// The checkpoint a restore writes: the pinned source of an interrupted restore, or the
/// current private checkpoint when it is restorable for this network. With `retired` (the
/// requester's `source_retired`), a checkpoint that is not restorable because the network ran
/// during or after its capture is raised by [`running_bound`]; the second value is then true,
/// and the restore journals the raised record.
async fn source(
    store: &crate::storage::Store,
    snapshot: &Snapshot,
    retired: bool,
) -> ApiResult<(Box<Checkpoint>, bool)> {
    let network = snapshot.network.id;
    // A restore whose radio settings changed is reviewed again from the network's own
    // checkpoint ([`target_changed`]).
    let checkpoint = if let Some(saved) = snapshot.pending.as_ref()
        && !target_changed(snapshot)
    {
        let Outcome::Pending(Some(p)) = store.recovery(Change::Pending { network }).await? else {
            return Err(ApiError::unavailable());
        };
        if p.intent.operation_id != saved.operation_id || p.intent.source != saved.source {
            return Err(fail(
                "restore_target_changed",
                "The pinned restore source changed since the unresolved restore.",
            ));
        }
        // The pinned source was checked against the network when the restore began; a source
        // converted for another radio type names that radio and its driver.
        return Ok((
            Box::new(Checkpoint {
                metadata: p.intent.source,
                security: p.security,
                native: p.native,
            }),
            false,
        ));
    } else {
        let Outcome::Checkpoint(Some(c)) = store
            .recovery(Change::Read {
                network,
                previous: false,
            })
            .await?
        else {
            return Err(fail(
                "checkpoint_missing",
                "No private coordinator checkpoint is available.",
            ));
        };
        c
    };
    // A network whose radio was changed to another type keeps its checkpoint from the previous
    // driver: the restore converts it, which the plan decides.
    let matches = matches!(
        checkpoint.mismatch(&snapshot.network),
        None | Some("backend")
    );
    if matches && !checkpoint.metadata.restorable && retired {
        return Ok((running_bound(checkpoint, chrono::Utc::now())?, true));
    }
    if !matches || !checkpoint.metadata.restorable {
        return Err(fail(
            "checkpoint_stale",
            "The checkpoint lacks current stopped-source security evidence; a verified backend counter procedure or fresh source capture is required, or a request stating that the network's previous radio no longer transmits (source_retired), which raises its counters by the time since the capture.",
        ));
    }
    Ok((checkpoint, false))
}
/// Whether the radio settings of an unresolved restore's network changed since it began
/// (another address, serial port or radio): the restore cannot be checked where it wrote, so
/// it is reviewed again against the radio as configured now, and a request that accepts the
/// review replaces it.
pub(crate) fn target_changed(snapshot: &Snapshot) -> bool {
    snapshot.pending.as_ref().is_some_and(|p| {
        p.target_fingerprint != fingerprint(&snapshot.config, assigned_radio(&snapshot.network))
    })
}
/// A record whose every outgoing counter is at least `floor`: a restore that replaces an
/// unfinished one journals its record above what that one's attempts used or may have used, so
/// that its own retries stay above them too. Unchanged without a floor.
fn raised(
    mut checkpoint: Box<Checkpoint>,
    floor: Option<crate::backup_native_ember::CounterBound>,
) -> ApiResult<Box<Checkpoint>> {
    let Some(bound) = floor else {
        return Ok(checkpoint);
    };
    match checkpoint.native.as_mut() {
        Some(native) => {
            native.counter_bound = Some(native.counter_bound.map_or(bound, |b| b.higher(bound)));
        }
        None => migration::raise_record(&mut checkpoint.security, bound),
    }
    checkpoint
        .encoded()
        .map_err(|_| ApiError::invalid("The raised coordinator state is not valid."))?;
    Ok(checkpoint)
}
/// A refusal of a restore reviewed again, before anything was written: a review the request
/// must accept, while the unfinished restore it would replace stays pending.
fn reviewed_again(mut error: ApiError) -> ApiError {
    let mut details = error
        .details
        .take()
        .unwrap_or_else(|| serde_json::json!({}));
    details["reviewed_again"] = Value::Bool(true);
    error.details = Some(details);
    error
}
/// The checkpoint an unfinished move started from: the network's own checkpoint, still from its
/// previous radio type until the move completes. None for an unfinished restore of the radio's
/// own type or an import, which have no other source than the pinned one.
async fn moved_from(
    store: &crate::storage::Store,
    snapshot: &Snapshot,
) -> ApiResult<Option<Box<Checkpoint>>> {
    let Outcome::Checkpoint(Some(checkpoint)) = store
        .recovery(Change::Read {
            network: snapshot.network.id,
            previous: false,
        })
        .await?
    else {
        return Ok(None);
    };
    let other_type = migration::family(&checkpoint.metadata.backend)
        != migration::family(&snapshot.config.backend);
    let kept = matches!(
        checkpoint.mismatch(&snapshot.network),
        None | Some("backend")
    ) && checkpoint.metadata.restorable;
    Ok((other_type && kept).then_some(checkpoint))
}
/// The registered radio a network is assigned to (the network's own ID for a radio defined
/// with the network).
pub(crate) fn assigned_radio(network: &Network) -> Uuid {
    network.coordinator_id.unwrap_or(network.id)
}
/// Whether the network's latest checkpoint shows that a copy of the network on its assigned
/// radio (`radio`, driven by `backend`) is older than the network ([`Checkpoint::outdates`]):
/// such a copy is never started or captured, and a recovery replaces it.
pub(crate) async fn outdated(
    store: &crate::storage::Store,
    network: &Network,
    backend: &str,
    radio: Uuid,
) -> ApiResult<bool> {
    match store
        .recovery(Change::Read {
            network: network.id,
            previous: false,
        })
        .await?
    {
        Outcome::Checkpoint(Some(latest)) => Ok(latest.outdates(network, backend, radio)),
        _ => Ok(false),
    }
}
/// Refuses a stopped capture (an export or snapshot) of a radio that can hold only an older
/// copy of the network: saved as the network's checkpoint, it would name that copy current.
pub(crate) async fn current_copy(
    store: &crate::storage::Store,
    network: &Network,
    backend: &str,
    radio: Uuid,
) -> ApiResult<()> {
    if outdated(store, network, backend, radio).await? {
        return Err(fail(
            "radio_copy_outdated",
            "The radio assigned to this network can hold only an older copy of it: the network's latest checkpoint was taken with another radio. Nothing was captured. Move the network onto this radio first, which replaces the older copy.",
        ));
    }
    Ok(())
}
/// Whether the radio holds the temporary network the unfinished Z-Stack restore pinned for this
/// network formed before writing it: the identity follows from the restore's operation and
/// the pinned record.
fn temporary_of(
    snapshot: &Snapshot,
    checkpoint: &Checkpoint,
    observed: &backup_radio::Inspection,
) -> bool {
    #[cfg(feature = "radio-znp")]
    if snapshot.config.backend == "znp"
        && let (Some(intent), Some(identity)) = (&snapshot.pending, &observed.identity)
    {
        return *identity
            == crate::backends::znp_restore::temporary_identity(
                &checkpoint.security,
                intent.operation_id,
            );
    }
    let _ = (snapshot, checkpoint, observed);
    false
}
/// The radio as it will be once the copy of a network it holds is erased.
fn cleared(observed: &backup_radio::Inspection) -> backup_radio::Inspection {
    let mut blank = observed.clone();
    blank.network_id = None;
    blank.identity = None;
    blank.radio = None;
    blank
}
/// A review of a move onto a radio that holds an older copy of the network says that the move
/// erases that copy first.
fn replaces_outdated(mut error: ApiError) -> ApiError {
    if let Some(details) = error.details.as_mut()
        && details.get("radio_move").is_some()
    {
        details["radio_move"]["replaces_outdated_copy"] = Value::Bool(true);
    }
    error
}
/// What a restore erases from its radio before it writes.
#[derive(Clone, Copy)]
enum Erased {
    /// An older copy of the network, or the temporary network of an interrupted restore.
    OlderCopy,
    /// A network no network of this gateway owns, which the request named.
    OtherNetwork,
}
impl Erased {
    /// What the erase removes, as messages name it: in full, and once it was named.
    fn names(self) -> (&'static str, &'static str) {
        match self {
            Self::OlderCopy => ("older copy of the network", "older copy"),
            Self::OtherNetwork => ("other network", "other network"),
        }
    }
}
/// Erases the copy of a network the radio holds, once the request accepted the plan made
/// against the radio as it will be blank, and returns the blank radio's inspection. A radio
/// that answered with the network's coordinator address before and lost it with the erase
/// (Z-Stack restores its factory address with its configuration defaults) takes it again, as
/// the plan saw it.
async fn erase_held(
    snapshot: &Snapshot,
    planned: &backup_radio::Inspection,
    coordinator: crate::coordinator_backup::Hex<8>,
    erased: Erased,
) -> ApiResult<backup_radio::Inspection> {
    let (what, named) = erased.names();
    crate::formation::erase(&snapshot.config, snapshot.deadline)
        .await
        .map_err(|error| {
            tracing::warn!(network=%snapshot.network.id, error=%format!("{error:#}"), "erasing the {what} on the radio failed");
            fail(
                "coordinator_erase_failed",
                &format!("The {what} on the radio could not be erased, so nothing else was written. The network keeps its checkpoint; retry the recovery."),
            )
        })?;
    let observed = backup_radio::inspect(&snapshot.config, snapshot.deadline)
        .await
        .map_err(|error| {
            tracing::warn!(network=%snapshot.network.id, error=%format!("{error:#}"), "coordinator inspection failed");
            fail(
                "coordinator_inspection_failed",
                &format!("Could not establish coordinator state after the {named} was erased; nothing else was written."),
            )
        })?;
    if observed.network_id.is_some() {
        return Err(fail(
            "coordinator_not_blank",
            &format!(
                "The radio still holds a network after the {named} was erased; nothing else was written."
            ),
        ));
    }
    if observed.coordinator_ieee == planned.coordinator_ieee {
        return Ok(observed);
    }
    if !backup_radio::host_stack(&snapshot.config.backend) {
        // A plan made for a radio with another address writes the coordinator address next.
        if planned.coordinator_ieee != coordinator.external() {
            return Ok(observed);
        }
        return adopt_address(snapshot, coordinator).await;
    }
    Err(fail(
        "restore_incompatible",
        &format!(
            "The radio answered with another address after the {named} was erased; nothing else was written."
        ),
    ))
}
/// A review of a restore onto a radio that holds another network names that network, which an
/// accepted request erases first: the request that accepts the review names it again.
fn erases_other(mut error: ApiError, held: &CoordinatorIdentity) -> ApiError {
    let mut details = error
        .details
        .take()
        .unwrap_or_else(|| serde_json::json!({}));
    details["other_network"] = serde_json::json!(held);
    error.details = Some(details);
    error
}
/// Checks an `erase_other_network` request before anything is written. The radio's network is
/// erased only when it is the network the request names, as the radio reports it, and no
/// network of this gateway owns it: such a network gives up the radio through `replace_network`,
/// which keeps it restorable. None when the radio holds nothing to erase: no network, or this
/// network.
async fn other_network(
    app: &App,
    (id, expected): (Uuid, i64),
    snapshot: &Snapshot,
    observed: &backup_radio::Inspection,
    named: &CoordinatorIdentity,
) -> ApiResult<Option<CoordinatorIdentity>> {
    let held = match &observed.identity {
        Some(held) if observed.network_id.is_some() => held,
        _ => return Ok(None),
    };
    if snapshot
        .network
        .coordinator_identity
        .as_ref()
        .is_some_and(|own| same_identity(own, held))
    {
        return Ok(None);
    }
    if !same_identity(held, named) {
        return Err(fail(
            "coordinator_not_blank",
            "The radio holds another network than the one named in erase_other_network; nothing was written.",
        )
        .with_details(serde_json::json!({"radio_holds": held})));
    }
    let (reply, receive) = oneshot::channel();
    control(
        app,
        Control::Holder {
            id,
            expected,
            identity: held.clone(),
            reply,
        },
    )
    .await?;
    if let Some(owner) = receive.await.map_err(|_| ApiError::unavailable())? {
        return Err(fail(
            "coordinator_not_blank",
            "The radio holds a network of this gateway, which erase_other_network never erases: name it in replace_network, which keeps it restorable. Nothing was written.",
        )
        .with_details(serde_json::json!({"radio_holds": held, "held_by": owner})));
    }
    Ok(Some(held.clone()))
}
/// Everything a restore decides before any intent is pinned or radio written.
struct Plan {
    floor: Option<crate::backup_native_ember::CounterBound>,
    incomplete: Vec<String>,
    firmware_changed: bool,
    blank: bool,
    /// The network moves to a radio of another type: the checkpoint is rewritten into the
    /// destination writer's form first.
    convert: Option<migration::Destination>,
    /// The radio takes the network's coordinator address before anything else is written.
    adopt_address: bool,
}
/// The radio's tables cannot hold a record as it is (a restore of the radio's own type, which
/// keeps every key, or an unfinished restore's pinned record).
fn table_refusal(error: anyhow::Error) -> ApiError {
    fail(
        "restore_incompatible",
        &format!("This radio cannot hold the network: {error}. Nothing was written."),
    )
}
/// `resuming`: the restore continues the unresolved one whose source is pinned, as it was
/// accepted when it began. `capacity`: the tables of a Z-Stack radio, when it reported them.
fn plan(
    checkpoint: &Checkpoint,
    snapshot: &Snapshot,
    observed: &backup_radio::Inspection,
    accepted: &Acceptance,
    resuming: bool,
    capacity: Option<&migration::TableCapacity>,
) -> ApiResult<Plan> {
    let network = snapshot.network.id;
    // The host stack writes its own record, which keeps the coordinator address on any radio
    // co-processor; which radio serves it is the request's decision.
    let host = backup_radio::host_stack(&snapshot.config.backend);
    let coordinator = checkpoint.security.identity().coordinator_ieee;
    if !resuming
        && (migration::family(&checkpoint.metadata.backend)
            != migration::family(&snapshot.config.backend)
            || observed.security_restore && !host && observed.coordinator_ieee != coordinator)
    {
        return plan_move(checkpoint, snapshot, observed, accepted, capacity);
    }
    // An unfinished restore whose radio is blank again but lost the coordinator address (Z-Stack
    // returns it to the factory address with its configuration defaults) takes the address again
    // before the pinned record is written, once the request names the radio.
    let readopt = resuming
        && observed.security_restore
        && observed.network_id.is_none()
        && observed.coordinator_ieee != coordinator
        && migration::Destination::of(&snapshot.config.backend)
            .is_some_and(|d| d != migration::Destination::HostStack);
    if readopt && accepted.radio.as_deref() != Some(observed.coordinator_ieee.as_str()) {
        let radio = &observed.coordinator_ieee;
        return Err(ApiError::new(
            409,
            "radio_changed",
            format!(
                "The unfinished restore's radio holds nothing of it and answers with its own address {radio}, not the network's coordinator address {coordinator}. It can take the coordinator address again before the same record is written: repeat the request with adopt_radio naming {radio}; nothing was written."
            ),
        )
        .with_details(serde_json::json!({"radio_change":{"coordinator_ieee":coordinator,"radio":radio}})));
    }
    if !observed.security_restore || (!host && !readopt && observed.coordinator_ieee != coordinator)
    {
        return Err(fail(
            "restore_incompatible",
            "Coordinator identity or restore capability does not match the private checkpoint.",
        ));
    }
    if let Some(capacity) = capacity {
        migration::zstack_fits(&checkpoint.security, capacity).map_err(table_refusal)?;
    }
    if host && !resuming {
        let recorded = checkpoint
            .security
            .stack_specific
            .zhs
            .as_ref()
            .and_then(|z| z.radio)
            .map(|r| r.external());
        radio_change(&coordinator, recorded.as_deref(), observed, accepted)?;
    }
    // A radio co-processor's firmware holds no host-stack network, so it may differ freely.
    let firmware_changed = !host && observed.firmware != checkpoint.metadata.firmware;
    if firmware_changed {
        firmware_change(
            checkpoint,
            &snapshot.config,
            &observed.firmware,
            accepted.firmware.as_ref(),
            resuming,
        )?;
    }
    // Native writes use the checkpoint's measured bound; none means no established freshness.
    let floor = if backup_radio::native(&snapshot.config.backend) {
        Some(
            checkpoint
                .native
                .as_ref()
                .and_then(|n| n.counter_bound)
                .ok_or_else(|| {
                    fail(
                        "checkpoint_stale",
                        "The checkpoint lacks a measured outgoing-counter bound; stop the network to capture a fresh one.",
                    )
                })?,
        )
    } else {
        None
    };
    // Refuse unsupported native security state before any intent is pinned or radio written.
    // An interrupted restore was accepted when it began.
    let incomplete = if resuming {
        incomplete_devices(checkpoint)
    } else {
        accept_incomplete(checkpoint, &accepted.devices)?
    };
    let blank = observed.network_id.is_none();
    if !blank
        && (!resuming
            || observed.network_id != Some(network)
            || observed.identity.as_ref() != Some(&checkpoint.security.identity()))
    {
        return Err(fail(
            "coordinator_not_blank",
            "The coordinator already contains a network; explicit migration is required to replace occupied state, or replace_network naming another stopped network of this gateway that it holds.",
        )
        .with_details(serde_json::json!({"radio_holds": observed.identity})));
    }
    // A record converted from another radio type writes its keys at consecutive slots and
    // accepts the flags the firmware adds, as onto other firmware.
    let converted = checkpoint.native.as_ref().is_some_and(|n| n.converted);
    Ok(Plan {
        floor,
        incomplete,
        firmware_changed: firmware_changed || converted,
        blank,
        convert: None,
        adopt_address: readopt,
    })
}
/// A restore onto a radio of another type, or onto a radio of the same type with another
/// address. The requester names both firmware identities (`accept_firmware_change`) for another
/// type and the radio (`adopt_radio`) for another address; the radio then takes the network's
/// coordinator address, so devices keep their trust center and parent.
fn plan_move(
    checkpoint: &Checkpoint,
    snapshot: &Snapshot,
    observed: &backup_radio::Inspection,
    accepted: &Acceptance,
    capacity: Option<&migration::TableCapacity>,
) -> ApiResult<Plan> {
    let config = &snapshot.config;
    let from = &checkpoint.metadata;
    let coordinator = checkpoint.security.identity().coordinator_ieee;
    let source_family = migration::family(&from.backend);
    let other_type = source_family != migration::family(&config.backend);
    let Some(destination) = migration::Destination::of(&config.backend)
        .filter(|d| migration::movable(source_family, *d))
    else {
        return Err(ApiError::new(
            422,
            "migration_unsupported",
            format!(
                "A {} checkpoint cannot be written onto a {} coordinator: networks move between Z-Stack, EmberZNet, ZigbeeHostStack, deCONZ and ESPZB radios, and a deCONZ or ESPZB network, whose snapshot holds no devices, not onto ZigbeeHostStack. Nothing was written.",
                from.backend, config.backend
            ),
        ));
    };
    if !observed.security_restore {
        return Err(fail(
            "restore_incompatible",
            "This radio's firmware cannot take a restore (Z-Stack 3.x.0, EmberZNet, deCONZ firmware that reports its frame counter, ESPZB firmware with backup and restore, or a ZigbeeHostStack radio co-processor is needed); nothing was written.",
        ));
    }
    // An occupied radio is reported before the move is reviewed: which network it holds decides
    // whether the move can go ahead at all.
    if observed.network_id.is_some() {
        return Err(fail(
            "coordinator_not_blank",
            "The radio already holds a network; a network moves only onto a radio without one, or onto the radio of another stopped network of this gateway named in replace_network. Nothing was written.",
        )
        .with_details(serde_json::json!({"radio_holds": observed.identity})));
    }
    let bound = migration::checkpoint_bound(checkpoint).map_err(|_| {
        fail(
            "checkpoint_stale",
            "The checkpoint lacks a measured outgoing-counter bound; stop the network to capture a fresh one.",
        )
    })?;
    let priority = snapshot.key_priority(&checkpoint.security);
    let left_out = if other_type {
        let mut left_out = migration::convert(
            &checkpoint.security,
            checkpoint.native.as_deref(),
            bound,
            destination,
            &observed.firmware,
            &snapshot.roles,
            &snapshot.recorded,
            capacity.map(|c| (c, priority.as_slice())),
        )
        .map_err(|error| {
            ApiError::new(
                422,
                "migration_unsupported",
                format!("The checkpoint cannot be written onto this radio type: {error}. Nothing was written."),
            )
        })?
        .left_out;
        left_out.source_without_device_tables = matches!(source_family, "deconz" | "espzb");
        left_out
    } else {
        // The same radio type keeps every key: its tables must hold them all.
        if let Some(capacity) = capacity {
            migration::zstack_fits(&checkpoint.security, capacity).map_err(table_refusal)?;
        }
        migration::LeftOut::default()
    };
    let other_address = destination != migration::Destination::HostStack
        && observed.coordinator_ieee != coordinator;
    let label = |raw: &str| crate::firmware_label::label(raw).unwrap_or_else(|| raw.to_owned());
    let mut details = serde_json::json!({
        "radio_move": {"from_driver": from.backend, "to_driver": config.backend,
            "from": from.firmware, "to": observed.firmware, "from_label": label(&from.firmware),
            "to_label": label(&observed.firmware), "coordinator_ieee": coordinator,
            "radio": observed.coordinator_ieee, "address_written": other_address,
            "left_out": left_out},
        "radio_change": {"coordinator_ieee": coordinator, "radio": observed.coordinator_ieee}
    });
    if let Some(capacity) = capacity {
        details["radio_move"]["radio_tables"] = serde_json::json!(capacity);
    }
    if other_type
        && !accepted
            .firmware
            .as_ref()
            .is_some_and(|f| f.from == from.firmware && f.to == observed.firmware)
    {
        return Err(ApiError::new(
            409,
            "radio_type_changed",
            format!(
                "This network's last snapshot was taken on a {} radio ({}); the radio attached now is a {} radio ({}). The network key, counters and devices with their own link keys can be moved onto it, keeping the coordinator address {coordinator}: repeat the request with accept_firmware_change naming both firmware versions{}; nothing was written.",
                from.backend,
                from.firmware,
                config.backend,
                observed.firmware,
                if other_address {
                    format!(" and adopt_radio naming {}", observed.coordinator_ieee)
                } else {
                    String::new()
                }
            ),
        )
        .with_details(details));
    }
    if other_address && accepted.radio.as_deref() != Some(observed.coordinator_ieee.as_str()) {
        return Err(ApiError::new(
            409,
            "radio_changed",
            format!(
                "This network's coordinator address is {coordinator}, and the radio attached now is {}. The radio can take the network's address, so devices stay paired: repeat the request with adopt_radio naming {}; nothing was written.",
                observed.coordinator_ieee, observed.coordinator_ieee
            ),
        )
        .with_details(details));
    }
    let firmware_changed = observed.firmware != from.firmware;
    if !other_type && firmware_changed {
        firmware_change(
            checkpoint,
            config,
            &observed.firmware,
            accepted.firmware.as_ref(),
            false,
        )?;
    }
    let incomplete = if other_type {
        accept_devices(
            migration::zigbee4_devices(&checkpoint.security, checkpoint.native.as_deref()),
            &accepted.devices,
        )?
    } else {
        accept_incomplete(checkpoint, &accepted.devices)?
    };
    // The same EmberZNet type keeps its native writer and measured bound.
    let floor = (!other_type && backup_radio::native(&config.backend))
        .then(|| checkpoint.native.as_ref().and_then(|n| n.counter_bound))
        .flatten();
    Ok(Plan {
        floor,
        incomplete,
        firmware_changed: firmware_changed || other_type,
        blank: true,
        convert: other_type.then_some(destination),
        adopt_address: other_address,
    })
}
/// Whether the latest checkpoint can restore a radio a start inspection found blank, without
/// writing anything: available, available once the requester accepts what it changes, or
/// unavailable with why.
pub(crate) async fn restore_choice(
    store: &crate::storage::Store,
    snapshot: &Snapshot,
    observed: &backup_radio::Inspection,
) -> BlankChoice {
    // The radio's tables are read by the recovery's own review, which a start does not wait for.
    let checked = match source(store, snapshot, false).await {
        Ok((checkpoint, _)) => plan(
            &checkpoint,
            snapshot,
            observed,
            &Acceptance::default(),
            snapshot.pending.is_some(),
            None,
        ),
        Err(error) => Err(error),
    };
    match checked {
        Ok(_) => BlankChoice::available(),
        // These restore once the requester names what they accept.
        Err(error)
            if error.code == "checkpoint_incomplete"
                || error.code == "radio_changed"
                || error.code == "radio_type_changed"
                || error.code == "firmware_changed"
                    && error.details.as_ref().is_some_and(|d| {
                        d["firmware_change"]["restorable"] == serde_json::json!(true)
                    }) =>
        {
            BlankChoice {
                available: true,
                reason: None,
                confirmation: Some(error.code),
            }
        }
        Err(error) => BlankChoice::unavailable(&error.code),
    }
}
/// Gives the blank radio the network's coordinator address and inspects it again.
async fn adopt_address(
    snapshot: &Snapshot,
    coordinator: crate::coordinator_backup::Hex<8>,
) -> ApiResult<backup_radio::Inspection> {
    backup_radio::adopt_address(&snapshot.config, coordinator, snapshot.deadline)
        .await
        .map_err(|error| {
            tracing::warn!(network=%snapshot.network.id, error=%format!("{error:#}"), "the radio did not take the coordinator address");
            fail(
                "address_unavailable",
                "The radio could not take the network's coordinator address, so nothing else was written. An EmberZNet radio needs firmware with the rewritable address token.",
            )
        })?;
    let observed = backup_radio::inspect(&snapshot.config, snapshot.deadline)
        .await
        .map_err(|error| {
            tracing::warn!(network=%snapshot.network.id, error=%format!("{error:#}"), "coordinator inspection failed");
            fail(
                "coordinator_inspection_failed",
                "Could not establish coordinator state after it took the network's address; nothing else was written.",
            )
        })?;
    if observed.coordinator_ieee != coordinator.external() || observed.network_id.is_some() {
        return Err(fail(
            "restore_incompatible",
            "The radio did not keep the network's coordinator address; nothing else was written.",
        ));
    }
    Ok(observed)
}
/// The source a converted restore pins: the record rewritten for the destination's writer,
/// bound to the destination radio and its firmware, and fitted to its tables as reviewed.
#[allow(clippy::too_many_arguments)]
fn converted(
    snapshot: &Snapshot,
    observed: &backup_radio::Inspection,
    source: &crate::coordinator_backup::Backup,
    native: Option<&crate::backup_native_ember::Extra>,
    bound: crate::backup_native_ember::CounterBound,
    destination: migration::Destination,
    captured_at: String,
    capacity: Option<&migration::TableCapacity>,
) -> ApiResult<(Checkpoint, migration::LeftOut)> {
    let network = snapshot.network.id;
    let priority = snapshot.key_priority(source);
    let converted = migration::convert(
        source,
        native,
        bound,
        destination,
        &observed.firmware,
        &snapshot.roles,
        &snapshot.recorded,
        capacity.map(|c| (c, priority.as_slice())),
    )
    .map_err(|error| {
        ApiError::new(
            422,
            "migration_unsupported",
            format!(
                "The backup cannot be written onto this radio type: {error}. Nothing was written."
            ),
        )
    })?;
    // Pinned against the network as it is: the radio that owns its identity until the restore
    // completes (an import names the radio it is written onto).
    let owner = snapshot
        .network
        .identity_coordinator_id
        .or(snapshot.network.coordinator_id)
        .unwrap_or(network);
    let mut checkpoint = Checkpoint {
        metadata: Metadata {
            network_id: network,
            coordinator_id: owner,
            backend: snapshot.config.backend.clone(),
            firmware: observed.firmware.clone(),
            captured_at,
            sha256: String::new(),
            restorable: true,
        },
        security: converted.backup,
        native: converted.native.map(Box::new),
    };
    checkpoint
        .encoded()
        .map_err(|_| ApiError::invalid("The converted coordinator state is not valid."))?;
    Ok((checkpoint, converted.left_out))
}
/// What a `replace_network` restore erases before it writes: the named network's copy on the
/// target radio and, when the restoring network's checkpoint was taken on another radio that
/// still holds it, that copy too, so that no two radios hold the network while it is written.
struct Replacement {
    /// The target radio as it will be once erased.
    blank: backup_radio::Inspection,
    partner: Uuid,
    /// The restoring network's previous radio, which still holds the network.
    previous: Option<NetworkConfig>,
    /// What the previous radio held: `erased` (this network), `other_network`, `blank`,
    /// `in_use` (a running network's radio) or `none` (no other registered radio).
    previous_state: &'static str,
}
impl Replacement {
    /// Erases the previous radio's copy first, then the named network's copy on the target.
    async fn erase(&self, snapshot: &Snapshot) -> ApiResult<Value> {
        let failed = |error: anyhow::Error| {
            tracing::warn!(network=%snapshot.network.id, error=%format!("{error:#}"), "erasing a radio for a replacing restore failed");
            fail(
                "coordinator_erase_failed",
                "A radio could not be erased before the restore. The named network keeps its checkpoint; retry the recovery.",
            )
        };
        if let Some(config) = &self.previous {
            crate::formation::erase(config, snapshot.deadline)
                .await
                .map_err(failed)?;
        }
        crate::formation::erase(&snapshot.config, snapshot.deadline)
            .await
            .map_err(failed)?;
        Ok(
            serde_json::json!({"replaced_network": self.partner, "previous_radio": self.previous_state}),
        )
    }
}
/// Checks a `replace_network` request before anything is written: the target radio holds the
/// named network, a stopped network of this gateway that no longer uses this radio and whose
/// checkpoint keeps it (restorable, or taken on the radio it uses now), and the restoring
/// network's previous radio is checked for a copy of its own.
async fn replacement(
    app: &App,
    (id, expected): (Uuid, i64),
    snapshot: &Snapshot,
    checkpoint: &Checkpoint,
    observed: &backup_radio::Inspection,
    partner: Uuid,
) -> ApiResult<Replacement> {
    let target = snapshot.network.coordinator_id;
    let previous_radio = Some(checkpoint.metadata.coordinator_id).filter(|c| Some(*c) != target);
    let (reply, receive) = oneshot::channel();
    control(
        app,
        Control::Partner {
            id,
            expected,
            network: partner,
            previous_radio,
            reply,
        },
    )
    .await?;
    let named = receive.await.map_err(|_| ApiError::unavailable())?;
    let identity = named.network.coordinator_identity.clone().ok_or_else(|| {
        fail(
            "coordinator_not_blank",
            "The radio holds a network other than the one named in replace_network; nothing was written.",
        )
    })?;
    if observed.identity.as_ref() != Some(&identity) {
        return Err(fail(
            "coordinator_not_blank",
            "The radio holds a network other than the one named in replace_network; nothing was written.",
        ));
    }
    if named.coordinator.is_some() && named.coordinator == target {
        return Err(fail(
            "replace_unsafe",
            "The named network still uses this radio. Give it another radio, or none, in its settings first; nothing was written.",
        ));
    }
    let kept = match app
        .artifacts
        .store
        .recovery(Change::Read {
            network: partner,
            previous: false,
        })
        .await?
    {
        Outcome::Checkpoint(Some(c)) => {
            c.security.identity() == identity
                && (c.metadata.restorable || Some(c.metadata.coordinator_id) != target)
        }
        _ => false,
    };
    if !kept {
        return Err(fail(
            "replace_unsafe",
            "The named network has no checkpoint it can be restored from, so erasing its copy on this radio would lose it. Start it on this radio and stop it again to save one; nothing was written.",
        ));
    }
    let own = snapshot
        .network
        .coordinator_identity
        .as_ref()
        .ok_or_else(ApiError::unavailable)?;
    let (previous, previous_state) = match named.previous {
        None => (None, "none"),
        // A running network's radio holds that network, not this one.
        Some((_, true)) => (None, "in_use"),
        Some((config, false)) => {
            let found = backup_radio::inspect(&config, snapshot.deadline)
                .await
                .map_err(|_| {
                    fail(
                        "previous_radio_unreachable",
                        "The radio this network was last saved on could not be checked, so it may still hold the network; nothing was written. Connect it, or remove it from the registered radios.",
                    )
                })?;
            match found.identity {
                Some(held) if held == *own => (Some(config), "erased"),
                Some(_) => (None, "other_network"),
                None => (None, "blank"),
            }
        }
    };
    let mut blank = observed.clone();
    blank.network_id = None;
    blank.identity = None;
    Ok(Replacement {
        blank,
        partner,
        previous,
        previous_state,
    })
}
pub(crate) async fn execute(
    app: &App,
    id: Uuid,
    expected: i64,
    accepted: &Acceptance,
) -> ApiResult<()> {
    let (reply, receive) = oneshot::channel();
    control(
        app,
        Control::Snapshot {
            id,
            expected,
            reply,
        },
    )
    .await?;
    let snapshot = receive.await.map_err(|_| ApiError::unavailable())?;
    let network = snapshot.network.id;
    let inspect = async || {
        backup_radio::inspect(&snapshot.config, snapshot.deadline)
            .await
            .map_err(|error| {
                tracing::warn!(network=%snapshot.network.id, error=%format!("{error:#}"), "coordinator inspection failed");
                fail(
                    "coordinator_inspection_failed",
                    "Could not establish coordinator state; no restore was attempted.",
                )
            })
    };
    // A host-stack network this host still holds needs no restore and no checkpoint, only
    // another radio co-processor; a record older than the network is replaced like any older
    // copy below.
    let early = if backup_radio::host_stack(&snapshot.config.backend) && snapshot.pending.is_none()
    {
        let observed = inspect().await?;
        if observed.network_id.is_some()
            && !outdated(
                &app.artifacts.store,
                &snapshot.network,
                &snapshot.config.backend,
                assigned_radio(&snapshot.network),
            )
            .await?
        {
            return move_host_network(app, (id, expected), &snapshot, &observed, accepted).await;
        }
        Some(observed)
    } else {
        None
    };
    // Settings changed since an unresolved restore began: it is reviewed again here.
    let changed = target_changed(&snapshot);
    let (checkpoint, bounded) =
        source(&app.artifacts.store, &snapshot, accepted.source_retired).await?;
    let mut observed = match early {
        Some(observed) => observed,
        None => inspect().await?,
    };
    // The radio holds an older copy of this network than its latest checkpoint, from before the
    // network moved away: the restore is planned against the radio as it will be once that copy
    // is erased, and erases it only after the request accepted the plan.
    let older_copy = (snapshot.pending.is_none() || changed)
        && observed.identity.is_some()
        && observed.identity == snapshot.network.coordinator_identity
        && checkpoint.outdates(
            &snapshot.network,
            &snapshot.config.backend,
            assigned_radio(&snapshot.network),
        );
    // An unfinished move whose radio holds nothing of it is reviewed again from the network's
    // own checkpoint, like a new move: the review is returned until this request accepts it,
    // and an accepted plan replaces the journaled one. Nothing runs without that acceptance.
    // An unresolved restore whose radio settings changed is reviewed the same way, from the
    // checkpoint `source` chose for it.
    let superseded = match &snapshot.pending {
        Some(intent) if changed => Some((None, intent.operation_id)),
        Some(intent) if observed.network_id.is_none() => {
            moved_from(&app.artifacts.store, &snapshot)
                .await?
                .map(|original| (Some(original), intent.operation_id))
        }
        _ => None,
    };
    let (checkpoint, replaces, bounded) = match superseded {
        Some((Some(original), operation)) => (original, Some(operation), false),
        Some((None, operation)) => (checkpoint, Some(operation), bounded),
        None => (checkpoint, None, bounded),
    };
    let resuming = snapshot.pending.is_some() && replaces.is_none();
    // Another network's copy on the radio is erased only after the whole restore was planned
    // against the radio as it will be once blank.
    let replace = match accepted.replace {
        Some(partner) if !resuming && observed.network_id.is_some() && !older_copy => Some(
            replacement(
                app,
                (id, expected),
                &snapshot,
                &checkpoint,
                &observed,
                partner,
            )
            .await?,
        ),
        _ => None,
    };
    // A network no network of this gateway owns is erased only when the request names it, and
    // only after the whole restore was planned against the radio as it will be once blank.
    let other = match &accepted.erase {
        Some(named) if !resuming && !older_copy => {
            other_network(app, (id, expected), &snapshot, &observed, named).await?
        }
        _ => None,
    };
    // A Z-Stack restore forms a temporary network before it writes the network over it; one
    // interrupted in between left that network on the radio. Its identity follows from the
    // restore's operation, so the resumed restore recognizes it, erases it and writes again,
    // while any other network on the radio is still refused.
    let own_temporary = resuming && temporary_of(&snapshot, &checkpoint, &observed);
    let blank_copy = (older_copy || own_temporary || other.is_some()).then(|| cleared(&observed));
    let planned = match (&replace, &blank_copy) {
        (Some(r), _) => &r.blank,
        (None, Some(blank)) => blank,
        (None, None) => &observed,
    };
    // A radio that will be written reports its tables first, so the review shows what they
    // cannot hold and the writer writes exactly the reviewed record. A checkpoint of this radio
    // type restored onto a radio with its address and firmware build was read from tables of
    // these sizes, so that common restore costs no further requests.
    let own_build = snapshot.pending.is_none()
        && replace.is_none()
        && migration::family(&checkpoint.metadata.backend)
            == migration::family(&snapshot.config.backend)
        && planned.coordinator_ieee == checkpoint.security.identity().coordinator_ieee
        && planned.firmware == checkpoint.metadata.firmware;
    let capacity = if planned.network_id.is_none() && planned.security_restore && !own_build {
        backup_radio::table_capacity(&snapshot.config, snapshot.deadline)
            .await
            .map_err(|error| {
                tracing::warn!(network=%network, error=%format!("{error:#}"), "the radio's tables could not be read");
                fail(
                    "coordinator_inspection_failed",
                    "Could not read the radio's device and key tables; nothing was written.",
                )
            })?
    } else {
        None
    };
    let Plan {
        floor,
        incomplete,
        firmware_changed,
        blank,
        convert,
        adopt_address: adopt,
    } = plan(
        &checkpoint,
        &snapshot,
        planned,
        accepted,
        resuming,
        capacity.as_ref(),
    )
    .map_err(|error| match &other {
        _ if older_copy => replaces_outdated(error),
        Some(held) => erases_other(error, held),
        None => error,
    })
    .map_err(|error| {
        if replaces.is_some() {
            reviewed_again(error)
        } else {
            error
        }
    })?;
    // An unfinished restore's earlier attempts may have used counters above its record's
    // bound; the radio was inspected, so it no longer runs them. A write onto the blank radio,
    // also by a move that replaces the restore, starts above them. A readback-only
    // verification writes no counters: it measures the radio, which continues from its own.
    let retry = if blank {
        retry_floor(snapshot.pending.as_ref())?
    } else {
        None
    };
    let mut details = Value::Null;
    if let Some(blank) = &blank_copy {
        control(app, Control::Check { id, expected }).await?;
        let erased = if other.is_some() {
            Erased::OtherNetwork
        } else {
            Erased::OlderCopy
        };
        observed = erase_held(
            &snapshot,
            blank,
            checkpoint.security.coordinator_ieee,
            erased,
        )
        .await?;
        match &other {
            Some(held) => details["other_network_erased"] = serde_json::json!(held),
            None => {
                details[if own_temporary {
                    "temporary_network_erased"
                } else {
                    "outdated_copy_erased"
                }] = Value::Bool(true)
            }
        }
    }
    if let Some(replace) = replace {
        control(app, Control::Check { id, expected }).await?;
        details = replace.erase(&snapshot).await?;
        observed = inspect().await?;
        if observed.network_id.is_some()
            || observed.coordinator_ieee != replace.blank.coordinator_ieee
        {
            return Err(fail(
                "coordinator_not_blank",
                "The radio still holds a network after it was erased; nothing else was written.",
            ));
        }
    }
    // A next network key the source distributed but never switched to is left out.
    if checkpoint
        .native
        .as_ref()
        .is_some_and(|n| n.alternate_dropped())
    {
        details["alternate_network_key_dropped"] = Value::Bool(true);
    }
    if adopt || convert.is_some() {
        control(app, Control::Check { id, expected }).await?;
    }
    if adopt {
        observed = adopt_address(&snapshot, checkpoint.security.coordinator_ieee).await?;
        details["address_written"] = Value::Bool(true);
    }
    let (checkpoint, floor, retry) = match convert {
        Some(destination) => {
            // Bounded by the source's own counter rule, checked by the plan, and above what
            // the attempts of a move it replaces spent: the converted record carries that.
            let bound =
                migration::checkpoint_bound(&checkpoint).map_err(|_| ApiError::unavailable())?;
            let bound = retry.map_or(bound, |r| bound.higher(r));
            let (derived, mut left_out) = converted(
                &snapshot,
                &observed,
                &checkpoint.security,
                checkpoint.native.as_deref(),
                bound,
                destination,
                checkpoint.metadata.captured_at.clone(),
                capacity.as_ref(),
            )?;
            left_out.source_without_device_tables = matches!(
                migration::family(&checkpoint.metadata.backend),
                "deconz" | "espzb"
            );
            details["radio_move"] = serde_json::json!({"from_driver": checkpoint.metadata.backend,
                "to_driver": snapshot.config.backend, "from": checkpoint.metadata.firmware,
                "to": observed.firmware, "left_out": left_out});
            if let Some(capacity) = &capacity {
                details["radio_move"]["radio_tables"] = serde_json::json!(capacity);
            }
            let source = derived.metadata.clone();
            control(
                app,
                Control::Begin {
                    id,
                    expected,
                    source,
                    derived: Some(Box::new(derived)),
                    target_ieee: None,
                    replaces,
                },
            )
            .await?;
            // Write from exactly what the journal holds.
            let pinned = pinned(&app.artifacts.store, network, id).await?;
            let floor = pinned.native.as_ref().and_then(|n| n.counter_bound);
            (pinned, floor, None)
        }
        // A record raised by the time since its capture is journaled as raised, so that a
        // resumed restore writes the same counters.
        None if bounded => {
            let source = checkpoint.metadata.clone();
            control(
                app,
                Control::Begin {
                    id,
                    expected,
                    source,
                    derived: Some(checkpoint),
                    target_ieee: None,
                    replaces,
                },
            )
            .await?;
            let pinned = pinned(&app.artifacts.store, network, id).await?;
            (pinned, floor, retry)
        }
        // A restore reviewed again replaces the unfinished one, journaled above every counter
        // that one's attempts used or may have used.
        None if replaces.is_some() => {
            let record = raised(checkpoint, retry)?;
            let source = record.metadata.clone();
            control(
                app,
                Control::Begin {
                    id,
                    expected,
                    source,
                    derived: Some(record),
                    target_ieee: None,
                    replaces,
                },
            )
            .await?;
            let pinned = pinned(&app.artifacts.store, network, id).await?;
            (pinned, floor, retry)
        }
        None => {
            control(
                app,
                Control::Begin {
                    id,
                    expected,
                    source: checkpoint.metadata.clone(),
                    derived: None,
                    target_ieee: None,
                    replaces,
                },
            )
            .await?;
            (checkpoint, floor, retry)
        }
    };
    let mut metadata = checkpoint.metadata.clone();
    let authorization = Authorization::new((id, expected));
    // The journaled restore's operation: a resumed one keeps the operation that began it.
    let operation = match &snapshot.pending {
        Some(intent) if resuming => intent.operation_id,
        _ => id,
    };
    let written = restore_written(
        app,
        &authorization,
        &snapshot,
        &observed,
        checkpoint,
        (floor, retry, blank, firmware_changed),
        operation,
    )
    .await;
    let (actual, native) = match written {
        Ok(written) => written,
        // Nothing of the restore reached the radio: the intent this request journaled goes
        // with its failed receipt. An unfinished restore taken up again keeps its journal.
        Err(error) if !resuming && !authorization.granted() => {
            return Err(release(app, id, error).await);
        }
        Err(error) => return Err(error),
    };
    metadata.captured_at = now();
    // A formed native target transmits immediately; its readback is not a stopped-source bound.
    metadata.restorable = native.is_none();
    metadata.firmware = observed.firmware;
    metadata.coordinator_id = snapshot.network.coordinator_id.unwrap_or(network);
    metadata.backend = snapshot.config.backend.clone();
    control(
        app,
        Control::Finish {
            id,
            expected,
            checkpoint: Box::new(Checkpoint {
                metadata,
                security: actual,
                native,
            }),
            incomplete,
            details,
        },
    )
    .await?;
    // The network now lives on a radio that holds it itself: a host-stack record of it on this
    // host could only start it again from older counters, so it is retired.
    if !backup_radio::host_stack(&snapshot.config.backend)
        && let Err(error) = backup_radio::retire_host_record(network).await
    {
        // The start inspection refuses that record anyway: the checkpoint now names this radio.
        tracing::warn!(%network, error=%format!("{error:#}"), "the host-stack record of a network that moved away was not deleted");
    }
    Ok(())
}
/// The source journaled for this restore, as the store holds it.
async fn pinned(
    store: &crate::storage::Store,
    network: Uuid,
    id: Uuid,
) -> ApiResult<Box<Checkpoint>> {
    let Outcome::Pending(Some(p)) = store.recovery(Change::Pending { network }).await? else {
        return Err(ApiError::unavailable());
    };
    if p.intent.operation_id != id {
        return Err(fail(
            "restore_target_changed",
            "The pinned restore source changed.",
        ));
    }
    Ok(Box::new(Checkpoint {
        metadata: p.intent.source,
        security: p.security,
        native: p.native,
    }))
}
/// Ends a recovery whose writer failed before its first write with `error`: the intent it
/// journaled is removed with its failed receipt. Should that not be recorded, the intent
/// stays and the recovery ends unresolved with `error` as its cause.
async fn release(app: &App, id: Uuid, error: ApiError) -> ApiError {
    let released = control(
        app,
        Control::Release {
            id,
            error: error.operation_error(),
        },
    )
    .await;
    if let Err(refused) = released {
        tracing::warn!(operation = %id, code = %refused.code, "the intent of a restore that wrote nothing was kept");
    }
    error
}
/// Writes the journaled source onto the radio, or verifies an interrupted restore by readback
/// only, and returns the independent readback. `authorization` records whether a writer
/// passed its check before the first write. `retry` raises the counters a write onto a blank
/// radio starts from above what earlier attempts of the restore spent; a readback-only
/// verification checks the radio against the journaled source as it is.
async fn restore_written(
    app: &App,
    authorization: &Authorization,
    snapshot: &Snapshot,
    observed: &backup_radio::Inspection,
    checkpoint: Box<Checkpoint>,
    (floor, retry, blank, firmware_changed): (
        Option<crate::backup_native_ember::CounterBound>,
        Option<crate::backup_native_ember::CounterBound>,
        bool,
        bool,
    ),
    operation: Uuid,
) -> ApiResult<(
    crate::coordinator_backup::Backup,
    Option<Box<crate::backup_native_ember::Extra>>,
)> {
    let (id, expected) = (authorization.id, authorization.expected);
    if let Some(floor) = floor {
        let (actual, extra) = native_recover(
            app,
            authorization,
            &snapshot.config,
            snapshot.deadline,
            (blank, firmware_changed),
            *checkpoint,
            (floor, retry),
        )
        .await?;
        return Ok((actual, Some(Box::new(extra))));
    }
    // deCONZ and ESPZB writers run the network before their readback; the others do not
    // transmit under the network key while they restore.
    let transmits = backup_radio::parameters(&snapshot.config.backend);
    if blank {
        let mut record = checkpoint.security;
        if let Some(floor) = retry {
            migration::raise_record(&mut record, floor);
        }
        let start = record_counters(&record);
        let written = backup_radio::restore_checked(
            &snapshot.config,
            observed,
            &record,
            snapshot.deadline,
            operation,
            || async {
                if transmits {
                    authorization.begin(app, start).await
                } else {
                    authorization.check(app).await
                }
            },
        )
        .await;
        return match written {
            Ok(actual) => Ok((actual, None)),
            Err(error) => {
                // A completed deCONZ or ESPZB readback took the network off the air, and its
                // counter bounds every one the attempt used.
                if authorization.started().is_some()
                    && let Some(readback) = error.downcast_ref::<backup_radio::Readback>()
                {
                    record_spent(app, (id, expected), readback.counters).await;
                }
                Err(authorization.failure(&error))
            }
        };
    }
    control(app, Control::Check { id, expected }).await?;
    let (actual, firmware) = backup_radio::capture(
        &snapshot.config,
        &checkpoint.security.identity(),
        snapshot.deadline,
    )
    .await
    .map_err(|error| {
        tracing::warn!(error = %format!("{error:#}"), operation = %id, "coordinator readback after an interrupted restore failed");
        fail(
            "coordinator_readback_failed",
            "Could not verify the coordinator after an interrupted restore.",
        )
    })?;
    if firmware != observed.firmware
        || !backup_radio::restored_matches(&checkpoint.security, &actual)
    {
        // A deCONZ or ESPZB capture took the network off the air; its counter bounds every one
        // the radio used, also for an earlier attempt that left it running.
        if transmits {
            record_spent(app, (id, expected), record_counters(&actual)).await;
        }
        return Err(fail(
            "restore_readback_mismatch",
            "Coordinator security differs from the pinned restore source; no overwrite was attempted.",
        ));
    }
    Ok((actual, None))
}
/// Imports another application's coordinator backup into a network without a coordinator
/// identity. A radio that holds the backup's network is only read and adopted; a blank radio
/// takes the network's coordinator address and the backup, rewritten for its writer with every
/// outgoing counter at the backup's bound, under the restore journal. Everything is checked
/// before the first write, and a check-only request stops there.
pub(crate) async fn import(
    app: &App,
    id: Uuid,
    expected: i64,
    request: Box<ImportRequest>,
) -> ApiResult<()> {
    let request = *request;
    let mut records = request.records;
    let (reply, receive) = oneshot::channel();
    control(
        app,
        Control::Snapshot {
            id,
            expected,
            reply,
        },
    )
    .await?;
    let snapshot = receive.await.map_err(|_| ApiError::unavailable())?;
    let network = snapshot.network.id;
    let imported = &request.imported;
    let backup = &imported.backup;
    let identity = backup.identity();
    let observed = backup_radio::inspect(&snapshot.config, snapshot.deadline)
        .await
        .map_err(|error| {
            tracing::warn!(network=%snapshot.network.id, error=%format!("{error:#}"), "coordinator inspection failed");
            fail(
                "coordinator_inspection_failed",
                "Could not establish coordinator state; nothing was imported.",
            )
        })?;
    let host = backup_radio::host_stack(&snapshot.config.backend);
    let holds = match &observed.identity {
        None => "nothing",
        Some(held) if *held == identity => "this_network",
        Some(_) => "other_network",
    };
    let destination = migration::Destination::of(&snapshot.config.backend);
    let bound = imported.bound(chrono::Utc::now());
    let address_written =
        holds == "nothing" && !host && observed.coordinator_ieee != identity.coordinator_ieee;
    // A radio that would be written reports its tables, so the check shows the keys they
    // cannot hold and the import writes exactly what it showed.
    let capacity = if holds == "nothing" && observed.security_restore {
        backup_radio::table_capacity(&snapshot.config, snapshot.deadline)
            .await
            .map_err(|error| {
                tracing::warn!(network=%network, error=%format!("{error:#}"), "the radio's tables could not be read");
                fail(
                    "coordinator_inspection_failed",
                    "Could not read the radio's device and key tables; nothing was imported.",
                )
            })?
    } else {
        None
    };
    let priority = snapshot.key_priority(backup);
    let conversion = match (holds, destination, bound) {
        ("nothing", Some(d), Ok(b)) => Some(
            migration::convert(
                backup,
                None,
                b,
                d,
                &observed.firmware,
                &snapshot.roles,
                &snapshot.recorded,
                capacity.as_ref().map(|c| (c, priority.as_slice())),
            )
            .map(|c| c.left_out),
        ),
        _ => None,
    };
    let left_out = conversion.as_ref().and_then(|c| c.as_ref().ok().cloned());
    // Why nothing can be written, checked before anything is.
    let refusal = match holds {
        "this_network" => None,
        "other_network" => Some(fail(
            "coordinator_not_blank",
            "The radio holds another Zigbee network. Choose a radio without a network, or erase this one by creating a network on it; nothing was imported.",
        )),
        _ if destination.is_none() => Some(ApiError::new(
            422,
            "migration_unsupported",
            format!(
                "A backup cannot be written onto a {} radio; Z-Stack 3.x.0, EmberZNet, ZigbeeHostStack, deCONZ and ESPZB radios take one. Nothing was imported.",
                snapshot.config.backend
            ),
        )),
        _ if !observed.security_restore => Some(fail(
            "restore_incompatible",
            "This radio's firmware cannot take a restore (Z-Stack 3.x.0 is needed for Z-Stack radios); nothing was imported.",
        )),
        _ => match bound {
            Err(reason) => Some(ApiError::new(
                422,
                reason.code(),
                match reason {
                    crate::coordinator_import::Unbounded::TimeUnknown => {
                        "The backup does not say when it was written, so its frame counters cannot be raised safely; take a new backup with Zigbee2MQTT or ZHA. Nothing was imported."
                    }
                    crate::coordinator_import::Unbounded::TimeInFuture => {
                        "The backup claims a time in the future; check the clocks of both systems and take a new backup. Nothing was imported."
                    }
                    crate::coordinator_import::Unbounded::SourceCounters => {
                        "The application that wrote this backup does not record its radio's current frame counters (XBee, or a radio type zeesm does not know), so the network cannot continue safely from it. Nothing was imported."
                    }
                    crate::coordinator_import::Unbounded::Exhausted => {
                        "The backup is too old: its frame counters cannot be raised far enough to cover the time since it was written. Take a new backup. Nothing was imported."
                    }
                    crate::coordinator_import::Unbounded::NoCoordinatorBackup => {
                        "The Zigbee2MQTT data directory has no coordinator_backup.json, so its network can only be taken over from a radio that runs it. Let Zigbee2MQTT write its coordinator backup, or use the radio Zigbee2MQTT used. Nothing was imported."
                    }
                },
            )),
            Ok(_) if left_out.is_none() => Some(ApiError::new(
                422,
                "migration_unsupported",
                match &conversion {
                    Some(Err(error)) => format!(
                        "The backup cannot be written onto this radio: {error}. Nothing was imported."
                    ),
                    _ => "The backup cannot be written onto this radio type; nothing was imported."
                        .to_owned(),
                },
            )),
            Ok(_) => None,
        },
    };
    let mut devices: Vec<(String, Option<u16>)> = backup
        .devices
        .iter()
        .map(|d| {
            (
                crate::backup_native_ember::ieee_text(&d.ieee_address),
                d.nwk_address.map(|n| u16::from_be_bytes(n.0)),
            )
        })
        .collect();
    // A data directory's database names devices the coordinator's tables may not.
    for d in records.iter().flat_map(|r| &r.devices) {
        if !devices
            .iter()
            .any(|(known, _)| known.eq_ignore_ascii_case(&d.ieee))
        {
            devices.push((d.ieee.clone(), d.nwk));
        }
    }
    let report = serde_json::json!({
        "format": imported.format.name(),
        "source": backup.metadata.source,
        "source_driver": imported.family.name(),
        "created_at": imported.created_at.map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)),
        "coordinator_ieee": identity.coordinator_ieee,
        "pan_id": identity.pan_id,
        "extended_pan_id": identity.extended_pan_id,
        "channel": backup.channel,
        "devices": backup.devices.len(),
        "devices_with_link_keys": backup.devices.iter().filter(|d| d.link_key.is_some()).count(),
        "radio": {"driver": snapshot.config.backend, "firmware": observed.firmware,
            "address": observed.coordinator_ieee, "holds": holds},
        "writes_radio": holds == "nothing",
        "address_written": address_written,
        "counters_bounded": bound.is_ok(),
        "left_out": left_out,
        "importable": refusal.is_none(),
        "refusal": refusal.as_ref().map(|e| e.code.clone()),
    });
    let mut report = report;
    if let Some(capacity) = &capacity {
        report["radio_tables"] = serde_json::json!(capacity);
    }
    if let Some(summary) = request.zigbee2mqtt {
        report["zigbee2mqtt"] = summary;
    }
    if request.check_only {
        return control(
            app,
            Control::Checked {
                id,
                expected,
                result: serde_json::json!({"applied": false, "preflight": report}),
            },
        )
        .await
        .map(|_| ());
    }
    if let Some(error) = refusal {
        return Err(error.with_details(serde_json::json!({ "preflight": report })));
    }
    control(app, Control::Check { id, expected }).await?;
    if holds == "this_network" {
        // The radio runs this network already: read it, and take it only when it holds the
        // backup's network key.
        let capture = backup_radio::export(&snapshot.config, &identity, snapshot.deadline, None)
            .await
            .map_err(|_| {
                fail(
                    "coordinator_capture_failed",
                    "The radio holds this network but could not be read; nothing was imported.",
                )
            })?;
        if !capture
            .security
            .network_key
            .key
            .same(&backup.network_key.key)
        {
            return Err(fail(
                "backup_mismatch",
                "The radio holds this network under another network key than the backup; nothing was imported.",
            )
            .with_details(serde_json::json!({ "preflight": report })));
        }
        let mut devices = devices;
        for d in &capture.security.devices {
            let ieee = crate::backup_native_ember::ieee_text(&d.ieee_address);
            if !devices.iter().any(|(known, _)| *known == ieee) {
                devices.push((ieee, d.nwk_address.map(|n| u16::from_be_bytes(n.0))));
            }
        }
        let restorable =
            backup_radio::restorable(&snapshot.config.backend, capture.native.as_ref());
        let checkpoint = Checkpoint {
            metadata: Metadata {
                network_id: network,
                coordinator_id: snapshot.network.coordinator_id.unwrap_or(network),
                backend: snapshot.config.backend.clone(),
                firmware: capture.firmware,
                captured_at: now(),
                sha256: String::new(),
                restorable,
            },
            security: capture.security,
            native: capture.native.map(Box::new),
        };
        return control(
            app,
            Control::Adopted {
                id,
                expected,
                identity,
                devices,
                records: records.take(),
                checkpoint: Box::new(checkpoint),
                details: serde_json::json!({"applied": true, "radio_written": false, "preflight": report}),
            },
        )
        .await
        .map(|_| ());
    }
    // A bound exists only for a backup that states its time.
    let (Some(destination), Ok(bound), Some(created_at)) =
        (destination, bound, imported.created_at)
    else {
        return Err(ApiError::unavailable());
    };
    let observed = if address_written {
        adopt_address(&snapshot, backup.coordinator_ieee).await?
    } else {
        observed
    };
    let captured_at = created_at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let (derived, _) = converted(
        &snapshot,
        &observed,
        backup,
        None,
        bound,
        destination,
        captured_at,
        capacity.as_ref(),
    )?;
    let prepared = control(
        app,
        Control::Prepare {
            id,
            expected,
            identity,
            channel: backup.channel,
            devices,
            records: records.take(),
        },
    )
    .await?;
    let source = derived.metadata.clone();
    control(
        app,
        Control::Begin {
            id,
            expected,
            source,
            derived: Some(Box::new(derived)),
            target_ieee: None,
            replaces: None,
        },
    )
    .await?;
    let pinned = pinned(&app.artifacts.store, network, id).await?;
    let floor = pinned.native.as_ref().and_then(|n| n.counter_bound);
    let mut metadata = pinned.metadata.clone();
    // The network already took the backup's identity and devices, and the pinned record is its
    // only source: an import keeps its journal even when its writer wrote nothing.
    let (actual, native) = restore_written(
        app,
        &Authorization::new((id, expected)),
        &snapshot,
        &observed,
        pinned,
        (floor, None, true, true),
        id,
    )
    .await?;
    metadata.captured_at = now();
    metadata.restorable = native.is_none();
    metadata.firmware = observed.firmware;
    control(
        app,
        Control::Finish {
            id,
            expected,
            checkpoint: Box::new(Checkpoint {
                metadata,
                security: actual,
                native,
            }),
            incomplete: vec![],
            details: if prepared["left_out"].is_null() {
                serde_json::json!({"applied": true, "radio_written": true, "preflight": report})
            } else {
                serde_json::json!({"applied": true, "radio_written": true, "preflight": report,
                    "records_left_out": prepared["left_out"]})
            },
        },
    )
    .await?;
    Ok(())
}

/// Move a stopped host-stack network, whose state this host holds, to the radio
/// co-processor attached now: only the radio its record accepts changes, in one atomic write
/// read back afterwards. The keys, counters and devices stay; the stopped record is saved as
/// the network's checkpoint with the move.
async fn move_host_network(
    app: &App,
    (id, expected): (Uuid, i64),
    snapshot: &Snapshot,
    observed: &backup_radio::Inspection,
    accepted: &Acceptance,
) -> ApiResult<()> {
    let network = &snapshot.network;
    let identity = network
        .coordinator_identity
        .as_ref()
        .ok_or_else(ApiError::unavailable)?;
    if observed.network_id != Some(network.id) || observed.identity.as_ref() != Some(identity) {
        return Err(fail(
            "coordinator_not_blank",
            "This host holds a different network for this coordinator; explicit migration is required to replace occupied state.",
        ));
    }
    if observed.radio.as_deref() == Some(observed.coordinator_ieee.as_str()) {
        return Err(fail(
            "coordinator_not_blank",
            "The network's state is intact and the attached radio co-processor already serves it; start the network.",
        ));
    }
    radio_change(&identity.coordinator_ieee, None, observed, accepted)?;
    control(app, Control::Check { id, expected }).await?;
    let security = move_record(&snapshot.config, observed, identity, snapshot.deadline)
        .await
        .map_err(|error| {
            tracing::warn!(network=%network.id, error=%format!("{error:#}"), "host-stack network move failed");
            fail(
                "radio_move_failed",
                "The network could not be moved to this radio co-processor; its state is unchanged or already moved, and the request can be repeated.",
            )
        })?;
    let checkpoint = Checkpoint {
        metadata: Metadata {
            network_id: network.id,
            coordinator_id: network
                .identity_coordinator_id
                .or(network.coordinator_id)
                .unwrap_or(network.id),
            backend: snapshot.config.backend.clone(),
            firmware: observed.firmware.clone(),
            captured_at: now(),
            sha256: String::new(),
            // Read from the stopped network's durable record: its reservation bounds every
            // counter used before it.
            restorable: true,
        },
        security,
        native: None,
    };
    control(
        app,
        Control::Moved {
            id,
            expected,
            checkpoint: Box::new(checkpoint),
            radio: observed.coordinator_ieee.clone(),
        },
    )
    .await?;
    Ok(())
}
#[cfg(feature = "radio-zhs")]
async fn move_record(
    config: &NetworkConfig,
    observed: &backup_radio::Inspection,
    identity: &CoordinatorIdentity,
    deadline: Instant,
) -> anyhow::Result<crate::coordinator_backup::Backup> {
    crate::backends::zhs_backup::adopt(config, observed, identity, deadline).await
}
#[cfg(not(feature = "radio-zhs"))]
async fn move_record(
    _: &NetworkConfig,
    _: &backup_radio::Inspection,
    _: &CoordinatorIdentity,
    _: Instant,
) -> anyhow::Result<crate::coordinator_backup::Backup> {
    anyhow::bail!("this build does not include the host stack")
}

/// Stops the network a failed EmberZNet attempt may have left running (its readback starts the
/// network, and a failure after formation leaves it up) and saves with the pinned intent the
/// limits measured above every counter it used, from `base` at `since` on
/// ([`crate::backends::ezsp_backup::restore::stopped`]). A radio that cannot be stopped and read
/// leaves the attempt's start recorded, the conservative rule; that is logged.
#[cfg(feature = "radio-ezsp")]
async fn stop_and_record(
    app: &App,
    (id, expected): (Uuid, i64),
    config: &NetworkConfig,
    base: crate::backup_native_ember::CounterBound,
    since: Instant,
) {
    use crate::backends::ezsp_backup::restore;
    match restore::stopped(config, base, since, Instant::now() + restore::STOP_WINDOW).await {
        Ok(bound) => record_spent(app, (id, expected), bound).await,
        Err(error) => {
            tracing::warn!(operation=%id, error=%format!("{error:#}"), "the radio a failed restore attempt left was not stopped and measured; a later attempt starts above its counters by the time since that attempt began");
        }
    }
}
/// `retry`: the floor earlier attempts of the restore leave a write onto a blank radio, which
/// writes the higher of it and `floor`; a readback-only verification checks against `floor`.
#[cfg(feature = "radio-ezsp")]
pub(crate) async fn native_recover(
    app: &App,
    authorization: &Authorization,
    config: &NetworkConfig,
    deadline: Instant,
    (blank, firmware_changed): (bool, bool),
    source: Checkpoint,
    (floor, retry): (
        crate::backup_native_ember::CounterBound,
        Option<crate::backup_native_ember::CounterBound>,
    ),
) -> ApiResult<(
    crate::coordinator_backup::Backup,
    crate::backup_native_ember::Extra,
)> {
    use crate::backends::ezsp_backup;
    let (id, expected) = (authorization.id, authorization.expected);
    let extra = source.native.ok_or_else(ApiError::unavailable)?;
    if blank {
        let written = retry.map_or(floor, |r| floor.higher(r));
        let native = crate::backup_native_ember::Native {
            format: "zeesm-ember-security".into(),
            version: 1,
            coordinator: source.security,
            extra: *extra,
        };
        let result = ezsp_backup::restore::write(
            config,
            &native,
            written,
            firmware_changed,
            deadline,
            || authorization.begin(app, written),
        )
        .await;
        return match result {
            Ok(restored) => Ok(restored),
            Err(error) => {
                if let Some(since) = authorization.started() {
                    // A completed readback read the counters the radio resumed at, at or above
                    // the written floor where the firmware kept it.
                    let base = error
                        .downcast_ref::<backup_radio::Readback>()
                        .map_or(written, |r| r.counters.higher(written));
                    stop_and_record(app, (id, expected), config, base, since).await;
                }
                Err(authorization.failure(&error))
            }
        };
    }
    // Interrupted after formation: verify by readback only. The writer is never re-run on
    // occupied state.
    control(app, Control::Check { id, expected }).await?;
    // The readback starts the radio's network: the counters it resumes from are read first,
    // with networking stopped, and saved as the attempt's start, so the attempt leaves what it
    // may use even if it ends without a measurement.
    let since = Instant::now();
    let resumed = ezsp_backup::restore::stopped(config, floor, since, deadline)
        .await
        .map_err(|error| {
            tracing::warn!(error = %format!("{error:#}"), operation = %id, "EmberZNet counters before the readback of an interrupted restore could not be read");
            fail(
                "coordinator_readback_failed",
                "Could not verify the coordinator after an interrupted restore.",
            )
        })?;
    begin_attempt(app, (id, expected), resumed).await?;
    let (actual, _, readback) = match ezsp_backup::capture(
        config,
        &source.security.identity(),
        deadline,
    )
    .await
    {
        Ok(captured) => captured,
        Err(error) => {
            tracing::warn!(error = %format!("{error:#}"), operation = %id, "EmberZNet readback after an interrupted restore failed");
            stop_and_record(app, (id, expected), config, resumed, since).await;
            return Err(fail(
                "coordinator_readback_failed",
                "Could not verify the coordinator after an interrupted restore.",
            ));
        }
    };
    let restored = if firmware_changed {
        crate::backup_native_ember::restored_onto_other_firmware(
            &source.security,
            &extra,
            floor,
            &actual,
            &readback,
        )
    } else {
        crate::backup_native_ember::restored_by(&source.security, &extra, floor, &actual, &readback)
    };
    if !restored {
        // The readback left the network running from the counters it read.
        let read = backup_radio::Readback::of(&actual, readback.aps_frame_counter, since);
        stop_and_record(
            app,
            (id, expected),
            config,
            read.counters.higher(resumed),
            since,
        )
        .await;
        return Err(fail(
            "restore_readback_mismatch",
            "Coordinator security differs from the pinned restore source; no overwrite was attempted.",
        ));
    }
    Ok((actual, readback))
}

#[cfg(not(feature = "radio-ezsp"))]
pub(crate) async fn native_recover(
    _: &App,
    _: &Authorization,
    _: &NetworkConfig,
    _: Instant,
    _: (bool, bool),
    _: Checkpoint,
    _: (
        crate::backup_native_ember::CounterBound,
        Option<crate::backup_native_ember::CounterBound>,
    ),
) -> ApiResult<(
    crate::coordinator_backup::Backup,
    crate::backup_native_ember::Extra,
)> {
    Err(ApiError::new(
        422,
        "security_restore_unavailable",
        "This build does not include native Ember restoration.",
    ))
}

#[cfg(test)]
mod running_bound_tests {
    use super::*;
    use serde_json::json;

    /// A Z-Stack checkpoint captured `minutes` ago, with a device link key whose transmit
    /// counter is above the network frame counter.
    fn live(minutes: i64, frame_counter: u32) -> Box<Checkpoint> {
        let captured = chrono::Utc::now() - chrono::Duration::minutes(minutes);
        Box::new(Checkpoint {
            metadata: Metadata {
                network_id: Uuid::from_u128(1),
                coordinator_id: Uuid::from_u128(2),
                backend: "znp".into(),
                firmware: "ZNP/test@1".into(),
                captured_at: captured.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                sha256: String::new(),
                restorable: false,
            },
            security: serde_json::from_value(json!({"metadata":{"format":"zigpy/open-coordinator-backup","version":1,"source":"zeesm-test@1"},
                "coordinator_ieee":"00124b0000000001","pan_id":"1a62","extended_pan_id":"00124b0000000002","channel":15,"channel_mask":[15],"security_level":5,"nwk_update_id":0,
                "network_key":{"key":"00112233445566778899aabbccddeeff","sequence_number":0,"frame_counter":frame_counter},
                "devices":[{"ieee_address":"00158d0001020304","nwk_address":"001f","is_child":true,
                    "link_key":{"key":"0f0e0d0c0b0a09080706050403020100","rx_counter":3,"tx_counter":frame_counter + 7000}}]})).unwrap(),
            native: None,
        })
    }

    #[test]
    fn every_outgoing_counter_rises_by_the_time_since_the_capture() {
        let now = chrono::Utc::now();
        let checkpoint = live(10, 5_000);
        let captured =
            chrono::DateTime::parse_from_rfc3339(&checkpoint.metadata.captured_at).unwrap();
        let elapsed = now.signed_duration_since(captured).num_milliseconds() as u64;
        let bounded = running_bound(checkpoint, now).unwrap();
        // The highest counter (the link key's 12,000), Z-Stack's saving margin, one counter per
        // millisecond since the capture, the reading window and the queued frames.
        let expected = (12_000 + 2_500 + elapsed + 60_000 + 1_024 + 1) as u32;
        assert_eq!(bounded.security.network_key.frame_counter, expected);
        let key = bounded.security.devices[0].link_key.as_ref().unwrap();
        assert_eq!(key.tx_counter, expected);
        // Ten minutes are at least 600,000 counters above the recorded ones.
        assert!(expected > 12_000 + 600_000);
        assert!(bounded.metadata.restorable);
        assert!(crate::recovery::digest_valid(&bounded.metadata.sha256));
        // The capture time stays: the bound counts from it.
        assert_eq!(
            chrono::DateTime::parse_from_rfc3339(&bounded.metadata.captured_at).unwrap(),
            captured
        );
    }

    #[test]
    fn a_clock_behind_the_capture_or_an_exhausted_range_refuses_the_restore() {
        let ahead = live(-5, 5_000);
        assert_eq!(
            running_bound(ahead, chrono::Utc::now())
                .err()
                .map(|e| e.code),
            Some("restore_clock_behind".to_owned())
        );
        // The link key at 2^32 - 593,001 plus ten minutes and the margins passes the end.
        let old = live(10, u32::MAX - 600_000);
        assert_eq!(
            running_bound(old, chrono::Utc::now()).err().map(|e| e.code),
            Some("counter_range_exhausted".to_owned())
        );
    }
}
