//! The actor queue accounts for owned allocations, including decoded JSON.
use super::{Action, Message};
use crate::{model::*, stream_filter::Filter};

fn optional(value: &Option<String>) -> usize {
    value.as_ref().map_or(0, String::capacity)
}
fn cursor(value: &Option<Cursor>) -> usize {
    value.as_ref().map_or(0, |v| v.seq.capacity())
}
fn target(value: &Target) -> usize {
    value.kind.capacity() + value.id.capacity()
}
fn request(value: &OperationRequest) -> usize {
    target(&value.target)
        + value.action.capacity()
        + value.admit_before.capacity()
        + optional(&value.expected_revision)
        + super::scheduling::value_cost(&value.arguments)
}
fn filter(value: &Filter) -> usize {
    // Charge spare B-tree nodes as well as populated UUID/string entries.
    4 * 1024
        + 128 * (value.networks.len() + value.resources.len() + value.components.len())
        + value
            .kinds
            .iter()
            .map(|v| 128 + v.capacity())
            .sum::<usize>()
}
pub(super) fn cost(principal: &str, action: &Action) -> usize {
    std::mem::size_of::<Message>()
        + 256
        + principal.len()
        + match action {
            Action::ConfigurationControl(command) => match command {
                crate::configuration_apply::Command::Snapshot(control) => control.cost(),
                crate::configuration_apply::Command::ChannelScan(control) => control.cost(),
                crate::configuration_apply::Command::Recovery(control) => control.cost(),
                crate::configuration_apply::Command::Switch(control) => control.cost(),
                crate::configuration_apply::Command::AutomaticStart(control) => control.cost(),
                crate::configuration_apply::Command::Formation(control) => control.cost(),
                crate::configuration_apply::Command::Attach(control) => control.cost(),
                // One management job owns the separately bounded candidate
                // plan set. Charge its manifest, assignment maps and metadata.
                crate::configuration_apply::Command::SelectionCommit { prepared, .. } => {
                    prepared.metadata_cost()
                }
                crate::configuration_apply::Command::BackupSnapshot { .. }
                | crate::configuration_apply::Command::BackupCheck { .. } => 0,
                crate::configuration_apply::Command::BackupFinish {
                    metadata,
                    fingerprint,
                    ..
                } => {
                    std::mem::size_of_val(metadata)
                        + metadata.sha256.capacity()
                        + metadata.principal.capacity()
                        + fingerprint.capacity()
                }
                crate::configuration_apply::Command::SelectionCheck { .. }
                | crate::configuration_apply::Command::SelectionSnapshot { .. } => 0,
                crate::configuration_apply::Command::InstallFinish { .. } => 256 * 1024,
                crate::configuration_apply::Command::InstallCheck { .. } => 0,
                crate::configuration_apply::Command::Prepare { .. }
                | crate::configuration_apply::Command::Commit { .. }
                | crate::configuration_apply::Command::Activate { .. } => 1024 * 1024,
                crate::configuration_apply::Command::Failed { error, .. }
                | crate::configuration_apply::Command::Rollback { error, .. } => {
                    super::scheduling::value_cost(error)
                }
                crate::configuration_apply::Command::FinishRecovery
                | crate::configuration_apply::Command::CatalogNext { .. } => 0,
                crate::configuration_apply::Command::StorageCheck { to, .. } => {
                    to.as_os_str().len()
                }
            },
            Action::Authenticate(_)
            | Action::BootstrapMetadata
            | Action::SignInStatus
            | Action::CheckSetupCode(_)
            | Action::PasswordVerifier
            | Action::OpenAccess
            | Action::CommitPassword { .. }
            | Action::IssueSetupCode
            | Action::ConfigurationAccess
            | Action::RequireScope(_)
            | Action::LogAccess
            | Action::RadioCheckTarget(_)
            | Action::RadioChecks => 0,
            Action::RadioCheckChanged(_, value) => super::scheduling::value_cost(value),
            Action::ValidateConfiguration {
                allocation_cost,
                base_fingerprint,
                base_revision,
                ..
            } => allocation_cost + optional(base_fingerprint) + optional(base_revision),
            Action::ValidateNetworkConfiguration(_) => 1024 * 1024,
            // The source plus the parsed candidate layer it is checked with.
            Action::ValidateLocalProfile(source) => source.capacity() * 4 + 64 * 1024,
            Action::CredentialMetadata(name) => optional(name),
            Action::IssueCredential(request) => request.allocation_cost(),
            Action::RotateCredential {
                principal, request, ..
            } => {
                principal.capacity()
                    + request.admit_before.capacity()
                    + request.expected_revision.capacity()
                    + optional(&request.expires_at)
            }
            Action::Submit(v) => request(v),
            Action::Authorize | Action::Access | Action::ArtifactAccess { .. } => 0,
            Action::Revoke { principal, request } => {
                principal.capacity() + request.admit_before.capacity()
            }
            Action::Query {
                collection,
                id,
                cursor,
                ..
            } => collection.capacity() + optional(id) + optional(cursor),
            Action::Discover(v) => target(v),
            #[cfg(feature = "mqtt")]
            Action::MqttManagement {
                key,
                payload_hash,
                request: v,
                ..
            } => optional(key) + payload_hash.capacity() + v.cost(),
            Action::Cancel { request, .. } => request.admit_before.capacity(),
            Action::Changes(v) => cursor(v),
            Action::FilteredChanges { after, filter: v } => cursor(after) + filter(v),
            Action::FreezeStreamSnapshot { filter: v, .. } => filter(v),
            Action::StreamCursor(v) => filter(v),
            Action::BatteryDevices { network, .. } => optional(network),
            // Saved networks' records passed to the actor are bounded by one read at a time
            // (`SAVED_READS`) rather than by this budget; planner items are charged here.
            Action::BatteryPage {
                network,
                estimates,
                saved,
                ..
            } => {
                optional(network)
                    + estimates.capacity() * crate::battery::ESTIMATE_BYTES
                    + saved.iter().map(|s| s.name.capacity() + 256).sum::<usize>()
            }
            // The reply holds one copy of the configuration, at most the 64 KiB source.
            Action::CurrentConfiguration(_) => crate::configuration::SOURCE_BYTES,
            Action::ReadOtaVersion(_) => 0,
            #[cfg(feature = "mqtt")]
            Action::MqttChanges { after, filter: v } => cursor(after) + filter(v),
            #[cfg(feature = "mqtt")]
            Action::MqttDeviceFacts(_) => 0,
            #[cfg(feature = "mqtt")]
            Action::MqttIdentities(_) => 0,
            #[cfg(feature = "mqtt")]
            Action::MqttQuery { request: v, .. } => v.cost(),
            #[cfg(feature = "mqtt")]
            Action::MqttCommand {
                name,
                verb,
                payload,
                ..
            } => name.capacity() + verb.capacity() + super::scheduling::value_cost(payload),
            #[cfg(feature = "mqtt")]
            Action::DiscoveryLedger(v) => {
                use crate::mqtt_discovery::Request;
                match v {
                    Request::OwnedComponents | Request::Networks => 0,
                    Request::ConfirmRemovals {
                        discovery,
                        availability,
                        ..
                    } => discovery
                        .iter()
                        .chain(availability)
                        .map(|(topic, _)| {
                            topic.capacity() + std::mem::size_of::<(String, uuid::Uuid)>()
                        })
                        .sum(),
                    Request::PlanAvailability { topics, .. } => {
                        topics.capacity() * std::mem::size_of::<String>()
                            + topics.iter().map(String::capacity).sum::<usize>()
                    }
                    Request::Plan { topics, owners, .. } => {
                        topics.capacity() * std::mem::size_of::<String>()
                            + topics.iter().map(String::capacity).sum::<usize>()
                            + 1024
                            + owners.keys().map(|v| 128 + v.capacity()).sum::<usize>()
                    }
                }
            }
            #[cfg(feature = "zha")]
            Action::Zha(v) => match v {
                crate::zha::Request::Query {
                    collection,
                    id,
                    cursor,
                    ..
                } => collection.capacity() + optional(id) + optional(cursor),
                crate::zha::Request::Changes { after, filter: v } => cursor(after) + filter(v),
                crate::zha::Request::Submit { request: v, .. } => request(v),
            },
        }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::App;
    use std::sync::Arc;
    use tokio::sync::{Semaphore, mpsc, watch};

    fn fixture() -> (App, mpsc::Receiver<Message>) {
        let (tx, rx) = mpsc::channel(256);
        let sizing = crate::sizing::Sizing::new(1);
        (
            App {
                binding: None,
                #[cfg(feature = "mcp")]
                oauth: None,
                stopping: watch::channel(None).0,
                stopped: watch::channel(None).1,
                tx,
                admission: sizing.admission.semaphore(),
                updates: watch::channel(0).1,
                snapshots: Arc::new(Semaphore::new(2)),
                outbound_bytes: sizing.outbound.semaphore(),
                artifacts: crate::artifacts::Service::new(
                    crate::storage::Store::unconnected(),
                    Default::default(),
                ),
                // No saved checks: the directory does not exist.
                radio_checks: crate::radio_check::Service::open(std::path::Path::new(
                    "/nonexistent/zeesm-admission-fixture",
                )),
                memberships: watch::channel(0).1,
                ota_identities: watch::channel(Default::default()).1,
                sizing,
                followers: Default::default(),
            },
            rx,
        )
    }
    fn action() -> Action {
        let mut collection = String::with_capacity(700 * 1024);
        collection.push_str("resources");
        Action::Query {
            collection,
            id: None,
            cursor: None,
            limit: 1,
        }
    }

    #[tokio::test]
    async fn internal_configuration_work_waits_for_reserved_capacity_and_remains_bounded() {
        let (app, mut rx) = fixture();
        let total = app.admission.available_permits();
        let first = tokio::spawn({
            let app = app.clone();
            async move { app.call("admin", action()).await }
        });
        let held = rx.recv().await.unwrap();
        let second = tokio::spawn({
            let app = app.clone();
            async move { app.call("admin", action()).await }
        });
        let queued = rx.recv().await.unwrap();
        let worker = tokio::spawn({
            let app = app.clone();
            async move {
                app.call(
                    "admin",
                    Action::ConfigurationControl(crate::configuration_apply::Command::Prepare {
                        id: uuid::Uuid::new_v4(),
                        candidate: Box::new(
                            toml::from_str("data_dir='/tmp/configuration'").unwrap(),
                        ),
                    }),
                )
                .await
            }
        });
        tokio::task::yield_now().await;
        assert!(!worker.is_finished());
        assert!(rx.is_empty());
        drop(held);
        let message = tokio::time::timeout(std::time::Duration::from_secs(1), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(app.admission.available_permits() < total);
        drop(queued);
        drop(message.action);
        drop(message._admission);
        message.reply.send(Ok(serde_json::Value::Null)).unwrap();
        assert!(worker.await.unwrap().is_ok());
        let _ = first.await;
        let _ = second.await;
        assert_eq!(app.admission.available_permits(), total);
    }

    #[tokio::test]
    async fn actor_admission_reservations_survive_cancelled_callers_and_processing() {
        let (app, mut rx) = fixture();
        let total = app.admission.available_permits();
        let first = tokio::spawn({
            let app = app.clone();
            async move { app.call("admin", action()).await }
        });
        let message = rx.recv().await.unwrap();
        let second = tokio::spawn({
            let app = app.clone();
            async move { app.call("admin", action()).await }
        });
        while rx.is_empty() {
            tokio::task::yield_now().await;
        }
        assert_eq!(
            app.call("admin", action()).await.unwrap_err().code,
            "resource_limit"
        );
        first.abort();
        second.abort();
        let _ = first.await;
        let _ = second.await;
        assert!(
            app.admission.available_permits() < total / 3,
            "cancelled receivers must not release queued/processing data"
        );
        drop(message);
        drop(rx.recv().await.unwrap());
        assert_eq!(app.admission.available_permits(), total);
        let retry = tokio::spawn({
            let app = app.clone();
            async move { app.call("admin", action()).await }
        });
        let message = rx.recv().await.unwrap();
        message
            .reply
            .send(Ok(serde_json::json!({"ok":true})))
            .unwrap();
        drop(message.action);
        drop(message._admission);
        assert_eq!(retry.await.unwrap().unwrap()["ok"], true);
        assert_eq!(app.admission.available_permits(), total);
        drop(rx);
        assert_eq!(
            app.call("admin", action()).await.unwrap_err().code,
            "resource_limit"
        );
        assert_eq!(
            app.admission.available_permits(),
            total,
            "failed enqueue must release capacity"
        );
        app.begin_shutdown();
        assert_eq!(
            app.call("admin", action()).await.unwrap_err().code,
            "shutting_down"
        );
    }
}
