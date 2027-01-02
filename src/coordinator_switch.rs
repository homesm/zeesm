//! Moving a network between its main radio and its backup radio, and taking the network off
//! a main radio that answers again after a switch. Both run on the management executor and
//! reuse the durable restore journal: a switch is a restore onto the other radio.
use crate::{
    app::{Action, App},
    backup_radio,
    config::NetworkConfig,
    configuration_apply::Command,
    coordinator_recovery::{Control as Journal, control as journal, fail},
    model::*,
    recovery::{Change, Checkpoint, Intent, Outcome},
};
use chrono::{DateTime, Utc};
use serde_json::Value;
use tokio::{sync::oneshot, time::Instant};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    /// The main radio stopped responding: restore the latest snapshot onto the backup radio.
    ToBackup,
    /// The user moves the stopped network from its backup radio back to the main radio.
    ToMain,
}
impl Direction {
    pub fn action(self) -> &'static str {
        match self {
            Self::ToBackup => "network.failover",
            Self::ToMain => "network.move_back",
        }
    }
}
pub struct Snapshot {
    pub network: Network,
    pub target: NetworkConfig,
    pub target_id: Uuid,
    pub direction: Direction,
    pub takes_address: bool,
    pub pending: Option<Intent>,
    /// Moving back: the backup radio, erased once the main radio runs the network again.
    pub release: Option<NetworkConfig>,
    pub deadline: Instant,
}
pub struct Probe {
    pub network: Network,
    pub main: NetworkConfig,
    /// Short: an unreachable radio must not hold the management executor.
    pub deadline: Instant,
}
/// Erasing needs several sessions with resets.
const ERASE_WINDOW: std::time::Duration = std::time::Duration::from_secs(30);
/// Giving a radio an address takes a few sessions with resets.
const ADOPT_WINDOW: std::time::Duration = std::time::Duration::from_secs(20);
pub enum Control {
    Snapshot {
        id: Uuid,
        expected: i64,
        reply: oneshot::Sender<Snapshot>,
    },
    Complete {
        id: Uuid,
        expected: i64,
        error: Option<ApiError>,
        address: Option<BackupAddress>,
        backup_erased: bool,
        /// Moving back: whether a rewritable taken-over address was cleared on the backup.
        address_released: Option<bool>,
        /// Devices the switch could not bring back completely.
        incomplete: Vec<String>,
    },
    Probe {
        id: Uuid,
        reply: oneshot::Sender<Probe>,
    },
    Probed {
        id: Uuid,
        main: Option<MainRadio>,
    },
}
impl Control {
    pub fn cost(&self) -> usize {
        std::mem::size_of::<Self>()
            + match self {
                Self::Complete {
                    error, incomplete, ..
                } => {
                    error.as_ref().map_or(0, |e| e.code.len() + e.message.len())
                        + incomplete.len() * 24
                }
                _ => 0,
            }
    }
}
async fn control(app: &App, command: Control) -> ApiResult<Value> {
    app.call(
        "admin",
        Action::ConfigurationControl(Command::Switch(command)),
    )
    .await
}

/// Time between the counter readings of a live snapshot and its recorded capture time.
const CAPTURE_WINDOW_MS: u64 = 60_000;
/// Refuse bounds this close to counter exhaustion; the network key would need rotating.
const COUNTER_CEILING: u32 = u32::MAX - (1 << 24);
/// Added when the backup answers with the coordinator's own address: a main radio that stays
/// powered but unreachable keeps counting from below the bound, and must not reach counters
/// the backup already used (nonce reuse under the same key and source address).
pub const SAME_ADDRESS_MARGIN: u64 = 1 << 23;

