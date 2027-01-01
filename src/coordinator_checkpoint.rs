//! Private stopped-session capture in a bounded per-network task; no archive, secret cache
//! or idle worker.
use crate::{
    config::NetworkConfig,
    model::*,
    recovery::{Checkpoint, Metadata},
};
use serde::Serialize;
use tokio::time::Instant;
use uuid::Uuid;
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Report {
    Saved,
    CaptureFailed,
    StorageFailed,
    DeadlineElapsed,
    /// No capture could start within the window: this network's coordinator was busy with
    /// other management work or every capture lane was in use. Freshness stays invalidated.
    Deferred,
    AuthorityChanged,
    BackendUnavailable,
    IdentityUnavailable,
    UnresolvedSecurity,
}
impl Report {
    pub fn warning(self) -> Option<&'static str> {
        match self {
            Self::Saved | Self::BackendUnavailable | Self::IdentityUnavailable => None,
            Self::CaptureFailed => Some(
                "Network stopped, but its recovery checkpoint could not be captured. Check coordinator connectivity and export a fresh backup before replacement.",
            ),
            Self::StorageFailed => Some(
                "Network stopped, but its recovery checkpoint could not be saved. Check local storage before replacing the coordinator.",
            ),
            Self::DeadlineElapsed => Some(
                "Network stopped, but the checkpoint deadline elapsed. Export a fresh backup before replacing the coordinator.",
            ),
            Self::Deferred => Some(
                "Network stopped without a recovery checkpoint because its coordinator was busy with other work. Export a fresh backup before replacing the coordinator.",
            ),
            Self::AuthorityChanged => {
                Some("Network stopped; checkpoint capture was cancelled because authority changed.")
            }
            Self::UnresolvedSecurity => {
                Some("Network stopped; unresolved security work prevents checkpoint capture.")
            }
        }
    }
}
pub struct Snapshot {
    pub network: Network,
    pub config: NetworkConfig,
    pub deadline: Instant,
    /// Closing reading from the released owner session, when one was taken.
    pub evidence: Option<crate::backup_radio::CounterEvidence>,
}
pub(crate) fn cost(result: &Result<Box<Checkpoint>, Report>) -> usize {
    std::mem::size_of::<Result<Box<Checkpoint>, Report>>()
        + result.as_ref().map_or(0, |c| c.allocation_cost())
}
pub async fn capture(
    snapshot: Snapshot,
    store: &crate::storage::Store,
) -> Result<Box<Checkpoint>, Report> {
    if Instant::now() >= snapshot.deadline {
        return Err(Report::DeadlineElapsed);
    }
    if !crate::backup_radio::checkpoint_supported(&snapshot.config.backend) {
        return Err(Report::BackendUnavailable);
    }
    if matches!(snapshot.config.backend.as_str(), "ezsp" | "ember") {
        store
            .recovery(crate::recovery::Change::Invalidate {
                network: snapshot.network.id,
            })
            .await
            .map_err(|_| Report::StorageFailed)?;
    }
    let n = snapshot.network;
    let identity = n
        .coordinator_identity
        .as_ref()
        .ok_or(Report::IdentityUnavailable)?;
    let crate::backup_radio::ExportCapture {
        security,
        firmware,
        native,
    } = crate::backup_radio::export(
        &snapshot.config,
        identity,
        snapshot.deadline,
        snapshot.evidence,
    )
    .await
    .map_err(|error| {
        tracing::warn!(network=%n.id, error=%format!("{error:#}"), "stopped coordinator capture failed");
        if Instant::now() >= snapshot.deadline
            || error
                .chain()
                .any(|e| e.is::<crate::backup_radio::DeadlineProjected>())
        {
            Report::DeadlineElapsed
        } else {
            Report::CaptureFailed
        }
    })?;
    if !security.matches_application(&n) {
        tracing::warn!(network=%n.id, "stopped coordinator capture does not match the network");
        return Err(Report::CaptureFailed);
    }
    let restorable = crate::backup_radio::restorable(&n.backend, native.as_ref());
    Ok(Box::new(Checkpoint {
        metadata: Metadata {
            network_id: n.id,
            coordinator_id: n
                .identity_coordinator_id
                .or(n.coordinator_id)
                .unwrap_or(n.id),
            backend: n.backend,
            firmware,
            captured_at: now(),
            sha256: String::new(),
            restorable,
        },
        security,
        native: native.map(Box::new),
    }))
}
/// A capture outside the management executor, reported to the actor as a radio event. Its
/// deadline bounds it; dropping the task closes its coordinator session.
pub(crate) async fn lane(
    snapshot: Snapshot,
    store: crate::storage::Store,
    id: Uuid,
    events: crate::radio::events::Sender,
) {
    let network = snapshot.network.id;
    let result = capture(snapshot, &store).await;
    let _ = events
        .send(crate::radio::Event::CheckpointCaptured {
            network,
            id,
            result,
        })
        .await;
}
