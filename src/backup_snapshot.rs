//! Small private coordinator snapshots; no application archive or encryption worker.
use crate::{
    app::{Action, App},
    configuration_apply::Command,
    model::*,
    recovery::{Checkpoint, Metadata},
};
use tokio::time::Instant;
use uuid::Uuid;

#[derive(Clone)]
pub enum Source {
    Stopped,
    LiveEmulator(Uuid),
    #[cfg(feature = "radio-ezsp")]
    Ember(native::Lease),
    /// A running host-stack network: its engine's record as it holds it now.
    #[cfg(feature = "radio-zhs")]
    HostStack(crate::backends::zhs::Lease),
}
pub struct Snapshot {
    pub network: Network,
    pub config: crate::config::NetworkConfig,
    pub source: Source,
    pub deadline: Instant,
    pub generation: u64,
    pub cancel: Option<tokio::sync::watch::Receiver<bool>>,
}
pub enum Control {
    Prepare {
        id: Uuid,
        expected: i64,
        reply: tokio::sync::oneshot::Sender<Snapshot>,
    },
    Finish {
        id: Uuid,
        expected: i64,
        source: Source,
        generation: u64,
        value: Box<Checkpoint>,
    },
}
impl Control {
    pub(crate) fn cost(&self) -> usize {
        match self {
            Self::Finish { value, .. } => value.allocation_cost(),
            _ => 0,
        }
    }
}
pub(crate) async fn execute(app: &App, id: Uuid, expected: i64) -> ApiResult<()> {
    let (reply, receive) = tokio::sync::oneshot::channel();
    app.call(
        "admin",
        Action::ConfigurationControl(Command::Snapshot(Control::Prepare {
            id,
            expected,
            reply,
        })),
    )
    .await?;
    let mut snapshot = receive.await.map_err(|_| ApiError::unavailable())?;
    let mut cancel = snapshot.cancel.take();
    tokio::select! {
        biased;
        _ = async {
            if let Some(cancel) = &mut cancel
                && cancel.wait_for(|value| *value).await.is_ok() { return; }
            std::future::pending::<()>().await;
        } => Err(ApiError::new(409, "automatic_backup_deferred", "Automatic snapshot deferred.")),
        result = capture(app, id, expected, snapshot) => result,
    }
}
async fn capture(app: &App, id: Uuid, expected: i64, snapshot: Snapshot) -> ApiResult<()> {
    let identity = snapshot
        .network
        .coordinator_identity
        .as_ref()
        .ok_or_else(ApiError::unavailable)?;
    // A radio the network moved away from holds only an older copy, which never becomes the
    // checkpoint.
    if matches!(snapshot.source, Source::Stopped) {
        crate::coordinator_recovery::current_copy(
            &app.artifacts.store,
            &snapshot.network,
            &snapshot.config.backend,
            crate::coordinator_recovery::assigned_radio(&snapshot.network),
        )
        .await?;
    }
    let mut evidence = None;
    if matches!(snapshot.source, Source::Stopped)
        && matches!(snapshot.config.backend.as_str(), "ember" | "ezsp")
    {
        evidence =
            crate::backup_radio::prior_evidence(&app.artifacts.store, snapshot.network.id).await;
        app.artifacts
            .store
            .recovery(crate::recovery::Change::Invalidate {
                network: snapshot.network.id,
            })
            .await?;
    }
    let result = match &snapshot.source {
        Source::Stopped => {
            crate::backup_radio::export(&snapshot.config, identity, snapshot.deadline, evidence)
                .await
        }
        Source::LiveEmulator(_) => {
            crate::backup_radio::export(&snapshot.config, identity, snapshot.deadline, None).await
        }
        #[cfg(feature = "radio-ezsp")]
        Source::Ember(lease) => {
            crate::backends::ezsp_backup::capture_live(
                lease.link.clone(),
                identity,
                snapshot.deadline,
            )
            .await
        }
        #[cfg(feature = "radio-zhs")]
        Source::HostStack(lease) => {
            crate::backends::zhs_backup::capture_live(
                lease,
                identity,
                &snapshot.network,
                snapshot.deadline,
            )
            .await
        }
    }
    .map_err(|error| {
        tracing::warn!(network=%snapshot.network.id, error=%format!("{error:#}"), "coordinator snapshot failed");
        ApiError::new(
            422,
            "snapshot_capture_failed",
            "Coordinator snapshot failed; the previous snapshot remains retained.",
        )
    })?;
    let restorable = matches!(snapshot.source, Source::Stopped)
        && crate::backup_radio::restorable(&snapshot.network.backend, result.native.as_ref());
    let n = snapshot.network;
    let value = Box::new(Checkpoint {
        metadata: Metadata {
            network_id: n.id,
            coordinator_id: n
                .identity_coordinator_id
                .or(n.coordinator_id)
                .unwrap_or(n.id),
            backend: n.backend,
            firmware: result.firmware,
            captured_at: now(),
            sha256: String::new(),
            restorable,
        },
        security: result.security,
        native: result.native.map(Box::new),
    });
    app.call(
        "admin",
        Action::ConfigurationControl(Command::Snapshot(Control::Finish {
            id,
            expected,
            source: snapshot.source,
            generation: snapshot.generation,
            value,
        })),
    )
    .await?;
    Ok(())
}

#[cfg(feature = "radio-ezsp")]
pub mod native {
    use crate::backends::ezsp_link::Link;
    use std::sync::{Arc, Mutex};
    use uuid::Uuid;
    #[derive(Clone)]
    pub struct Lease {
        pub(crate) link: Link,
        pub(crate) session: Uuid,
    }
    #[derive(Clone, Default)]
    pub struct Slot(Arc<Mutex<Option<Lease>>>);
    pub struct Owner {
        slot: Slot,
        session: Uuid,
    }
    impl Slot {
        pub fn enter(&self, link: Link) -> Owner {
            let session = Uuid::new_v4();
            *self.0.lock().unwrap() = Some(Lease { link, session });
            Owner {
                slot: self.clone(),
                session,
            }
        }
        pub(crate) fn lease(&self) -> Option<Lease> {
            self.0
                .lock()
                .unwrap()
                .as_ref()
                .filter(|s| *s.link.health().borrow())
                .cloned()
        }
        pub(crate) fn matches(&self, lease: &Lease) -> bool {
            self.lease().is_some_and(|s| s.session == lease.session)
        }
    }
    impl Drop for Owner {
        fn drop(&mut self) {
            let mut value = self.slot.0.lock().unwrap();
            if value.as_ref().is_some_and(|s| s.session == self.session) {
                value.take();
            }
        }
    }
}