/// Outgoing counters the main radio cannot have reached when the backup takes over: the
/// snapshot's readings plus the measured rule's rate for every millisecond since, a capture
/// window and the queued-frame allowance. A bound the snapshot already carries is kept.
pub fn failover_bound(
    checkpoint: &Checkpoint,
    now: DateTime<Utc>,
    same_address: bool,
) -> Option<crate::backup_native_ember::CounterBound> {
    #[cfg(feature = "radio-ezsp")]
    use crate::backends::ezsp_backup::{COUNTERS_PER_MS, QUEUED_ALLOWANCE};
    #[cfg(not(feature = "radio-ezsp"))]
    const COUNTERS_PER_MS: u64 = 1;
    #[cfg(not(feature = "radio-ezsp"))]
    const QUEUED_ALLOWANCE: u64 = 1024;
    let native = checkpoint.native.as_ref()?;
    let captured = DateTime::parse_from_rfc3339(&checkpoint.metadata.captured_at).ok()?;
    // A clock that moved backwards gives no usable elapsed time.
    let elapsed = u64::try_from(
        now.signed_duration_since(captured.with_timezone(&Utc))
            .num_milliseconds(),
    )
    .ok()?;
    let margin = elapsed
        .checked_add(CAPTURE_WINDOW_MS)?
        .checked_mul(COUNTERS_PER_MS)?
        .checked_add(QUEUED_ALLOWANCE)?
        .checked_add(if same_address { SAME_ADDRESS_MARGIN } else { 0 })?;
    let aps = checkpoint
        .security
        .devices
        .iter()
        .filter_map(|d| d.link_key.as_ref())
        .map(|k| k.tx_counter)
        .chain([native.aps_frame_counter])
        .max()?;
    let bound = |seen: u32, prior: Option<u32>| {
        u64::from(seen)
            .checked_add(margin)?
            .checked_add(1)?
            .max(prior.map_or(0, u64::from))
            .try_into()
            .ok()
            .filter(|v: &u32| *v < COUNTER_CEILING)
    };
    let prior = native.counter_bound;
    Some(crate::backup_native_ember::CounterBound {
        network: bound(
            checkpoint.security.network_key.frame_counter,
            prior.map(|b| b.network),
        )?,
        aps: bound(aps, prior.map(|b| b.aps))?,
    })
}

/// True when an inspected radio holds this logical network, whatever its address.
fn same_network(observed: &CoordinatorIdentity, expected: &CoordinatorIdentity) -> bool {
    observed
        .extended_pan_id
        .eq_ignore_ascii_case(&expected.extended_pan_id)
        && observed.pan_id == expected.pan_id
}

#[cfg(feature = "radio-ezsp")]
async fn erase(config: &NetworkConfig, deadline: Instant) -> anyhow::Result<()> {
    crate::backends::ezsp_backup::formation::erase(config, deadline).await
}
#[cfg(not(feature = "radio-ezsp"))]
async fn erase(_: &NetworkConfig, _: Instant) -> anyhow::Result<()> {
    anyhow::bail!("erasing this coordinator type is not available")
}
#[cfg(feature = "radio-ezsp")]
async fn adopt_address(
    config: &NetworkConfig,
    address: crate::coordinator_backup::Hex<8>,
    deadline: Instant,
) -> anyhow::Result<()> {
    let adoption =
        crate::backends::ezsp_backup::adopt_address(config, address, true, deadline).await?;
    tracing::warn!(?adoption, "backup radio given the coordinator address");
    Ok(())
}
#[cfg(not(feature = "radio-ezsp"))]
async fn adopt_address(
    _: &NetworkConfig,
    _: crate::coordinator_backup::Hex<8>,
    _: Instant,
) -> anyhow::Result<()> {
    anyhow::bail!("address takeover is not available")
}
#[cfg(feature = "radio-ezsp")]
fn refused(error: &anyhow::Error) -> bool {
    error.is::<crate::backends::ezsp_backup::AddressRefused>()
}
#[cfg(not(feature = "radio-ezsp"))]
fn refused(_: &anyhow::Error) -> bool {
    true
}
#[cfg(feature = "radio-ezsp")]
async fn release_address(config: &NetworkConfig, deadline: Instant) -> anyhow::Result<bool> {
    crate::backends::ezsp_backup::release_address(config, deadline).await
}
#[cfg(not(feature = "radio-ezsp"))]
async fn release_address(_: &NetworkConfig, _: Instant) -> anyhow::Result<bool> {
    Ok(false)
}

