//! On-demand startup inspection. A read-only lane task inspects the coordinator outside the
//! management executor; restoring a blank coordinator runs through the executor, which
//! inspects again before writing.
use crate::{
    app::{Action, App},
    config::{NetworkConfig, RecoveryPolicy},
    configuration_apply::Command,
    model::*,
};
use tokio::{sync::oneshot, time::Instant};
use uuid::Uuid;
pub struct Snapshot {
    pub network: Network,
    pub config: NetworkConfig,
    pub pending: bool,
    pub deadline: Instant,
    /// The network's devices, which a fresh network on a blank radio would mark as left.
    pub devices: usize,
}
pub enum Control {
    Snapshot {
        id: Uuid,
        expected: i64,
        reply: oneshot::Sender<Snapshot>,
    },
    PrepareRestore {
        id: Uuid,
        expected: i64,
    },
    Complete {
        id: Uuid,
        expected: i64,
        error: Option<ApiError>,
    },
}
/// What a start inspection found, before anything was written.
#[derive(Debug)]
pub enum Verdict {
    /// The coordinator holds this network: start it.
    Intact,
    /// Blank, or holding an interrupted restore: restoring needs the management executor.
    Restore,
    /// Starting is refused: a different network, manual recovery or no answer.
    Refused(ApiError),
}
impl Verdict {
    pub fn cost(&self) -> usize {
        match self {
            Self::Refused(e) => {
                e.code.capacity() + e.message.capacity() + e.details.as_ref().map_or(0, |_| 512)
            }
            _ => 0,
        }
    }
}
impl Control {
    pub fn cost(&self) -> usize {
        std::mem::size_of::<Self>()
            + match self {
                Self::Complete { error: Some(e), .. } => e.code.len() + e.message.len(),
                _ => 0,
            }
    }
}
async fn control(app: &App, command: Control) -> ApiResult<serde_json::Value> {
    app.call(
        "admin",
        Action::ConfigurationControl(Command::AutomaticStart(command)),
    )
    .await
}
async fn inspect(app: &App, id: Uuid, expected: i64) -> ApiResult<()> {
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
    let store = &app.artifacts.store;
    match observe(&snapshot, store).await? {
        Found::Intact => {}
        // Automatic paths never erase a copy the radio holds.
        Found::Outdated(observed) => return Err(outdated(&snapshot, store, observed).await),
        Found::Other(observed) => return Err(other(&snapshot, store, observed).await),
        Found::Pending | Found::Blank(_) => {
            control(app, Control::PrepareRestore { id, expected }).await?;
            // Automatic: no device is accepted, so an incomplete snapshot is not restored.
            crate::coordinator_recovery::execute(app, id, expected, &Default::default()).await?;
        }
    }
    Ok(())
}
/// What a read-only inspection found.
enum Found {
    /// The coordinator holds this network.
    Intact,
    /// It holds an interrupted restore of this network.
    Pending,
    /// It holds no network.
    Blank(crate::backup_radio::Inspection),
    /// It holds a copy of this network older than the network's latest checkpoint, from before
    /// the network moved to another radio.
    Outdated(crate::backup_radio::Inspection),
    /// It holds another Zigbee network, which this record never owned.
    Other(crate::backup_radio::Inspection),
}
/// Inspect the coordinator read-only.
async fn observe(snapshot: &Snapshot, store: &crate::storage::Store) -> ApiResult<Found> {
    let observed = crate::backup_radio::inspect(&snapshot.config, snapshot.deadline)
        .await
        .map_err(|error| {
            // The answer stays generic; the log keeps why, such as an unreachable radio.
            tracing::warn!(network=%snapshot.network.id, error=%format!("{error:#}"), "coordinator inspection before the start failed");
            ApiError::new(
                409,
                "coordinator_inspection_failed",
                "Could not establish coordinator state; no restore was attempted.",
            )
        })?;
    let identity = snapshot
        .network
        .coordinator_identity
        .as_ref()
        .ok_or_else(ApiError::unavailable)?;
    if observed.network_id.is_some()
        && (observed.network_id != Some(snapshot.network.id)
            || observed.identity.as_ref() != Some(identity))
    {
        // An interrupted restore is resolved first, and a host stack's radio co-processor holds
        // no network of its own to give up.
        if snapshot.pending
            || observed.identity.is_none()
            || crate::backup_radio::host_stack(&snapshot.config.backend)
        {
            return Err(ApiError::new(
                409,
                "coordinator_identity_mismatch",
                "The coordinator contains a different network; automatic recovery never overwrites occupied state.",
            ));
        }
        return Ok(Found::Other(observed));
    }
    if snapshot.pending {
        if snapshot.config.recovery != RecoveryPolicy::RestoreBlank {
            return Err(ApiError::new(
                409,
                "manual_recovery_required",
                "Automatic recovery is disabled for this network; use explicit coordinator recovery.",
            ));
        }
        return Ok(Found::Pending);
    }
    if observed.network_id.is_none() {
        return Ok(Found::Blank(observed));
    }
    // A copy the network moved away from never starts: its counters are behind the ones the
    // network used on the radio its latest checkpoint was taken on.
    if crate::coordinator_recovery::outdated(
        store,
        &snapshot.network,
        &snapshot.config.backend,
        crate::coordinator_recovery::assigned_radio(&snapshot.network),
    )
    .await?
    {
        return Ok(Found::Outdated(observed));
    }
    // A host-stack network held on this host starts only on the radio co-processor its record
    // accepts; another one serves it after an explicit move.
    if let Some(radio) = &observed.radio
        && radio != &observed.coordinator_ieee
    {
        crate::coordinator_recovery::radio_change(
            &identity.coordinator_ieee,
            Some(radio),
            &observed,
            &Default::default(),
        )?;
    }
    Ok(Found::Intact)
}
/// A blank radio restores by itself only under `restore_blank`, from a checkpoint that needs
/// nothing accepted. Otherwise Start reports the ways to bring the network back; automatic paths
/// never form a network.
async fn blank(
    snapshot: &Snapshot,
    store: &crate::storage::Store,
    observed: &crate::backup_radio::Inspection,
) -> Verdict {
    let checkpoint = checkpoint_choice(snapshot, store, observed).await;
    if snapshot.config.recovery == RecoveryPolicy::RestoreBlank
        && checkpoint.available
        && checkpoint.confirmation.is_none()
    {
        return Verdict::Restore;
    }
    Verdict::Refused(blank_radio(
        blank_choices(&snapshot.config.backend, checkpoint, snapshot.devices),
        "The coordinator radio has no network. Restore the last backup, or start a fresh network on it.",
    ))
}
/// Whether the latest checkpoint can restore `observed` (a blank radio, or one as it will be
/// once the copy it holds is erased), without writing anything.
async fn checkpoint_choice(
    snapshot: &Snapshot,
    store: &crate::storage::Store,
    observed: &crate::backup_radio::Inspection,
) -> BlankChoice {
    let recovery = crate::coordinator_recovery::Snapshot {
        network: snapshot.network.clone(),
        config: snapshot.config.clone(),
        pending: None,
        deadline: snapshot.deadline,
        // Roles and records only describe what a move writes; the choice needs neither.
        roles: Default::default(),
        recorded: Default::default(),
    };
    crate::coordinator_recovery::restore_choice(store, &recovery, observed).await
}
/// Start's refusal of a radio that holds an older copy of the network: the blank radio's ways
/// back, planned against the radio as it will be once that copy is erased, which only an
/// explicit recovery does. A fresh network needs a radio that holds none.
async fn outdated(
    snapshot: &Snapshot,
    store: &crate::storage::Store,
    mut observed: crate::backup_radio::Inspection,
) -> ApiError {
    observed.network_id = None;
    observed.identity = None;
    observed.radio = None;
    let checkpoint = checkpoint_choice(snapshot, store, &observed).await;
    let mut choices = blank_choices(&snapshot.config.backend, checkpoint, snapshot.devices);
    choices.create_new = BlankChoice::unavailable("coordinator_not_blank");
    choices.outdated_copy = true;
    blank_radio(
        choices,
        "The radio holds an older copy of this network, from before the network moved to another radio, so it was not started: its frame counters are behind the ones the network used since. Move the network onto this radio from its latest checkpoint, which replaces the older copy.",
    )
}
/// Start's refusal of a radio that holds another Zigbee network: the checkpoint choice planned
/// against the radio as it will be once that network is erased, which only a recovery request
/// naming it does, and the network the radio holds, so the request can name it. A fresh network
/// and an archive restore need a radio that holds none.
async fn other(
    snapshot: &Snapshot,
    store: &crate::storage::Store,
    observed: crate::backup_radio::Inspection,
) -> ApiError {
    let held = observed.identity.clone();
    let mut cleared = observed;
    cleared.network_id = None;
    cleared.identity = None;
    cleared.radio = None;
    // The other network is erased through the driver's formation session.
    let checkpoint = if crate::formation::supported(&snapshot.config.backend) {
        checkpoint_choice(snapshot, store, &cleared).await
    } else {
        BlankChoice::unavailable("erase_unavailable")
    };
    let mut choices = blank_choices(&snapshot.config.backend, checkpoint, snapshot.devices);
    choices.archive = BlankChoice::unavailable("coordinator_not_blank");
    choices.create_new = BlankChoice::unavailable("coordinator_not_blank");
    choices.other_network = held;
    ApiError::new(
        409,
        "coordinator_identity_mismatch",
        "The coordinator radio holds a different Zigbee network, so the network was not started and nothing was written to the radio. Overwriting the radio erases that network and writes this network's latest checkpoint onto it.",
    )
    .with_details(serde_json::json!(choices))
}
/// The ways back from a blank radio: the checkpoint as `checkpoint` says, and an archive or a
/// fresh network where the radio driver supports them.
pub(crate) fn blank_choices(backend: &str, checkpoint: BlankChoice, devices: usize) -> BlankRadio {
    let choice = |available: bool, reason: &str| {
        if available {
            BlankChoice::available()
        } else {
            BlankChoice::unavailable(reason)
        }
    };
    BlankRadio {
        checkpoint,
        archive: choice(
            crate::backup_radio::restore_supported(backend),
            "security_restore_unavailable",
        ),
        create_new: choice(
            crate::formation::supported(backend),
            "formation_unavailable",
        ),
        devices,
        outdated_copy: false,
        other_network: None,
    }
}
/// Start's refusal of a blank radio, carrying the choices the network record keeps.
pub(crate) fn blank_radio(choices: BlankRadio, message: &str) -> ApiError {
    ApiError::new(409, "blank_radio", message).with_details(serde_json::json!(choices))
}
/// A start's read-only inspection outside the management executor, reported to the actor as
/// a radio event. Dropping the task closes its coordinator session.
pub(crate) async fn lane(
    snapshot: Snapshot,
    store: crate::storage::Store,
    id: Uuid,
    events: crate::radio::events::Sender,
) {
    let network = snapshot.network.id;
    let verdict = match observe(&snapshot, &store).await {
        Ok(Found::Intact) => Verdict::Intact,
        Ok(Found::Pending) => Verdict::Restore,
        Ok(Found::Blank(observed)) => blank(&snapshot, &store, &observed).await,
        Ok(Found::Outdated(observed)) => {
            Verdict::Refused(outdated(&snapshot, &store, observed).await)
        }
        Ok(Found::Other(observed)) => Verdict::Refused(other(&snapshot, &store, observed).await),
        Err(error) => Verdict::Refused(error),
    };
    let _ = events
        .send(crate::radio::Event::StartInspection {
            network,
            id,
            verdict,
        })
        .await;
}
pub(crate) async fn execute(app: &App, id: Uuid, expected: i64) -> ApiResult<()> {
    let error = inspect(app, id, expected).await.err();
    control(
        app,
        Control::Complete {
            id,
            expected,
            error,
        },
    )
    .await?;
    Ok(())
}