async fn inspect(target: &NetworkConfig, deadline: Instant) -> ApiResult<backup_radio::Inspection> {
    backup_radio::inspect(target, deadline).await.map_err(|error| {
        tracing::warn!(network=%target.id, error=%format!("{error:#}"), "switch target inspection failed");
        fail(
            "coordinator_inspection_failed",
            "Could not reach the radio to switch to; nothing was written.",
        )
    })
}

/// The address the restored network answers with, written or checked before any intent.
async fn choose_address(
    s: &Snapshot,
    observed: &mut backup_radio::Inspection,
    wanted: crate::coordinator_backup::Hex<8>,
) -> ApiResult<BackupAddress> {
    if crate::recovery::ieee(&observed.coordinator_ieee) == Some(wanted) {
        return Ok(BackupAddress::Same);
    }
    if !(s.takes_address && s.direction == Direction::ToBackup) {
        return Ok(BackupAddress::Changed);
    }
    // A radio that stops answering mid-takeover must not hold the switch for its whole window.
    let window = s.deadline.min(Instant::now() + ADOPT_WINDOW);
    match adopt_address(&s.target, wanted, window).await {
        Ok(()) => {
            *observed = inspect(&s.target, s.deadline).await?;
            if crate::recovery::ieee(&observed.coordinator_ieee) != Some(wanted) {
                return Err(fail(
                    "backup_address_unconfirmed",
                    "The backup radio did not confirm the coordinator address; nothing was restored.",
                ));
            }
            Ok(BackupAddress::TakenOver)
        }
        Err(error) if refused(&error) => {
            // The network matters more than the address: continue with the radio's own one.
            tracing::warn!(network=%s.network.id, error=%format!("{error:#}"), "backup radio cannot take the coordinator address");
            Ok(BackupAddress::Changed)
        }
        Err(error) => {
            // Unknown whether a token was written: retry rather than use or burn another one.
            tracing::warn!(network=%s.network.id, error=%format!("{error:#}"), "backup radio address takeover did not complete");
            Err(fail(
                "backup_address_uncertain",
                "The backup radio did not answer while taking the network's address; zeesm tries again shortly.",
            ))
        }
    }
}

async fn switch(
    app: &App,
    id: Uuid,
    expected: i64,
    accepted: &[String],
) -> ApiResult<(BackupAddress, bool, Option<bool>, Vec<String>)> {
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
    let s = receive.await.map_err(|_| ApiError::unavailable())?;
    let store = &app.artifacts.store;
    let network = s.network.id;
    let identity = s
        .network
        .coordinator_identity
        .clone()
        .ok_or_else(ApiError::unavailable)?;
    let mut observed = inspect(&s.target, s.deadline).await?;
    // An interrupted switch resumes from its journaled source and address; never re-derived.
    let (address, blank) = if let Some(pending) = &s.pending {
        let blank = observed.network_id.is_none();
        if !blank
            && !observed
                .identity
                .as_ref()
                .is_some_and(|o| same_network(o, &identity))
        {
            return Err(fail(
                "backup_radio_occupied",
                "The radio holds a different Zigbee network; zeesm does not overwrite it.",
            ));
        }
        let address = match &pending.target_coordinator_ieee {
            Some(address) if *address == observed.coordinator_ieee => BackupAddress::Changed,
            Some(_) => {
                return Err(fail(
                    "restore_target_changed",
                    "The radio's address changed since the interrupted switch.",
                ));
            }
            None if observed.coordinator_ieee == identity.coordinator_ieee => {
                if s.takes_address {
                    BackupAddress::TakenOver
                } else {
                    BackupAddress::Same
                }
            }
            None => {
                return Err(fail(
                    "restore_target_changed",
                    "The radio's address changed since the interrupted switch.",
                ));
            }
        };
        (address, blank)
    } else {
        let Outcome::Checkpoint(Some(mut checkpoint)) = store
            .recovery(Change::Read {
                network,
                previous: false,
            })
            .await?
        else {
            return Err(fail(
                "checkpoint_missing",
                "No snapshot of this network was saved yet, so the backup radio cannot take over.",
            ));
        };
        if !checkpoint.matches_network(&s.network) {
            return Err(fail(
                "checkpoint_stale",
                "The latest snapshot belongs to an earlier state of this network.",
            ));
        }
        crate::coordinator_recovery::accept_incomplete(&checkpoint, accepted)?;
        if observed.firmware != checkpoint.metadata.firmware {
            return Err(fail(
                "firmware_mismatch",
                &format!(
                    "The radio runs firmware {} but the network's snapshot needs {}; update one so both match.",
                    observed.firmware, checkpoint.metadata.firmware
                ),
            ));
        }
        if let Some(held) = &observed.identity {
            if !same_network(held, &identity) {
                return Err(fail(
                    "backup_radio_occupied",
                    "The radio holds a different Zigbee network; zeesm does not overwrite it.",
                ));
            }
            // An earlier copy of this same network, left by a previous switch.
            journal(app, Journal::Check { id, expected }).await?;
            erase(&s.target, s.deadline).await.map_err(|error| {
                tracing::warn!(%network, error=%format!("{error:#}"), "stale network copy could not be erased");
                fail(
                    "coordinator_erase_failed",
                    "An earlier copy of this network could not be erased from the radio; nothing was restored.",
                )
            })?;
            observed = inspect(&s.target, s.deadline).await?;
            if observed.network_id.is_some() {
                return Err(ApiError::unavailable());
            }
        }
        let wanted = checkpoint.security.coordinator_ieee;
        let address = choose_address(&s, &mut observed, wanted).await?;
        let target_ieee =
            (address == BackupAddress::Changed).then(|| observed.coordinator_ieee.clone());
        let derived = match s.direction {
            Direction::ToBackup => {
                // The main radio could not be stopped; its counters are bounded by time.
                let same_address = address != BackupAddress::Changed;
                let bound = failover_bound(&checkpoint, Utc::now(), same_address).ok_or_else(|| {
                    fail(
                        "checkpoint_stale",
                        "The latest snapshot is too old, or its time is invalid, to raise the frame counter safely.",
                    )
                })?;
                if let Some(native) = checkpoint.native.as_mut() {
                    native.counter_bound = Some(bound);
                }
                checkpoint.metadata.restorable = true;
                checkpoint.encoded().map_err(|_| ApiError::unavailable())?;
                Some(checkpoint)
            }
            Direction::ToMain => {
                if !checkpoint.metadata.restorable
                    || checkpoint
                        .native
                        .as_ref()
                        .is_none_or(|n| n.counter_bound.is_none())
                {
                    return Err(fail(
                        "checkpoint_stale",
                        "Stop the network again so zeesm can save its final state before moving back.",
                    ));
                }
                let source = checkpoint.metadata.clone();
                journal(
                    app,
                    Journal::Begin {
                        id,
                        expected,
                        source,
                        derived: None,
                        target_ieee: target_ieee.clone(),
                        replaces: None,
                    },
                )
                .await?;
                None
            }
        };
        if let Some(derived) = derived {
            let source = derived.metadata.clone();
            journal(
                app,
                Journal::Begin {
                    id,
                    expected,
                    source,
                    derived: Some(derived),
                    target_ieee,
                    replaces: None,
                },
            )
            .await?;
        }
        (address, true)
    };
    // Write from exactly what the journal holds.
    let Outcome::Pending(Some(p)) = store.recovery(Change::Pending { network }).await? else {
        return Err(ApiError::unavailable());
    };
    if p.intent.operation_id != s.pending.as_ref().map_or(id, |i| i.operation_id)
        || p.intent.target_coordinator_id != s.target_id
    {
        return Err(fail(
            "restore_target_changed",
            "The pinned switch source or destination changed.",
        ));
    }
    let floor = p
        .native
        .as_ref()
        .and_then(|n| n.counter_bound)
        .ok_or_else(ApiError::unavailable)?;
    // An interrupted switch's earlier attempts may have used counters above that bound; the
    // radio was inspected, so it no longer runs them.
    let retry = crate::coordinator_recovery::retry_floor(Some(&p.intent))?;
    let mut security = p.security;
    if let Some(address) = &p.intent.target_coordinator_ieee {
        security.coordinator_ieee =
            crate::recovery::ieee(address).ok_or_else(ApiError::unavailable)?;
    }
    let mut metadata = p.intent.source.clone();
    let source = Checkpoint {
        metadata: p.intent.source,
        security,
        native: p.native,
    };
    let incomplete = crate::coordinator_recovery::incomplete_devices(&source);
    let (actual, extra) = crate::coordinator_recovery::native_recover(
        app,
        &crate::coordinator_recovery::Authorization::new((id, expected)),
        &s.target,
        s.deadline,
        // A backup radio takes over on the checkpoint's own firmware only.
        (blank, false),
        source,
        (floor, retry),
    )
    .await?;
    metadata.captured_at = now();
    // A formed native target transmits immediately; its readback is not a stopped-source bound.
    metadata.restorable = false;
    metadata.firmware = observed.firmware;
    metadata.coordinator_id = s.target_id;
    metadata.backend = s.target.backend.clone();
    journal(
        app,
        Journal::Finish {
            id,
            expected,
            checkpoint: Box::new(Checkpoint {
                metadata,
                security: actual,
                native: Some(Box::new(extra)),
            }),
            incomplete: incomplete.clone(),
            details: serde_json::Value::Null,
        },
    )
    .await?;
    // The backup radio keeps no copy once the network is back on its main radio.
    let erased = match &s.release {
        Some(backup) => erase(backup, Instant::now() + ERASE_WINDOW)
            .await
            .inspect_err(|error| tracing::warn!(%network, error=%format!("{error:#}"), "backup radio could not be erased after moving back"))
            .is_ok(),
        None => false,
    };
    // A rewritable taken-over address is cleared, so the backup radio answers with its own
    // address again; a manufacturing-token address stays.
    let released = match (&s.release, s.network.on_backup.as_ref().map(|r| r.address)) {
        (Some(backup), Some(BackupAddress::TakenOver)) => Some(
            release_address(backup, Instant::now() + ERASE_WINDOW)
                .await
                .inspect_err(|error| tracing::warn!(%network, error=%format!("{error:#}"), "backup radio address could not be given back"))
                .unwrap_or(false),
        ),
        _ => None,
    };
    Ok((address, erased, released, incomplete))
}

pub(crate) async fn execute(
    app: &App,
    id: Uuid,
    expected: i64,
    accepted: &[String],
) -> ApiResult<()> {
    let (error, address, backup_erased, address_released, incomplete) =
        match switch(app, id, expected, accepted).await {
            Ok((address, erased, released, incomplete)) => {
                (None, Some(address), erased, released, incomplete)
            }
            Err(error) => (Some(error), None, false, None, vec![]),
        };
    control(
        app,
        Control::Complete {
            id,
            expected,
            error,
            address,
            backup_erased,
            address_released,
            incomplete,
        },
    )
    .await?;
    Ok(())
}

/// Takes the network off the air of a main radio that answers again. Inspecting resets the
/// radio and never initializes networking, which stops a network it was still running; an
/// EmberZNet NCP stays off the air until a host initializes it again, and the network's
/// backup state keeps zeesm from starting it. Its older copy is never erased here: it may
/// hold state newer than the snapshot, and only an explicitly confirmed move back replaces it.
pub(crate) async fn probe(app: &App, id: Uuid) -> ApiResult<()> {
    let (reply, receive) = oneshot::channel();
    control(app, Control::Probe { id, reply }).await?;
    let p = receive.await.map_err(|_| ApiError::unavailable())?;
    let identity = p.network.coordinator_identity.clone();
    let main = async {
        let observed = backup_radio::inspect(&p.main, p.deadline).await.ok()?;
        let Some(held) = observed.identity else {
            return Some(MainRadio::Released);
        };
        if !identity.as_ref().is_some_and(|i| same_network(&held, i)) {
            return Some(MainRadio::OtherNetwork);
        }
        tracing::warn!(network=%p.network.id, "main radio answered again; reset it so its older copy of the network is off the air");
        Some(MainRadio::Stopped)
    }
    .await;
    control(app, Control::Probed { id, main }).await?;
    Ok(())
}
