use chrono::{Duration, Utc};
use futures_util::{SinkExt, StreamExt};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    process::{Child, Command, Stdio},
    time::Duration as Wait,
};
use tempfile::TempDir;
use tokio_tungstenite::{
    connect_async,
    tungstenite::{Message, client::IntoClientRequest},
};
use uuid::Uuid;

const NETWORK: &str = "fdc49662-98a4-47ed-a3ed-8dbd045c3e2d";
#[path = "support/api_contract.rs"]
mod api_contract_tests;
#[path = "support/application_admission.rs"]
mod application_admission_tests;
#[path = "support/artifacts.rs"]
mod artifact_tests;
#[path = "support/automatic_recovery.rs"]
mod automatic_recovery_tests;
#[path = "support/availability.rs"]
mod availability_tests;
#[path = "support/backup_export.rs"]
mod backup_export_tests;
#[path = "support/backup_restore.rs"]
mod backup_restore_tests;
#[path = "support/battery_planner.rs"]
mod battery_planner_tests;
#[cfg(feature = "ui")]
#[path = "support/browser_sign_in.rs"]
mod browser_sign_in_tests;
#[path = "support/button_events.rs"]
mod button_event_tests;
#[path = "support/channel_change.rs"]
mod channel_change_tests;
#[path = "support/checkpoint_refresh.rs"]
mod checkpoint_refresh_tests;
#[path = "support/configuration_apply.rs"]
mod configuration_apply_tests;
#[path = "support/configuration_catalog.rs"]
mod configuration_catalog_tests;
#[path = "support/configuration_persistence.rs"]
mod configuration_persistence_tests;
#[path = "support/configuration.rs"]
mod configuration_tests;
#[cfg(target_os = "linux")]
#[path = "support/coordinator_discovery.rs"]
mod coordinator_discovery_tests;
#[path = "support/coordinator_recovery.rs"]
mod coordinator_recovery_tests;
#[path = "support/coordinator_registry.rs"]
mod coordinator_registry_tests;
#[path = "support/credential_lifecycle.rs"]
mod credential_lifecycle_tests;
#[path = "support/daemon_logs.rs"]
mod daemon_log_tests;
#[path = "support/dangerous_actions.rs"]
mod dangerous_action_tests;
#[path = "support/device_quirk_buttons.rs"]
mod device_quirk_button_tests;
#[path = "support/device_setup.rs"]
mod device_setup_tests;
#[path = "support/device_signal.rs"]
mod device_signal_tests;
#[path = "support/device_support.rs"]
mod device_support_tests;
#[path = "support/direct_control.rs"]
mod direct_control_tests;
#[path = "support/evidence.rs"]
mod evidence_tests;
#[path = "support/friendly_clusters.rs"]
mod friendly_cluster_tests;
#[path = "support/group_lights.rs"]
mod group_light_tests;
#[path = "support/inbound_budgets.rs"]
mod inbound_budget_tests;
#[path = "support/install_code_pairing.rs"]
mod install_code_pairing_tests;
#[path = "support/json_input.rs"]
mod json_input_tests;
#[path = "support/lifecycle.rs"]
mod lifecycle_tests;
#[path = "support/lumi_devices.rs"]
mod lumi_device_tests;
#[cfg(feature = "mcp")]
#[path = "support/mcp_http.rs"]
mod mcp_http_tests;
#[path = "support/measurement.rs"]
mod measurement_tests;
#[path = "support/mixed_workload.rs"]
mod mixed_workload_tests;
#[path = "support/multiple_networks.rs"]
mod multiple_network_tests;
#[path = "support/network_checkup.rs"]
mod network_checkup_tests;
#[path = "support/network_configuration.rs"]
mod network_configuration_tests;
#[path = "support/network_logging.rs"]
mod network_logging_tests;
#[path = "support/network_removal.rs"]
mod network_removal_tests;
#[path = "support/network_runtime.rs"]
mod network_runtime_tests;
#[path = "support/numeric_contract.rs"]
mod numeric_contract_tests;
#[path = "support/operation_history.rs"]
mod operation_history_tests;
#[path = "support/ota_index.rs"]
mod ota_index_tests;
#[path = "support/ota.rs"]
mod ota_tests;
#[path = "support/package_list.rs"]
mod package_list_tests;
#[path = "support/profile_catalog.rs"]
mod profile_catalog_tests;
#[path = "support/profile_features.rs"]
mod profile_feature_tests;
#[path = "support/profile_schema.rs"]
mod profile_schema_tests;
#[path = "support/profile_sharing.rs"]
mod profile_sharing_tests;
#[path = "support/reconciliation.rs"]
mod reconciliation_tests;
#[path = "support/replacement.rs"]
mod replacement_tests;
#[path = "support/replay_budget.rs"]
mod replay_budget_tests;
#[path = "support/representations.rs"]
mod representation_tests;
#[path = "support/rest_snapshot_budget.rs"]
mod rest_snapshot_budget_tests;
#[path = "support/router_pairing.rs"]
mod router_pairing_tests;
#[path = "support/runtime_summary.rs"]
mod runtime_summary_tests;
#[path = "support/saved_networks.rs"]
mod saved_network_tests;
#[path = "support/scheduling.rs"]
mod scheduling_tests;
#[path = "support/session_probes.rs"]
mod session_probe_tests;
#[cfg(unix)]
#[path = "support/shutdown.rs"]
mod shutdown_tests;
#[path = "support/standard_clusters.rs"]
mod standard_cluster_tests;
#[path = "support/startup_preparation.rs"]
mod startup_preparation_tests;
#[path = "support/storage_migration.rs"]
mod storage_migration_tests;
#[path = "support/storage_observations.rs"]
mod storage_observation_tests;
#[path = "support/storage_recovery.rs"]
mod storage_recovery_tests;
#[path = "support/subscription_conformance.rs"]
mod subscription_conformance_tests;
#[path = "support/subscription_routing.rs"]
mod subscription_routing_tests;
#[path = "support/subscription_views.rs"]
mod subscription_view_tests;
#[path = "support/topology.rs"]
mod topology_tests;
#[path = "support/traffic_statistics.rs"]
mod traffic_statistics_tests;
#[path = "support/tuya_devices.rs"]
mod tuya_device_tests;
#[cfg(feature = "ui")]
#[path = "support/ui_languages.rs"]
mod ui_language_tests;
#[cfg(feature = "ui")]
#[path = "support/ui_package.rs"]
mod ui_package_tests;
#[path = "support/ui_settings.rs"]
mod ui_settings_tests;
#[path = "support/untrusted_input.rs"]
mod untrusted_input_tests;
#[cfg(all(unix, feature = "self-update"))]
#[path = "support/update.rs"]
mod update_tests;
#[path = "support/vendor_devices.rs"]
mod vendor_device_tests;
#[cfg(feature = "zha")]
#[path = "support/zha.rs"]
mod zha_tests;
struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
struct World {
    dir: TempDir,
    config: PathBuf,
    daemon: Option<Process>,
    _emulator: Process,
    url: String,
    client: Client,
    token: String,
    /// Daemon standard error destination for log assertions; inherited when absent.
    log: Option<PathBuf>,
    /// Extra daemon environment (debug-build test hooks) for the next launch or restart.
    env: Vec<(String, String)>,
    /// The daemon has started once; only a first start may move to a fresh API port.
    started: bool,
    /// The program and the arguments of later starts, instead of the test build alone.
    program: Option<(PathBuf, Vec<String>)>,
}
/// Holds the emulator's coordinator backup reads (`--backup-gate`) until the test releases
/// them, so a test acts while a capture is in progress instead of racing a fixed delay.
struct Gate(TempDir);
impl Gate {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }
    fn path(&self) -> String {
        self.0.path().join("release").to_string_lossy().into_owned()
    }
    fn release(&self) {
        std::fs::write(self.path(), b"").unwrap();
    }
    fn close(&self) {
        let _ = std::fs::remove_file(self.path());
    }
}
/// Operation timestamps for assertion messages, to tell an ordering failure from a race.
fn timeline(operations: &[&Value]) -> String {
    operations
        .iter()
        .map(|o| {
            format!(
                "{} {} {} created {} updated {}",
                o["action"], o["operation_id"], o["status"], o["created_at"], o["updated_at"]
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}
#[path = "support/ports.rs"]
mod ports;
fn port() -> u16 {
    ports::allocate()
}
impl World {
    async fn grant(&mut self, principal: &str, scopes: &[&str], resources: &[&str]) -> String {
        let token = hex::encode(rand::random::<[u8; 32]>());
        let path = self.dir.path().join(format!("{principal}.token"));
        std::fs::write(&path, &token).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let mut config = std::fs::read_to_string(&self.config).unwrap();
        config.push_str(&format!("\n[[api.credentials]]\nprincipal={principal:?}\ntoken_file={:?}\nscopes={scopes:?}\nresources={resources:?}\n",path.to_string_lossy()));
        std::fs::write(&self.config, config).unwrap();
        self.restart().await;
        token
    }
    async fn start(fault: bool) -> Self {
        Self::start_options(fault, 0).await
    }
    async fn start_options(fault: bool, delay: u64) -> Self {
        Self::start_fixture(fault, delay, 2).await
    }
    async fn start_fixture(fault: bool, delay: u64, devices: usize) -> Self {
        Self::start_reporting(fault, delay, devices, 0).await
    }
    async fn start_reporting(fault: bool, delay: u64, devices: usize, report_rate: u32) -> Self {
        Self::start_shape(fault, delay, devices, report_rate, false).await
    }
    async fn start_shape(
        fault: bool,
        delay: u64,
        devices: usize,
        report_rate: u32,
        multi_endpoint: bool,
    ) -> Self {
        Self::start_extra(fault, delay, devices, report_rate, multi_endpoint, &[]).await
    }
    async fn start_extra(
        fault: bool,
        delay: u64,
        devices: usize,
        report_rate: u32,
        multi_endpoint: bool,
        extra: &[&str],
    ) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let api_port = port();
        let token = hex::encode(rand::random::<[u8; 32]>());
        std::fs::write(dir.path().join("token"), &token).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(
                dir.path().join("token"),
                std::fs::Permissions::from_mode(0o600),
            )
            .unwrap();
        }
        let config = dir.path().join("config.toml");
        let mut command = Command::new(env!("CARGO_BIN_EXE_zeesm-emulator"));
        command
            .args(["--network-id", NETWORK])
            .stdout(Stdio::null())
            .stderr(Stdio::inherit());
        if fault {
            command.arg("--drop-first-toggle-reply");
        }
        command.args(["--delay-ms", &delay.to_string()]);
        command.args(["--devices", &devices.to_string()]);
        command.args(extra);
        command.args(["--reports-per-second", &report_rate.to_string()]);
        if multi_endpoint {
            command.arg("--multi-endpoint");
        }
        let (emulator, radio_port) = ports::listen(&mut command, "zeesm-emulator").await;
        let emulator = Process(emulator);
        std::fs::write(&config,format!("schema_version=1\ndata_dir={:?}\n[backup]\nautomatic_refresh=false\n[device_setup]\nenabled=false\n[api]\nunix_socket=\"\"\nlisten=\"127.0.0.1:{api_port}\"\ntoken_file={:?}\n[[networks]]\nid=\"{NETWORK}\"\nname=\"Test network\"\nbackend=\"emulator\"\ntransport=\"tcp:127.0.0.1:{radio_port}\"\nmode=\"attach\"\n",dir.path().join("data").to_string_lossy(),dir.path().join("token").to_string_lossy())).unwrap();
        let mut w = Self {
            dir,
            config,
            daemon: None,
            _emulator: emulator,
            url: format!("http://127.0.0.1:{api_port}"),
            client: Client::builder()
                // The daemon closes idle keep-alive connections after 5 s; reusing one
                // at that boundary fails the request, so the test client drops them first.
                .pool_idle_timeout(std::time::Duration::from_secs(1))
                .build()
                .unwrap(),
            token,
            log: None,
            env: vec![],
            started: false,
            program: None,
        };
        w.restart().await;
        w
    }
    /// Start the daemon and wait until its API is ready (`ports::world_daemon`): only the first
    /// start may move to a fresh API port; later starts keep the address tests rely on.
    async fn spawn_daemon(&mut self) {
        self.daemon.take();
        let environment: Vec<(&str, &str)> = self
            .env
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let child = if let Some((program, arguments)) = &self.program {
            let start = || {
                let mut command = Command::new(program);
                command
                    .args(["serve", "--config"])
                    .arg(&self.config)
                    .args(arguments)
                    .envs(environment.iter().copied())
                    .stdout(Stdio::null());
                command
            };
            let port = self.url.rsplit(':').next().unwrap().parse().unwrap();
            let log = self.log.as_deref();
            ports::start_daemon(start, self.dir.path(), log, port, false, |_, _| {}).await
        } else {
            ports::world_daemon_with(
                &self.config,
                self.dir.path(),
                &mut self.url,
                &mut self.started,
                self.log.as_deref(),
                &environment,
            )
            .await
        };
        self.daemon = Some(Process(child));
    }
    /// Start the daemon and wait only for its API, not for a ready network.
    async fn launch(&mut self) {
        self.spawn_daemon().await;
        for _ in 0..200 {
            if let Ok(response) = self
                .client
                .get(format!("{}/api/v1/health", self.url))
                .bearer_auth(&self.token)
                .send()
                .await
                && response.status().is_success()
            {
                return;
            }
            tokio::time::sleep(Wait::from_millis(50)).await;
        }
        panic!("daemon API did not start");
    }
    async fn restart(&mut self) {
        self.spawn_daemon().await;
        for _ in 0..100 {
            if let Ok(response) = self
                .client
                .get(format!("{}/api/v1/health", self.url))
                .bearer_auth(&self.token)
                .send()
                .await
                && let Ok(health) = response.json::<Value>().await
                && health["networks"].as_array().is_some_and(|networks| {
                    networks
                        .iter()
                        .any(|network| network["id"] == NETWORK && network["state"] == "ready")
                })
            {
                return;
            }
            tokio::time::sleep(Wait::from_millis(50)).await;
        }
        panic!("daemon did not become ready");
    }
    /// A read as the test credential. The daemon gives each credential a burst of 40
    /// requests refilled at 20 a second and answers `rate_limit` beyond that, so a read
    /// refused by that budget waits for it to refill, as any polling client must.
    async fn get(&self, path: &str) -> Value {
        for _ in 0..50 {
            let r = self
                .client
                .get(format!("{}{path}", self.url))
                .bearer_auth(&self.token)
                .send()
                .await
                .unwrap();
            if r.status() == StatusCode::TOO_MANY_REQUESTS {
                tokio::time::sleep(Wait::from_millis(100)).await;
                continue;
            }
            assert_eq!(r.status(), StatusCode::OK, "{path}");
            return r.json().await.unwrap();
        }
        panic!("{path}: the request budget did not refill");
    }
    /// Submit, retrying documented transient refusals caused by the daemon's own
    /// background work (startup interviews, automatic checkpoints, a configuration
    /// follow-up) for up to ten seconds. Tests about those refusals use `submit`.
    async fn submit_settled(&self, request: &Value) -> reqwest::Response {
        let mut request = request.clone();
        for _ in 0..50 {
            let response = self.submit(&request).await;
            if !matches!(response.status().as_u16(), 409 | 429 | 503) {
                return response;
            }
            let body: Value = response.json().await.unwrap_or_default();
            if !matches!(
                body["code"].as_str(),
                Some(
                    "network_maintenance"
                        | "device_unavailable"
                        | "configuration_in_progress"
                        | "network_transition_conflict"
                        | "rate_limit"
                )
            ) {
                return self.submit(&request).await;
            }
            tokio::time::sleep(Wait::from_millis(200)).await;
            // A retried request is a new request for idempotency purposes.
            request["request_id"] = json!(Uuid::new_v4());
            request["admit_before"] = json!(
                (Utc::now() + Duration::seconds(30))
                    .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
            );
        }
        self.submit(&request).await
    }
    async fn submit(&self, request: &Value) -> reqwest::Response {
        self.client
            .post(format!("{}/api/v1/operations", self.url))
            .bearer_auth(&self.token)
            .json(request)
            .send()
            .await
            .unwrap()
    }
    async fn complete(&self, id: &str) -> Value {
        // Polling every 50 ms stays within the credential's 20 requests a second.
        for _ in 0..100 {
            let op = self.get(&format!("/api/v1/operations/{id}")).await;
            if !["queued", "running"].contains(&op["status"].as_str().unwrap()) {
                return op;
            }
            tokio::time::sleep(Wait::from_millis(50)).await;
        }
        panic!("operation did not complete");
    }
    async fn component(&self) -> (String, String) {
        let resources = self.get("/api/v1/resources").await;
        let r = resources["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["profile_id"] == "standard.on_off")
            .unwrap();
        (
            r["id"].as_str().unwrap().into(),
            r["components"][0]["id"].as_str().unwrap().into(),
        )
    }
}
fn request(kind: &str, id: &str, action: &str, arguments: Value) -> Value {
    json!({"request_id":Uuid::new_v4(),"admit_before":(Utc::now()+Duration::seconds(30)).to_rfc3339_opts(chrono::SecondsFormat::Millis,true),"target":{"kind":kind,"id":id},"action":action,"arguments":arguments,"timeout_ms":2000})
}

async fn execute(w: &World, kind: &str, id: &str, action: &str, arguments: Value) -> Value {
    let mut body = request(kind, id, action, arguments);
    if matches!(
        action,
        "profile.assign" | "profile.clear" | "device.settings" | "device.availability.set"
    ) {
        body["expected_revision"] =
            w.get(&format!("/api/v1/resources/{id}")).await["revision"].clone();
    }
    let response = w.submit_settled(&body).await;
    assert_eq!(response.status(), 202, "{}", response.text().await.unwrap());
    let accepted: Value = response.json().await.unwrap();
    w.complete(accepted["operation_id"].as_str().unwrap()).await
}

/// A storage commit slower than the command's timeout, as on slow flash, does not spend it:
/// the 2 s transmission budget starts when the committed command enters the coordinator queue.
#[tokio::test]
async fn slow_admission_commit_does_not_expire_the_command() {
    let mut w = World::start(false).await;
    // Debug builds hold each commit that admits an operation for this long.
    w.env
        .push(("ZEESM_TEST_ADMISSION_COMMIT_MS".into(), "2500".into()));
    w.restart().await;
    let (_, component) = w.component().await;
    let body = request("component", &component, "switch.set", json!({"on":true}));
    let started = std::time::Instant::now();
    let response = w.submit_settled(&body).await;
    assert_eq!(response.status(), 202, "{}", response.text().await.unwrap());
    assert!(
        started.elapsed() >= Wait::from_millis(2500),
        "the commit was not held"
    );
    let accepted: Value = response.json().await.unwrap();
    let op = w.complete(accepted["operation_id"].as_str().unwrap()).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    assert!(
        op["evidence"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "transmitted"),
        "{op}"
    );
    // The reported deadline starts after the commit, not at creation.
    let time = |key: &str| chrono::DateTime::parse_from_rfc3339(op[key].as_str().unwrap()).unwrap();
    assert!(
        time("deadline") - time("created_at") >= Duration::milliseconds(4500),
        "{op}"
    );
}

#[tokio::test]
async fn unresolved_devices_remain_visible_and_recover_stable_identity() {
    let mut w = World::start(false).await;
    let before = w.get("/api/v1/resources").await;
    let catalog = w.dir.path().join("empty.cbor");
    zeesm::profiles::Catalog::new(vec![])
        .unwrap()
        .save(&catalog)
        .unwrap();
    let original = std::fs::read_to_string(&w.config).unwrap();
    std::fs::write(
        &w.config,
        format!(
            "development_catalog={:?}\n{original}",
            catalog.to_string_lossy()
        ),
    )
    .unwrap();
    w.restart().await;
    let unresolved = w.get("/api/v1/resources").await;
    assert_eq!(unresolved["items"].as_array().unwrap().len(), 2);
    // Without friendly profiles every standard cluster still has its generic capability.
    for r in unresolved["items"].as_array().unwrap() {
        assert_eq!(r["profile_id"], "standard.clusters", "{r}");
        assert!(
            r["components"]
                .as_array()
                .unwrap()
                .iter()
                .all(|c| c["capabilities"][0]["id"]
                    .as_str()
                    .unwrap()
                    .starts_with("zeesm.zcl.")),
            "{r}"
        );
    }
    std::fs::write(&w.config, original).unwrap();
    w.restart().await;
    let restored = w.get("/api/v1/resources").await;
    for r in before["items"].as_array().unwrap() {
        let after = restored["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["id"] == r["id"])
            .unwrap();
        assert_eq!(after["components"], r["components"]);
    }
}

#[tokio::test]
async fn composite_device_keeps_endpoint_control_and_identity_independent() {
    let mut w = World::start_shape(false, 0, 2, 0, true).await;
    let resources = w.get("/api/v1/resources").await;
    let r = resources["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["external_ids"]["ieee"] == "0x00124b0000000001")
        .unwrap();
    assert_eq!(r["profile_id"], "standard.composite");
    assert_eq!(r["components"].as_array().unwrap().len(), 3);
    let id = r["id"].as_str().unwrap();
    let first = r["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["key"] == "output")
        .unwrap()["id"]
        .as_str()
        .unwrap();
    let second = r["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["key"] == "ep2.output")
        .unwrap()["id"]
        .as_str()
        .unwrap();
    assert_eq!(
        execute(&w, "component", second, "switch.set", json!({"on":true})).await["status"],
        "succeeded"
    );
    let state = w.get(&format!("/api/v1/resources/{id}/state")).await;
    assert_eq!(
        state["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["path"] == format!("{first}/on"))
            .unwrap()["observation"]["value"],
        false
    );
    assert_eq!(
        state["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["path"] == format!("{second}/on"))
            .unwrap()["observation"]["value"],
        true
    );
    assert_eq!(
        execute(&w, "component", first, "switch.set", json!({"on":true})).await["status"],
        "succeeded"
    );
    let group = execute(
        &w,
        "network",
        NETWORK,
        "group.create",
        json!({"name":"Both endpoints","zigbee_group_id":84,"members":[first,second]}),
    )
    .await;
    assert_eq!(group["status"], "succeeded");
    assert_eq!(
        execute(
            &w,
            "group",
            group["result"]["group_id"].as_str().unwrap(),
            "group.switch.set",
            json!({"on":false})
        )
        .await["status"],
        "succeeded"
    );
    let state = w.get(&format!("/api/v1/resources/{id}/state")).await;
    assert!(
        state["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|v| v["path"].as_str().unwrap().ends_with("/on"))
            .all(|v| v["observation"]["value"] == false)
    );
    w.restart().await;
    let after = w.get(&format!("/api/v1/resources/{id}")).await;
    assert_eq!(after["components"], r["components"]);
}

#[tokio::test]
async fn scoped_group_removal_keeps_authorized_operation_outcome_visible() {
    let mut w = World::start(false).await;
    let (resource, component) = w.component().await;
    let group = execute(
        &w,
        "network",
        NETWORK,
        "group.create",
        json!({"name":"Owned group","zigbee_group_id":83,"members":[component]}),
    )
    .await;
    let group_id = group["result"]["group_id"].as_str().unwrap();
    let token = w
        .grant("group-manager", &["read", "network.manage"], &[&resource])
        .await;
    let accepted: Value = w
        .client
        .post(format!("{}/api/v1/operations", w.url))
        .bearer_auth(&token)
        .json(&request("group", group_id, "group.remove", json!({})))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let id = accepted["operation_id"].as_str().unwrap();
    assert_eq!(w.complete(id).await["status"], "succeeded");
    let response = w
        .client
        .get(format!("{}/api/v1/operations/{id}", w.url))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(
        response.json::<Value>().await.unwrap()["status"],
        "succeeded"
    );
    w.restart().await;
    assert_eq!(
        w.client
            .get(format!("{}/api/v1/operations/{id}", w.url))
            .bearer_auth(&token)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert!(
        w.get("/api/v1/groups").await["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn host_and_device_scenes_preserve_mode_values_and_partial_outcomes() {
    let mut w = World::start_fixture(false, 0, 4).await;
    let resources = w.get("/api/v1/resources").await;
    let mut switches: Vec<_> = resources["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["profile_id"] == "standard.on_off")
        .collect();
    switches.sort_by_key(|r| r["external_ids"]["ieee"].as_str().unwrap());
    let first = switches[0]["components"][0]["id"].as_str().unwrap();
    let second = switches[1]["components"][0]["id"].as_str().unwrap();
    let values = json!([{"component_id":first,"values":{"on":true}},{"component_id":second,"values":{"on":false}}]);
    let host = execute(
        &w,
        "network",
        NETWORK,
        "scene.store",
        json!({"name":"Evening","execution":"host","values":values}),
    )
    .await;
    assert_eq!(host["status"], "succeeded");
    assert_eq!(host["evidence"][0]["kind"], "durable_local_commit");
    assert_eq!(
        execute(&w, "network", NETWORK, "diagnostics.scan", json!({})).await["result"]["actuations"],
        0
    );
    let host_id = host["result"]["scene_id"].as_str().unwrap();
    w.restart().await;
    let recall = execute(&w, "scene", host_id, "scene.recall", json!({})).await;
    assert_eq!(recall["status"], "succeeded");
    assert_eq!(recall["outcomes"].as_array().unwrap().len(), 2);
    assert_eq!(
        w.get(&format!(
            "/api/v1/resources/{}/state",
            switches[0]["id"].as_str().unwrap()
        ))
        .await["items"][0]["observation"]["value"],
        true
    );
    assert_eq!(
        w.get(&format!(
            "/api/v1/resources/{}/state",
            switches[1]["id"].as_str().unwrap()
        ))
        .await["items"][0]["observation"]["value"],
        false
    );
    let group = execute(
        &w,
        "network",
        NETWORK,
        "group.create",
        json!({"name":"Scene members","zigbee_group_id":45,"members":[first,second]}),
    )
    .await;
    let device=execute(&w,"network",NETWORK,"scene.store",json!({"name":"Device evening","execution":"device","group_id":group["result"]["group_id"],"zigbee_scene_id":7,"values":values})).await;
    assert_eq!(device["status"], "failed");
    assert_eq!(device["outcomes"][0]["status"], "confirmed");
    assert_eq!(device["outcomes"][1]["status"], "failed");
    let device_id = device["result"]["scene_id"].as_str().unwrap();
    let group_id = group["result"]["group_id"].as_str().unwrap();
    assert_eq!(
        w.submit(&request("group", group_id, "group.remove", json!({})))
            .await
            .status(),
        409
    );
    assert_eq!(
        w.submit(&request(
            "group",
            group_id,
            "group.members.set",
            json!({"members":[first]})
        ))
        .await
        .status(),
        409
    );
    let updated=execute(&w,"scene",device_id,"scene.store",json!({"name":"Device evening","execution":"device","group_id":group["result"]["group_id"],"zigbee_scene_id":7,"values":[{"component_id":first,"values":{"on":false}}]})).await;
    assert_eq!(updated["status"], "succeeded");
    assert_eq!(updated["result"]["scene_id"], device_id);
    assert!(
        w.get(&format!("/api/v1/scenes/{device_id}")).await["pending_removals"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        execute(
            &w,
            "group",
            group_id,
            "group.members.set",
            json!({"members":[first]})
        )
        .await["status"],
        "succeeded"
    );
    assert_eq!(
        execute(&w, "scene", device_id, "scene.recall", json!({})).await["status"],
        "succeeded"
    );
    assert_eq!(
        w.get(&format!(
            "/api/v1/resources/{}/state",
            switches[0]["id"].as_str().unwrap()
        ))
        .await["items"][0]["observation"]["value"],
        false
    );
    assert_eq!(
        execute(&w, "scene", device_id, "scene.remove", json!({})).await["status"],
        "succeeded"
    );
    w._emulator.0.kill().unwrap();
    w._emulator.0.wait().unwrap();
    tokio::time::sleep(Wait::from_millis(100)).await;
    assert_eq!(
        execute(&w, "scene", host_id, "scene.remove", json!({})).await["status"],
        "succeeded",
        "host configuration remains editable while the coordinator is offline"
    );
    assert!(
        w.get("/api/v1/scenes").await["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn host_scene_deadline_preserves_per_target_uncertainty_without_replay() {
    let w = World::start_fixture(false, 200, 6).await;
    let resources = w.get("/api/v1/resources").await;
    let values: Vec<_> = resources["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["profile_id"] == "standard.on_off")
        .map(|r| json!({"component_id":r["components"][0]["id"],"values":{"on":true}}))
        .collect();
    let scene = execute(
        &w,
        "network",
        NETWORK,
        "scene.store",
        json!({"name":"Timed scene","execution":"host","values":values}),
    )
    .await;
    let mut req = request(
        "scene",
        scene["result"]["scene_id"].as_str().unwrap(),
        "scene.recall",
        json!({}),
    );
    req["timeout_ms"] = json!(300);
    let accepted: Value = w.submit(&req).await.json().await.unwrap();
    let op = w.complete(accepted["operation_id"].as_str().unwrap()).await;
    assert_eq!(op["status"], "unknown");
    assert_eq!(op["outcomes"][0]["status"], "confirmed");
    assert_eq!(op["outcomes"][1]["status"], "unknown");
    assert_eq!(op["outcomes"][2]["status"], "not_transmitted");
    tokio::time::sleep(Wait::from_millis(1300)).await;
    let retried: Value = w.submit(&req).await.json().await.unwrap();
    assert_eq!(retried["operation_id"], accepted["operation_id"]);
    assert_eq!(
        execute(&w, "network", NETWORK, "diagnostics.scan", json!({})).await["result"]["actuations"],
        2
    );
}

#[tokio::test]
async fn binding_readback_permissions_restart_and_removal() {
    let mut w = World::start_fixture(false, 0, 4).await;
    let resources = w.get("/api/v1/resources").await;
    let switches: Vec<_> = resources["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["profile_id"] == "standard.on_off")
        .collect();
    let source = switches[0]["components"][0]["id"].as_str().unwrap();
    let destination = switches[1]["components"][0]["id"].as_str().unwrap();
    let args =
        json!({"source":source,"cluster":6,"destination":{"kind":"component","id":destination}});
    let restricted = w
        .grant(
            "source-only",
            &["read", "network.manage"],
            &[switches[0]["id"].as_str().unwrap()],
        )
        .await;
    let denied = w
        .client
        .post(format!("{}/api/v1/operations", w.url))
        .bearer_auth(&restricted)
        .json(&request("network", NETWORK, "binding.set", args.clone()))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), 403);
    let operation = execute(&w, "network", NETWORK, "binding.set", args.clone()).await;
    assert_eq!(operation["status"], "succeeded");
    let id = operation["result"]["binding_id"].as_str().unwrap();
    let binding = w.get(&format!("/api/v1/bindings/{id}")).await;
    assert_eq!(binding["status"], "confirmed");
    assert_eq!(binding["revision"], binding["observed_revision"]);
    let hidden: Value = w
        .client
        .get(format!("{}/api/v1/bindings", w.url))
        .bearer_auth(&restricted)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(hidden["items"].as_array().unwrap().is_empty());
    let repeated = execute(&w, "network", NETWORK, "binding.set", args.clone()).await;
    assert_eq!(repeated["result"]["binding_id"], id);
    assert_eq!(
        w.get("/api/v1/bindings").await["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    w.restart().await;
    assert_eq!(
        execute(&w, "binding", id, "binding.read", json!({})).await["status"],
        "succeeded"
    );
    let mut stale = request("binding", id, "binding.remove", json!({}));
    stale["expected_revision"] = json!("1");
    assert_eq!(w.submit(&stale).await.status(), 409);
    assert_eq!(
        execute(&w, "binding", id, "binding.remove", json!({})).await["status"],
        "succeeded"
    );
    assert!(
        w.get("/api/v1/bindings").await["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let mut unsupported = args;
    unsupported["cluster"] = json!(65535);
    assert_eq!(
        execute(&w, "network", NETWORK, "binding.set", unsupported).await["status"],
        "failed"
    );
}

#[tokio::test]
async fn unsolicited_reports_continue_during_commands_and_disconnect_marks_stale() {
    let mut w = World::start_reporting(false, 1000, 2, 50).await;
    let (switch, component) = w.component().await;
    let resources = w.get("/api/v1/resources").await;
    let temperature = resources["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["profile_id"] == "standard.temperature")
        .unwrap()["id"]
        .as_str()
        .unwrap();
    let state_path = format!("/api/v1/resources/{temperature}/state");
    let before = w.get(&state_path).await["items"][0]["observation"].clone();
    let accepted: Value = w
        .submit(&request(
            "component",
            &component,
            "switch.set",
            json!({"on":true}),
        ))
        .await
        .json()
        .await
        .unwrap();
    let operation = accepted["operation_id"].as_str().unwrap();
    tokio::time::sleep(Wait::from_millis(300)).await;
    let during = w.get(&state_path).await["items"][0]["observation"].clone();
    assert_ne!(
        before["observed_at"], during["observed_at"],
        "unsolicited reports must continue during an in-flight command"
    );
    assert_eq!(
        w.get(&format!("/api/v1/operations/{operation}")).await["status"],
        "running"
    );
    assert_eq!(w.complete(operation).await["status"], "succeeded");
    assert_eq!(
        w.get(&format!("/api/v1/resources/{switch}/state")).await["items"][0]["observation"]["value"],
        true
    );
    w._emulator.0.kill().unwrap();
    w._emulator.0.wait().unwrap();
    for _ in 0..20 {
        tokio::time::sleep(Wait::from_millis(100)).await;
        if w.get("/api/v1/health").await["networks"][0]["state"] == "disconnected" {
            break;
        }
    }
    assert_eq!(
        w.get("/api/v1/health").await["networks"][0]["state"],
        "disconnected"
    );
    assert!(
        w.get("/api/v1/resources").await["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["availability"] == "unavailable")
    );
    assert_eq!(
        w.get(&state_path).await["items"][0]["observation"]["stale"],
        true
    );
}

#[tokio::test]
async fn groups_persist_reconcile_partial_membership_and_control() {
    let mut w = World::start(false).await;
    let (resource, component) = w.component().await;
    let resources = w.get("/api/v1/resources").await;
    let temperature = resources["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["profile_id"] == "standard.temperature")
        .unwrap()["components"][0]["id"]
        .clone();
    let created = execute(
        &w,
        "network",
        NETWORK,
        "group.create",
        json!({"name":"Living room","zigbee_group_id":42,"members":[component,temperature]}),
    )
    .await;
    assert_eq!(created["status"], "failed");
    assert_eq!(created["error"]["code"], "partial_completion");
    assert_eq!(created["outcomes"].as_array().unwrap().len(), 2);
    let id = created["result"]["group_id"].as_str().unwrap().to_owned();
    let group = w.get(&format!("/api/v1/groups/{id}")).await;
    assert_eq!(group["members"].as_array().unwrap().len(), 2);
    assert_eq!(group["confirmed_members"], json!([component]));
    assert_eq!(group["status"], "partial");
    assert!(group["observed_revision"].is_null());
    assert_eq!(
        w.submit(&request(
            "network",
            NETWORK,
            "group.create",
            json!({"name":"Duplicate","zigbee_group_id":42,"members":[]})
        ))
        .await
        .status(),
        409
    );
    let changed = execute(
        &w,
        "group",
        &id,
        "group.members.set",
        json!({"members":[component]}),
    )
    .await;
    assert_eq!(changed["status"], "succeeded");
    let group = w.get(&format!("/api/v1/groups/{id}")).await;
    assert_eq!(group["revision"], group["observed_revision"]);
    let mut stale = request("group", &id, "group.switch.set", json!({"on":true}));
    stale["expected_revision"] = json!("1");
    assert_eq!(w.submit(&stale).await.status(), 409);
    let command = execute(&w, "group", &id, "group.switch.set", json!({"on":true})).await;
    assert_eq!(command["status"], "succeeded");
    assert_eq!(
        w.get(&format!("/api/v1/resources/{resource}/state")).await["items"][0]["observation"]["value"],
        true
    );
    w.restart().await;
    assert_eq!(
        w.get(&format!("/api/v1/groups/{id}")).await["name"],
        "Living room"
    );
    assert_eq!(
        execute(&w, "group", &id, "group.read", json!({})).await["status"],
        "succeeded"
    );
    assert_eq!(
        execute(&w, "group", &id, "group.remove", json!({})).await["status"],
        "succeeded"
    );
    assert!(
        w.get("/api/v1/groups").await["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn interrupted_group_intent_is_not_replayed_and_can_be_read_back() {
    let mut w = World::start_options(false, 400).await;
    let (_, component) = w.component().await;
    let req = request(
        "network",
        NETWORK,
        "group.create",
        json!({"name":"Recovery test","zigbee_group_id":43,"members":[component]}),
    );
    let accepted: Value = w.submit(&req).await.json().await.unwrap();
    let op_id = accepted["operation_id"].as_str().unwrap();
    for _ in 0..100 {
        if w.get(&format!("/api/v1/operations/{op_id}")).await["status"] == "running" {
            break;
        }
        tokio::time::sleep(Wait::from_millis(5)).await;
    }
    let groups = w.get("/api/v1/groups").await;
    let id = groups["items"][0]["id"].as_str().unwrap().to_owned();
    assert_eq!(groups["items"][0]["status"], "pending");
    w.restart().await;
    assert_eq!(w.complete(op_id).await["status"], "unknown");
    assert_eq!(
        w.get(&format!("/api/v1/groups/{id}")).await["status"],
        "unknown"
    );
    let retry: Value = w.submit(&req).await.json().await.unwrap();
    assert_eq!(retry["operation_id"], op_id);
    let read = execute(&w, "group", &id, "group.read", json!({})).await;
    assert!(matches!(
        read["status"].as_str(),
        Some("succeeded" | "failed")
    ));
    assert_eq!(
        w.get("/api/v1/groups").await["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn scoped_credentials_filter_http_websocket_and_survive_revocation_restart() {
    let mut w = World::start(false).await;
    let (resource, component) = w.component().await;
    let other = w.get("/api/v1/resources").await["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] != resource)
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let token = w.grant("reader", &["read"], &[&resource]).await;
    let visible: Value = w
        .client
        .get(format!("{}/api/v1/resources", w.url))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(visible["items"].as_array().unwrap().len(), 1);
    assert_eq!(visible["items"][0]["id"], resource);
    assert_eq!(
        w.client
            .get(format!("{}/api/v1/resources/{other}/state", w.url))
            .bearer_auth(&token)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(
        w.client
            .get(format!("{}/api/v1/configuration", w.url))
            .bearer_auth(&token)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    let denied = w
        .client
        .post(format!("{}/api/v1/operations", w.url))
        .bearer_auth(&token)
        .json(&request(
            "component",
            &component,
            "switch.set",
            json!({"on":true}),
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), 403);
    let ws_request = w.url.replace("http://", "ws://").to_owned() + "/api/v1/ws";
    let mut ws_request = ws_request.into_client_request().unwrap();
    ws_request
        .headers_mut()
        .insert("authorization", format!("Bearer {token}").parse().unwrap());
    ws_request
        .headers_mut()
        .insert("sec-websocket-protocol", "zeesm.v1".parse().unwrap());
    let (mut socket, _) = connect_async(ws_request).await.unwrap();
    socket
        .send(Message::Text(
            json!({"jsonrpc":"2.0","id":"s","method":"stream.subscribe","params":{}})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
    loop {
        if let Message::Text(text) = socket.next().await.unwrap().unwrap() {
            let v: Value = serde_json::from_str(&text).unwrap();
            if v["method"] == "stream.snapshot.page" {
                assert_eq!(
                    v["params"]["data"]["resources"].as_array().unwrap().len(),
                    1
                );
                assert_eq!(v["params"]["data"]["state"].as_object().unwrap().len(), 1);
                break;
            }
        }
    }
    socket.send(Message::Text(json!({"jsonrpc":"2.0","id":"denied","method":"operations.submit","params":request("component",&component,"switch.toggle",json!({}))}).to_string().into())).await.unwrap();
    loop {
        if let Message::Text(text) = socket.next().await.unwrap().unwrap() {
            let v: Value = serde_json::from_str(&text).unwrap();
            if v["id"] == "denied" {
                assert_eq!(v["error"]["data"]["code"], "permission_denied");
                break;
            }
        }
    }
    let session = w
        .client
        .post(format!("{}/api/v1/session", w.url))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    let cookie = session.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let revoke = json!({"request_id":Uuid::new_v4(),"admit_before":(Utc::now()+Duration::seconds(30)).to_rfc3339()});
    assert_eq!(
        w.client
            .post(format!("{}/api/v1/credentials/reader/revoke", w.url))
            .bearer_auth(&w.token)
            .json(&revoke)
            .send()
            .await
            .unwrap()
            .status(),
        202
    );
    assert_eq!(
        w.client
            .get(format!("{}/api/v1/resources", w.url))
            .bearer_auth(&token)
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(
        w.client
            .get(format!("{}/api/v1/resources", w.url))
            .header("cookie", cookie)
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    tokio::time::timeout(Wait::from_secs(2), async {
        while let Some(Ok(message)) = socket.next().await {
            if matches!(message, Message::Close(_)) {
                break;
            }
        }
    })
    .await
    .unwrap();
    w.restart().await;
    assert_eq!(
        w.client
            .get(format!("{}/api/v1/resources", w.url))
            .bearer_auth(&token)
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
}

#[tokio::test]
async fn revocation_cancels_queued_control_before_transmission() {
    let mut w = World::start_options(false, 300).await;
    let (resource, component) = w.component().await;
    let token = w
        .grant("controller", &["read", "control"], &[&resource])
        .await;
    let busy: Value = w
        .submit(&request("network", NETWORK, "diagnostics.scan", json!({})))
        .await
        .json()
        .await
        .unwrap();
    for _ in 0..50 {
        if w.get(&format!(
            "/api/v1/operations/{}",
            busy["operation_id"].as_str().unwrap()
        ))
        .await["status"]
            == "running"
        {
            break;
        }
        tokio::time::sleep(Wait::from_millis(5)).await;
    }
    let queued: Value = w
        .client
        .post(format!("{}/api/v1/operations", w.url))
        .bearer_auth(&token)
        .json(&request(
            "component",
            &component,
            "switch.toggle",
            json!({}),
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let revoke = json!({"request_id":Uuid::new_v4(),"admit_before":(Utc::now()+Duration::seconds(30)).to_rfc3339()});
    assert_eq!(
        w.client
            .post(format!("{}/api/v1/credentials/controller/revoke", w.url))
            .bearer_auth(&w.token)
            .json(&revoke)
            .send()
            .await
            .unwrap()
            .status(),
        202
    );
    assert_eq!(
        w.complete(queued["operation_id"].as_str().unwrap()).await["status"],
        "cancelled"
    );
    let scan = execute(&w, "network", NETWORK, "diagnostics.scan", json!({})).await;
    assert_eq!(scan["result"]["actuations"], 0);
}

#[tokio::test]
async fn authentication_failures_are_throttled_without_locking_valid_credentials() {
    let w = World::start(false).await;
    for _ in 0..5 {
        assert_eq!(
            w.client
                .post(format!("{}/api/v1/session", w.url))
                .bearer_auth("invalid")
                .send()
                .await
                .unwrap()
                .status(),
            401
        );
    }
    assert_eq!(
        w.client
            .post(format!("{}/api/v1/session", w.url))
            .bearer_auth("invalid")
            .send()
            .await
            .unwrap()
            .status(),
        429
    );
    assert_eq!(
        w.client
            .get(format!("{}/api/v1/info", w.url))
            .bearer_auth(&w.token)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    let mut limited = false;
    for _ in 0..70 {
        let response = w
            .client
            .get(format!("{}/api/v1/info", w.url))
            .bearer_auth(&w.token)
            .send()
            .await
            .unwrap();
        if response.status() == 429 {
            limited = true;
            break;
        }
        assert_eq!(response.status(), 200);
    }
    assert!(limited, "principal request burst must be bounded");
    tokio::time::sleep(Wait::from_millis(100)).await;
    assert_eq!(
        w.client
            .get(format!("{}/api/v1/info", w.url))
            .bearer_auth(&w.token)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
}

#[tokio::test]
async fn tls_requires_trusted_certificate_and_keeps_authentication() {
    let mut w = World::start(false).await;
    let key = w.dir.path().join("tls-key.pem");
    let certificate = w.dir.path().join("tls-cert.pem");
    let generated = Command::new("openssl")
        .args([
            "req",
            "-x509",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-sha256",
            "-days",
            "1",
            "-subj",
            "/CN=localhost",
            "-addext",
            "subjectAltName=DNS:localhost,IP:127.0.0.1",
            "-addext",
            "basicConstraints=critical,CA:FALSE",
            "-addext",
            "extendedKeyUsage=serverAuth",
            "-keyout",
        ])
        .arg(&key)
        .arg("-out")
        .arg(&certificate)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(generated.success());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let mut config = std::fs::read_to_string(&w.config).unwrap();
    config.push_str(&format!(
        "\n[api.tls]\ncertificate_file={:?}\nprivate_key_file={:?}\n",
        certificate.to_string_lossy(),
        key.to_string_lossy()
    ));
    std::fs::write(&w.config, config).unwrap();
    let certificate = reqwest::Certificate::from_pem(&std::fs::read(certificate).unwrap()).unwrap();
    w.client = Client::builder()
        .add_root_certificate(certificate)
        .build()
        .unwrap();
    w.url = w.url.replace("http://", "https://");
    w.restart().await;
    let info = w.get("/api/v1/info").await;
    assert_eq!(info["name"], "zeesm");
    // The web UI footer shows the build; the commit is present only when the build set one.
    assert!(info["build"]["profile"].is_string());
    assert!(info["build"]["source_commit"].is_null() || info["build"]["source_commit"].is_string());
    assert!(info["build"]["built_at"].is_null() || info["build"]["built_at"].is_string());
    assert!(
        Client::new()
            .get(format!("{}/api/v1/info", w.url))
            .bearer_auth(&w.token)
            .send()
            .await
            .is_err(),
        "untrusted certificate must fail verification"
    );
    assert_eq!(
        w.client
            .get(format!("{}/api/v1/info", w.url))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    let (_, component) = w.component().await;
    assert_eq!(
        execute(
            &w,
            "component",
            &component,
            "switch.set",
            json!({"on":true})
        )
        .await["status"],
        "succeeded"
    );
    assert!(
        Client::new()
            .get(format!(
                "{}/api/v1/info",
                w.url.replace("https://", "http://")
            ))
            .send()
            .await
            .is_err(),
        "TLS port must not accept plaintext"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn unix_socket_maps_peer_identity_and_recovers_stale_socket_safely() {
    use std::os::unix::fs::PermissionsExt;
    let mut w = World::start(false).await;
    let (_, component) = w.component().await;
    w.grant("local-reader", &["read"], &[]).await;
    let socket = w.dir.path().join("api.sock");
    let uid = unsafe { libc::geteuid() };
    let config = std::fs::read_to_string(&w.config).unwrap().replace(
        "unix_socket=\"\"",
        &format!(
            "unix_socket={:?}\nadministrator_uid={} ",
            socket.to_string_lossy(),
            uid.saturating_add(1)
        ),
    );
    std::fs::write(
        &w.config,
        format!("{config}\n[api.unix_peers]\n\"{uid}\"=\"local-reader\"\n"),
    )
    .unwrap();
    w.restart().await;
    assert_eq!(
        std::fs::metadata(&socket).unwrap().permissions().mode() & 0o777,
        0o660
    );
    let client = Client::builder()
        .unix_socket(socket.clone())
        .build()
        .unwrap();
    let resources: Value = client
        .get("http://localhost/api/v1/resources")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(resources["items"].as_array().unwrap().len(), 2);
    assert_eq!(
        client
            .post("http://localhost/api/v1/operations")
            .json(&request(
                "component",
                &component,
                "switch.toggle",
                json!({})
            ))
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(
        client
            .post("http://localhost/api/v1/operations")
            .bearer_auth(&w.token)
            .json(&request(
                "component",
                &component,
                "switch.toggle",
                json!({})
            ))
            .send()
            .await
            .unwrap()
            .status(),
        403,
        "bearer header must not change authenticated Unix peer identity"
    );
    w.restart().await;
    assert_eq!(
        client
            .get("http://localhost/api/v1/info")
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    std::fs::write(&w.config, &config).unwrap();
    w.restart().await;
    assert_eq!(
        client
            .get("http://localhost/api/v1/info")
            .send()
            .await
            .unwrap()
            .status(),
        401,
        "unknown peer must be denied"
    );
    w.daemon.take();
    let blocked = w.dir.path().join("not-a-socket");
    std::fs::write(&blocked, "preserve me").unwrap();
    let config = config.replace(
        &format!("unix_socket={:?}", socket.to_string_lossy()),
        &format!("unix_socket={:?}", blocked.to_string_lossy()),
    );
    std::fs::write(&w.config, config).unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_zeesm"))
        .args(["serve", "--config"])
        .arg(&w.config)
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("refusing to replace"));
    assert_eq!(std::fs::read_to_string(blocked).unwrap(), "preserve me");
}

#[tokio::test]
async fn expired_operation_retention_is_pruned_and_old_requests_do_not_reexecute() {
    let mut w = World::start(false).await;
    let (_, component) = w.component().await;
    let mut req = request("component", &component, "switch.toggle", json!({}));
    req["admit_before"] = json!(
        (Utc::now() + Duration::milliseconds(500))
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
    );
    let accepted: Value = w.submit(&req).await.json().await.unwrap();
    let id = accepted["operation_id"].as_str().unwrap();
    assert_eq!(w.complete(id).await["status"], "succeeded");
    w.daemon.take();
    let db = rusqlite::Connection::open(w.dir.path().join("data/zeesm.sqlite")).unwrap();
    let body: String = db
        .query_row("SELECT body FROM operations WHERE id=?1", [id], |r| {
            r.get(0)
        })
        .unwrap();
    let mut op: Value = serde_json::from_str(&body).unwrap();
    op["updated_at"] = json!((Utc::now() - Duration::hours(2)).to_rfc3339());
    db.execute(
        "UPDATE operations SET body=?1 WHERE id=?2",
        [op.to_string(), id.to_owned()],
    )
    .unwrap();
    drop(db);
    tokio::time::sleep(Wait::from_millis(550)).await;
    w.restart().await;
    assert!(
        w.get("/api/v1/operations").await["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(w.submit(&req).await.status(), 410);
    assert_eq!(
        execute(&w, "network", NETWORK, "diagnostics.scan", json!({})).await["result"]["actuations"],
        1
    );
}

#[tokio::test]
async fn storage_failure_prevents_actuation_and_reports_degraded_health() {
    let w = World::start(false).await;
    let (_, component) = w.component().await;
    let db = rusqlite::Connection::open(w.dir.path().join("data/zeesm.sqlite")).unwrap();
    db.execute_batch("CREATE TRIGGER fail_operation_admission BEFORE INSERT ON operations BEGIN SELECT RAISE(ABORT,'injected storage write failure'); END;").unwrap();
    let req = request("component", &component, "switch.toggle", json!({}));
    assert_eq!(w.submit(&req).await.status(), 503);
    assert_eq!(w.get("/api/v1/health").await["storage"], "unavailable");
    assert!(
        w.get("/api/v1/operations").await["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    db.execute_batch("DROP TRIGGER fail_operation_admission;")
        .unwrap();
    drop(db);
    assert_eq!(
        execute(&w, "network", NETWORK, "diagnostics.scan", json!({})).await["result"]["actuations"],
        0
    );
    let accepted: Value = w.submit(&req).await.json().await.unwrap();
    assert_eq!(
        w.complete(accepted["operation_id"].as_str().unwrap()).await["result"]["actuations"],
        1
    );
    assert_eq!(w.get("/api/v1/health").await["storage"], "ready");
}

#[tokio::test]
async fn full_size_coordinator_inventory_is_paged_and_devices_remain_independent() {
    for count in [250, 1000] {
        let w = World::start_fixture(false, 0, count).await;
        let mut resources = vec![];
        let mut cursor = None::<String>;
        loop {
            let page = w
                .get(&format!(
                    "/api/v1/resources?limit=100{}",
                    cursor
                        .as_ref()
                        .map(|c| format!("&cursor={c}"))
                        .unwrap_or_default()
                ))
                .await;
            assert!(serde_json::to_vec(&page).unwrap().len() <= 256 * 1024);
            resources.extend(page["items"].as_array().unwrap().iter().cloned());
            cursor = page["next_cursor"].as_str().map(str::to_owned);
            if cursor.is_none() {
                break;
            }
        }
        assert_eq!(resources.len(), count);
        let last_ieee = format!("0x{:016x}", 0x00124b0000000000u64 + count as u64 - 1);
        let last = resources
            .iter()
            .find(|r| r["external_ids"]["ieee"] == last_ieee)
            .unwrap();
        let component = last["components"][0]["id"].as_str().unwrap();
        assert_eq!(
            execute(&w, "component", component, "switch.set", json!({"on":true})).await["status"],
            "succeeded"
        );
        assert_eq!(
            w.get(&format!(
                "/api/v1/resources/{}/state",
                last["id"].as_str().unwrap()
            ))
            .await["items"][0]["observation"]["value"],
            true
        );
        let first = resources
            .iter()
            .find(|r| r["external_ids"]["ieee"] == "0x00124b0000000001")
            .unwrap();
        assert_eq!(
            w.get(&format!(
                "/api/v1/resources/{}/state",
                first["id"].as_str().unwrap()
            ))
            .await["items"][0]["observation"]["value"],
            false
        );
    }
}

#[tokio::test]
async fn large_websocket_snapshot_is_bounded_and_precedes_live_changes() {
    let w = World::start_fixture(false, 0, 1000).await;
    let (_, component) = w.component().await;
    let mut upgrade = (w.url.replace("http://", "ws://") + "/api/v1/ws")
        .into_client_request()
        .unwrap();
    upgrade.headers_mut().insert(
        "authorization",
        format!("Bearer {}", w.token).parse().unwrap(),
    );
    upgrade
        .headers_mut()
        .insert("sec-websocket-protocol", "zeesm.v1".parse().unwrap());
    let (mut socket, _) = connect_async(upgrade).await.unwrap();
    socket
        .send(Message::Text(
            json!({"jsonrpc":"2.0","id":"snapshot","method":"stream.subscribe","params":{}})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
    let mut resources = 0;
    let mut states = 0;
    let mut pages = 0;
    let mut at = Value::Null;
    let mut operation = Value::Null;
    loop {
        let message = tokio::time::timeout(Wait::from_secs(10), socket.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        if let Message::Text(text) = message {
            assert!(text.len() <= 256 * 1024);
            let value: Value = serde_json::from_str(&text).unwrap();
            assert!(value.get("error").is_none(), "{value}");
            match value["method"].as_str() {
                Some("stream.snapshot.begin") => {
                    at = value["params"]["at"].clone();
                    operation = w
                        .submit(&request(
                            "component",
                            &component,
                            "switch.set",
                            json!({"on":true}),
                        ))
                        .await
                        .json()
                        .await
                        .unwrap();
                }
                Some("stream.snapshot.page") => {
                    pages += 1;
                    let data = &value["params"]["data"];
                    assert_eq!(data["at"], at);
                    resources += data["resources"].as_array().unwrap().len();
                    states += data["state"].as_object().unwrap().len();
                }
                Some("stream.snapshot.end") => {
                    assert_eq!(value["params"]["at"], at);
                    break;
                }
                Some("stream.change") => panic!("live change interleaved with snapshot"),
                _ => {}
            }
        }
    }
    assert_eq!(resources, 1000);
    assert_eq!(states, 1000);
    assert!(pages > 1);
    assert_eq!(
        w.complete(operation["operation_id"].as_str().unwrap())
            .await["status"],
        "succeeded"
    );
    loop {
        if let Message::Text(text) = tokio::time::timeout(Wait::from_secs(3), socket.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
        {
            let value: Value = serde_json::from_str(&text).unwrap();
            if value["method"] == "stream.change" && value["params"]["change"]["kind"] == "state" {
                assert!(
                    value["params"]["change"]["cursor"]["seq"]
                        .as_str()
                        .unwrap()
                        .parse::<u64>()
                        .unwrap()
                        > at["seq"].as_str().unwrap().parse::<u64>().unwrap()
                );
                break;
            }
        }
    }
}

#[tokio::test]
async fn control_is_durable_idempotent_and_observed() {
    let mut w = World::start(false).await;
    let (resource, component) = w.component().await;
    let req = request("component", &component, "switch.set", json!({"on":true}));
    let r = w.submit(&req).await;
    assert_eq!(r.status(), 202);
    let accepted: Value = r.json().await.unwrap();
    let id = accepted["operation_id"].as_str().unwrap();
    let op = w.complete(id).await;
    assert_eq!(op["status"], "succeeded");
    assert_eq!(op["result"]["actuations"], 1);
    assert!(
        op["evidence"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "observed_state")
    );
    let retry: Value = w.submit(&req).await.json().await.unwrap();
    assert_eq!(retry["operation_id"], id);
    let mut conflict = req.clone();
    conflict["arguments"]["on"] = json!(false);
    assert_eq!(w.submit(&conflict).await.status(), 409);
    let state = w.get(&format!("/api/v1/resources/{resource}/state")).await;
    assert_eq!(state["items"][0]["observation"]["value"], true);
    w.restart().await;
    assert_eq!(w.component().await, (resource.clone(), component));
    let retry: Value = w.submit(&req).await.json().await.unwrap();
    assert_eq!(retry["operation_id"], id);
    assert_eq!(w.complete(id).await["result"]["actuations"], 1);
    let scan = request("network", NETWORK, "diagnostics.scan", json!({}));
    let accepted: Value = w.submit(&scan).await.json().await.unwrap();
    assert_eq!(
        w.complete(accepted["operation_id"].as_str().unwrap()).await["result"]["actuations"],
        1
    );
    assert!(w.dir.path().join("data/zeesm.sqlite").exists());
}
#[tokio::test]
async fn admission_rejects_unauthorized_stale_and_invalid_commands() {
    let w = World::start(false).await;
    let (_, component) = w.component().await;
    assert_eq!(
        w.client
            .get(format!("{}/api/v1/info", w.url))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(
        w.client
            .get(format!("{}/api/v1/info", w.url))
            .bearer_auth("incorrect")
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(
        w.client
            .get(format!("{}/api/v1/info", w.url))
            .bearer_auth(&w.token)
            .header("Origin", "https://attacker.invalid")
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    let mut req = request(
        "component",
        &component,
        "switch.set",
        json!({"on":true,"extra":0}),
    );
    assert_eq!(w.submit(&req).await.status(), 422);
    req["arguments"] = json!({"on":true});
    req["admit_before"] = json!((Utc::now() - Duration::seconds(1)).to_rfc3339());
    assert_eq!(w.submit(&req).await.status(), 410);
    let mut req = request("component", &component, "switch.set", json!({"on":true}));
    req["expected_revision"] = json!("999");
    assert_eq!(w.submit(&req).await.status(), 409);
    let req = request(
        "network",
        NETWORK,
        "network.permit_join",
        json!({"seconds":255}),
    );
    assert_eq!(w.submit(&req).await.status(), 422);
    let scan = request("network", NETWORK, "diagnostics.scan", json!({}));
    let accepted: Value = w.submit(&scan).await.json().await.unwrap();
    assert_eq!(
        w.complete(accepted["operation_id"].as_str().unwrap()).await["result"]["actuations"],
        0
    );
}
#[tokio::test]
async fn disconnected_non_idempotent_command_is_not_replayed() {
    let w = World::start(true).await;
    let (_, component) = w.component().await;
    let req = request("component", &component, "switch.toggle", json!({}));
    let accepted: Value = w.submit(&req).await.json().await.unwrap();
    let id = accepted["operation_id"].as_str().unwrap();
    assert_eq!(w.complete(id).await["status"], "unknown");
    tokio::time::sleep(Wait::from_millis(1400)).await;
    let retry: Value = w.submit(&req).await.json().await.unwrap();
    assert_eq!(retry["operation_id"], id);
    assert_eq!(retry["status"], "unknown");
    let scan = request("network", NETWORK, "diagnostics.scan", json!({}));
    let accepted: Value = w.submit(&scan).await.json().await.unwrap();
    assert_eq!(
        w.complete(accepted["operation_id"].as_str().unwrap()).await["result"]["actuations"],
        1
    );
}
#[tokio::test]
async fn pagination_uses_stable_snapshot_and_rejects_cursor_reuse() {
    let w = World::start(false).await;
    let first = w.get("/api/v1/resources?limit=1").await;
    let cursor = first["next_cursor"].as_str().unwrap();
    let current = w.get("/api/v1/resources").await;
    let other = current["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] != first["items"][0]["id"])
        .unwrap();
    assert_eq!(
        execute(
            &w,
            "resource",
            other["id"].as_str().unwrap(),
            "device.settings",
            json!({"name":"Renamed after snapshot"})
        )
        .await["status"],
        "succeeded"
    );
    let second = w
        .get(&format!("/api/v1/resources?limit=1&cursor={cursor}"))
        .await;
    assert_eq!(first["snapshot_id"], second["snapshot_id"]);
    assert_ne!(first["items"][0]["id"], second["items"][0]["id"]);
    assert_eq!(second["items"][0]["name"], other["name"]);
    assert_eq!(
        w.get(&format!(
            "/api/v1/resources/{}",
            other["id"].as_str().unwrap()
        ))
        .await["name"],
        "Renamed after snapshot"
    );
    assert_eq!(second["next_cursor"], Value::Null);
    assert_eq!(
        w.client
            .get(format!("{}/api/v1/resources?cursor={cursor}", w.url))
            .bearer_auth(&w.token)
            .send()
            .await
            .unwrap()
            .status(),
        410
    );
}
#[tokio::test]
async fn websocket_filtered_subscriptions_quotas_unsubscribe_and_cancellation() {
    let w = World::start_options(false, 250).await;
    let (resource, component) = w.component().await;
    let resources = w.get("/api/v1/resources").await;
    let temperature = resources["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["profile_id"] == "standard.temperature")
        .unwrap()["components"][0]["id"]
        .clone();
    let mut handshake = format!("{}/api/v1/ws", w.url.replace("http:", "ws:"))
        .into_client_request()
        .unwrap();
    handshake.headers_mut().insert(
        "Authorization",
        format!("Bearer {}", w.token).parse().unwrap(),
    );
    handshake
        .headers_mut()
        .insert("Sec-WebSocket-Protocol", "zeesm.v1".parse().unwrap());
    let (mut ws, _) = connect_async(handshake).await.unwrap();
    async fn next(
        ws: &mut tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
    ) -> Value {
        loop {
            if let Message::Text(t) = tokio::time::timeout(Wait::from_secs(5), ws.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap()
            {
                return serde_json::from_str(&t).unwrap();
            }
        }
    }
    async fn rpc(
        ws: &mut tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
        id: &str,
        method: &str,
        params: Value,
    ) -> Value {
        ws.send(Message::Text(
            json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
        loop {
            let m = next(ws).await;
            if m["id"] == id {
                return m;
            }
        }
    }
    let first = rpc(
        &mut ws,
        "sub0",
        "stream.subscribe",
        json!({"filter":{"resources":[resource],"kinds":["state"]}}),
    )
    .await;
    let switch_sid = first["result"]["subscription_id"].clone();
    assert!(switch_sid.is_string());
    let at = loop {
        let m = next(&mut ws).await;
        if m["method"] == "stream.snapshot.page" {
            assert_eq!(
                m["params"]["data"]["resources"].as_array().unwrap().len(),
                0
            );
            assert!(
                m["params"]["data"]["networks"]
                    .as_array()
                    .unwrap()
                    .is_empty()
            );
            assert_eq!(m["params"]["data"]["state"].as_object().unwrap().len(), 1);
        }
        if m["method"] == "stream.snapshot.end" {
            break m["params"]["at"].clone();
        }
    };
    let second = rpc(
        &mut ws,
        "sub1",
        "stream.subscribe",
        json!({"filter":{"components":[temperature],"kinds":["state"]},"after":at}),
    )
    .await;
    let temperature_sid = second["result"]["subscription_id"].clone();
    let ops = rpc(
        &mut ws,
        "sub2",
        "stream.subscribe",
        json!({"filter":{"components":[component],"kinds":["operation"]},"after":at}),
    )
    .await;
    let operation_sid = ops["result"]["subscription_id"].clone();
    for n in 3..8 {
        let r = rpc(
            &mut ws,
            &format!("sub{n}"),
            "stream.subscribe",
            json!({"filter":{"kinds":["network"]},"after":at}),
        )
        .await;
        assert!(r["result"]["subscription_id"].is_string());
    }
    assert_eq!(
        rpc(
            &mut ws,
            "overflow",
            "stream.subscribe",
            json!({"filter":{}})
        )
        .await["error"]["data"]["code"],
        "resource_limit"
    );
    let result = rpc(
        &mut ws,
        "set",
        "operations.submit",
        request("component", &component, "switch.set", json!({"on":true})),
    )
    .await;
    let operation_id = result["result"]["operation_id"].clone();
    assert!(operation_id.is_string());
    let mut observed = false;
    let mut completed = false;
    while !observed || !completed {
        let m = next(&mut ws).await;
        if m["method"] != "stream.change" {
            continue;
        }
        let sid = &m["params"]["subscription_id"];
        assert_ne!(sid, &temperature_sid);
        let change = &m["params"]["change"];
        if change["kind"] == "state" {
            assert_eq!(sid, &switch_sid);
            observed = true;
        }
        if change["kind"] == "operation" {
            assert_eq!(sid, &operation_sid);
            if change["data"]["operation_id"] == operation_id
                && change["data"]["status"] == "succeeded"
            {
                completed = true;
            }
        }
    }
    assert!(observed);
    assert!(
        rpc(
            &mut ws,
            "unsub",
            "stream.unsubscribe",
            json!({"subscription_id":switch_sid})
        )
        .await["result"]
            .is_object()
    );
    assert_eq!(
        rpc(
            &mut ws,
            "invalid",
            "stream.subscribe",
            json!({"filter":{"typo":[]}})
        )
        .await["error"]["code"],
        -32602
    );
    let too_many: Vec<_> = (0..257).map(|_| Uuid::new_v4()).collect();
    assert_eq!(
        rpc(
            &mut ws,
            "too-many",
            "stream.subscribe",
            json!({"filter":{"resources":too_many}})
        )
        .await["error"]["code"],
        -32602
    );
    let active = rpc(
        &mut ws,
        "active",
        "operations.submit",
        request("component", &component, "switch.set", json!({"on":false})),
    )
    .await;
    let queued = rpc(
        &mut ws,
        "queued",
        "operations.submit",
        request("component", &component, "switch.toggle", json!({})),
    )
    .await;
    let cancelled=rpc(&mut ws,"cancel","operations.cancel",json!({"operation_id":queued["result"]["operation_id"],"request_id":Uuid::new_v4(),"admit_before":(Utc::now()+Duration::seconds(30)).to_rfc3339()})).await;
    assert!(cancelled["result"]["operation_id"].is_string());
    assert_eq!(
        w.get(&format!(
            "/api/v1/operations/{}",
            queued["result"]["operation_id"].as_str().unwrap()
        ))
        .await["status"],
        "cancelled"
    );
    loop {
        let m = next(&mut ws).await;
        if m["method"] != "stream.change" {
            continue;
        }
        assert_ne!(m["params"]["subscription_id"], switch_sid);
        let c = &m["params"]["change"];
        if c["data"]["operation_id"] == active["result"]["operation_id"]
            && c["data"]["status"] == "succeeded"
        {
            break;
        }
    }
    ws.close(None).await.unwrap();
}

#[tokio::test]
async fn websocket_snapshot_then_change_and_gap() {
    let w = World::start(false).await;
    let (_, component) = w.component().await;
    let mut handshake = format!("{}/api/v1/ws", w.url.replace("http:", "ws:"))
        .into_client_request()
        .unwrap();
    handshake.headers_mut().insert(
        "Authorization",
        format!("Bearer {}", w.token).parse().unwrap(),
    );
    handshake
        .headers_mut()
        .insert("Sec-WebSocket-Protocol", "zeesm.v1".parse().unwrap());
    let (mut ws, _) = connect_async(handshake).await.unwrap();
    ws.send(Message::Text(json!({"jsonrpc":"2.0","id":"1","method":"stream.subscribe","params":{"after":{"epoch":Uuid::new_v4(),"seq":"0"}}}).to_string().into())).await.unwrap();
    let mut methods = Vec::new();
    while methods.len() < 4 {
        let message = tokio::time::timeout(Wait::from_secs(5), ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        if let Message::Text(t) = message {
            let v: Value = serde_json::from_str(&t).unwrap();
            if let Some(m) = v["method"].as_str() {
                methods.push(m.to_string());
            }
        }
    }
    assert_eq!(
        methods,
        vec![
            "stream.gap",
            "stream.snapshot.begin",
            "stream.snapshot.page",
            "stream.snapshot.end"
        ]
    );
    let req = request("component", &component, "switch.set", json!({"on":true}));
    assert_eq!(w.submit(&req).await.status(), 202);
    let mut observed = false;
    for _ in 0..20 {
        let message = tokio::time::timeout(Wait::from_secs(3), ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        if let Message::Text(t) = message {
            let v: Value = serde_json::from_str(&t).unwrap();
            if v["params"]["change"]["kind"] == "state" {
                observed = true;
                break;
            }
        }
    }
    assert!(observed);
    ws.close(None).await.unwrap();
}

#[tokio::test]
async fn queued_cancellation_and_deadline_prevent_radio_side_effects() {
    let w = World::start_options(false, 250).await;
    let (_, component) = w.component().await;
    let first: Value = w
        .submit(&request(
            "component",
            &component,
            "switch.set",
            json!({"on":true}),
        ))
        .await
        .json()
        .await
        .unwrap();
    let second: Value = w
        .submit(&request(
            "component",
            &component,
            "switch.toggle",
            json!({}),
        ))
        .await
        .json()
        .await
        .unwrap();
    let cancel = json!({"request_id":Uuid::new_v4(),"admit_before":(Utc::now()+Duration::seconds(30)).to_rfc3339()});
    let endpoint = format!(
        "{}/api/v1/operations/{}/cancel",
        w.url,
        second["operation_id"].as_str().unwrap()
    );
    let response = w
        .client
        .post(&endpoint)
        .bearer_auth(&w.token)
        .json(&cancel)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 202);
    let accepted: Value = response.json().await.unwrap();
    assert_eq!(
        w.complete(accepted["operation_id"].as_str().unwrap()).await["result"]["cancelled"],
        true
    );
    let retry: Value = w
        .client
        .post(&endpoint)
        .bearer_auth(&w.token)
        .json(&cancel)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(retry["operation_id"], accepted["operation_id"]);
    let mut short = request("component", &component, "switch.toggle", json!({}));
    short["timeout_ms"] = json!(1);
    let expired: Value = w.submit(&short).await.json().await.unwrap();
    assert_eq!(
        w.complete(first["operation_id"].as_str().unwrap()).await["status"],
        "succeeded"
    );
    assert_eq!(
        w.complete(second["operation_id"].as_str().unwrap()).await["status"],
        "cancelled"
    );
    assert_eq!(
        w.complete(expired["operation_id"].as_str().unwrap()).await["status"],
        "expired"
    );
    let scan: Value = w
        .submit(&request("network", NETWORK, "diagnostics.scan", json!({})))
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(
        w.complete(scan["operation_id"].as_str().unwrap()).await["result"]["actuations"],
        1
    );
}
#[tokio::test]
async fn browser_session_requires_csrf_and_is_revoked_on_logout() {
    let w = World::start(false).await;
    let response = w
        .client
        .post(format!("{}/api/v1/session", w.url))
        .bearer_auth(&w.token)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let cookie = response.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .to_string();
    assert!(cookie.contains("HttpOnly; Secure; SameSite=Strict"));
    let session: Value = response.json().await.unwrap();
    let cookie = cookie.split(';').next().unwrap();
    assert_eq!(
        w.client
            .get(format!("{}/api/v1/info", w.url))
            .header("Cookie", cookie)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    let url = format!("{}/api/v1/session", w.url);
    assert_eq!(
        w.client
            .delete(&url)
            .header("Cookie", cookie)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(
        w.client
            .delete(&url)
            .header("Cookie", cookie)
            .header("X-CSRF-Token", session["csrf_token"].as_str().unwrap())
            .send()
            .await
            .unwrap()
            .status(),
        204
    );
    assert_eq!(
        w.client
            .get(format!("{}/api/v1/info", w.url))
            .header("Cookie", cookie)
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
}

#[tokio::test]
async fn compiled_catalog_drives_report_interpretation_without_identity_change() {
    let mut w = World::start(false).await;
    let identities = w.component().await;
    let source = w.dir.path().join("profiles");
    std::fs::create_dir(&source).unwrap();
    std::fs::write(
        source.join("switch.toml"),
        include_str!("../profiles/standard-on-off.toml"),
    )
    .unwrap();
    std::fs::write(
        source.join("temperature.toml"),
        include_str!("../profiles/standard-temperature.toml").replacen(
            "[[setup]]",
            "numerator=2\ndenominator=1\n[[setup]]",
            1,
        ),
    )
    .unwrap();
    let catalog = w.dir.path().join("catalog.cbor");
    let status = Command::new(env!("CARGO_BIN_EXE_zeesm"))
        .args(["catalog-compile", "--source"])
        .arg(&source)
        .arg("--output")
        .arg(&catalog)
        .stdout(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
    let config = std::fs::read_to_string(&w.config).unwrap();
    std::fs::write(
        &w.config,
        format!(
            "development_catalog={:?}\n{config}",
            catalog.to_string_lossy()
        ),
    )
    .unwrap();
    w.restart().await;
    assert_eq!(w.component().await, identities);
    let resources = w.get("/api/v1/resources").await;
    let sensor = resources["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["profile_id"] == "standard.temperature")
        .unwrap();
    let state = w
        .get(&format!(
            "/api/v1/resources/{}/state",
            sensor["id"].as_str().unwrap()
        ))
        .await;
    assert_eq!(state["items"][0]["observation"]["value"], 43.0);
    let profiles = w.get("/api/v1/profiles").await;
    assert!(
        profiles["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|p| p["trust"] == "unsigned-development")
    );
}

#[tokio::test]
async fn compiled_endpoint_fingerprints_and_firmware_choose_profiles_without_guessing() {
    use zeesm::profiles::{Catalog, Profile};
    let mut w = World::start(false).await;
    let (resource, component) = w.component().await;
    let base = Profile::parse(include_str!("../profiles/standard-on-off.toml")).unwrap();
    let mut broad = serde_json::to_value(base).unwrap();
    broad["id"] = json!("test.model_switch");
    broad["matches"][0]["manufacturer"] = json!("zeesm emulator");
    broad["matches"][0]["model"] = json!("Emulated switch");
    let mut full = broad.clone();
    full["id"] = json!("test.fingerprint_switch");
    full["matches"][0]["firmware_range"] =
        json!({"parser":"dotted_u32","minimum":[1,2],"maximum":[1,2,9]});
    full["matches"][0]["endpoints"] = json!([{"id":1,"profile_id":260,"device_id":256,"device_version":0,"input_clusters":[6,5,4,0],"output_clusters":[25]}]);
    let source = w.dir.path().join("fingerprints");
    std::fs::create_dir(&source).unwrap();
    let broad: Profile = serde_json::from_value(broad).unwrap();
    let catalog = w.dir.path().join("fingerprints.cbor");
    let original = std::fs::read_to_string(&w.config).unwrap();
    std::fs::write(
        &w.config,
        format!(
            "development_catalog={:?}\n{original}",
            catalog.to_string_lossy()
        ),
    )
    .unwrap();
    for (index, expected) in ["test.fingerprint_switch", "test.model_switch", "unresolved"]
        .iter()
        .enumerate()
    {
        let mut exact = full.clone();
        if index == 1 {
            exact["matches"][0]["firmware_range"]["minimum"] = json!([1, 10]);
            exact["matches"][0]["firmware_range"]["maximum"] = json!([1, 12]);
        }
        let exact: Profile = serde_json::from_value(exact).unwrap();
        std::fs::write(source.join("broad.toml"), toml::to_string(&broad).unwrap()).unwrap();
        std::fs::write(source.join("exact.toml"), toml::to_string(&exact).unwrap()).unwrap();
        if index == 2 {
            let mut duplicate = exact;
            duplicate.id = "test.ambiguous_switch".into();
            std::fs::write(
                source.join("duplicate.toml"),
                toml::to_string(&duplicate).unwrap(),
            )
            .unwrap();
        }
        assert!(
            Command::new(env!("CARGO_BIN_EXE_zeesm"))
                .args(["catalog-compile", "--source"])
                .arg(&source)
                .arg("--output")
                .arg(&catalog)
                .stdout(Stdio::null())
                .status()
                .unwrap()
                .success()
        );
        w.restart().await;
        let r = w.get(&format!("/api/v1/resources/{resource}")).await;
        assert_eq!(r["profile_id"], *expected, "{r}");
        if index < 2 {
            assert_eq!(r["components"][0]["id"], component);
        } else {
            assert!(r["components"].as_array().unwrap().is_empty());
        }
    }
    let bad = full.clone();
    let mut bad: Profile = serde_json::from_value(bad).unwrap();
    bad.matches[0].endpoints[0].input_clusters.push(6);
    assert!(Catalog::new(vec![bad]).is_err());
}

#[tokio::test]
async fn device_interview_diagnostics_preserve_descriptors_and_enforce_scope() {
    let mut w = World::start_shape(false, 0, 2, 0, true).await;
    let resources = w.get("/api/v1/resources").await;
    let resources = resources["items"].as_array().unwrap();
    let relay = resources
        .iter()
        .find(|r| r["components"].as_array().unwrap().len() == 3)
        .unwrap();
    let id = relay["id"].as_str().unwrap();
    let other = resources.iter().find(|r| r["id"] != id).unwrap()["id"]
        .as_str()
        .unwrap();
    let data = w.get(&format!("/api/v1/resources/{id}/interview")).await;
    assert_eq!(data["descriptor"]["firmware"], "1.2.3");
    assert_eq!(data["endpoints"][0]["profile_id"], 260);
    assert_eq!(data["endpoints"][0]["device_id"], 256);
    assert_eq!(data["endpoints"][0]["output_clusters"], json!([25]));
    assert_eq!(data["endpoints"][1]["id"], 2);
    let read = w.grant("interview-reader", &["read"], &[id]).await;
    assert_eq!(
        w.client
            .get(format!("{}/api/v1/resources/{id}/interview", w.url))
            .bearer_auth(read)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    let scoped = w
        .grant("interview-diagnostics", &["read", "diagnostics"], &[other])
        .await;
    assert_eq!(
        w.client
            .get(format!("{}/api/v1/resources/{id}/interview", w.url))
            .bearer_auth(&scoped)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(
        w.client
            .get(format!("{}/api/v1/resources/{other}/interview", w.url))
            .bearer_auth(&scoped)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    w.restart().await;
    assert_eq!(
        w.get(&format!("/api/v1/resources/{id}/interview")).await,
        data
    );
}

#[cfg(feature = "mcp")]
mod mcp_tests {
    use super::*;
    include!("support/mcp_configuration.rs");
    include!("support/mcp_bounds.rs");
    include!("support/mcp_color.rs");
    include!("support/mcp_numbers.rs");
    include!("support/mcp_touchlink.rs");
    #[cfg(unix)]
    include!("support/mcp_unix.rs");
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    pub(crate) struct Mcp {
        child: tokio::process::Child,
        input: tokio::process::ChildStdin,
        output: BufReader<tokio::process::ChildStdout>,
        version: String,
    }
    impl Mcp {
        pub(crate) async fn start(w: &World, control: bool, version: &str) -> Self {
            Self::start_transport(w, control, version, None).await
        }
        /// A controlling client authenticated with another credential's token file.
        pub(crate) async fn start_token(w: &World, token: &std::path::Path, version: &str) -> Self {
            Self::spawn(w, true, version, None, token).await
        }
        async fn start_transport(
            w: &World,
            control: bool,
            version: &str,
            socket: Option<&std::path::Path>,
        ) -> Self {
            Self::spawn(w, control, version, socket, &w.dir.path().join("token")).await
        }
        async fn spawn(
            w: &World,
            control: bool,
            version: &str,
            socket: Option<&std::path::Path>,
            token: &std::path::Path,
        ) -> Self {
            let mut c = tokio::process::Command::new(env!("CARGO_BIN_EXE_zeesm"));
            c.args(["mcp", "--stdio"]);
            if let Some(socket) = socket {
                c.arg("--unix-socket").arg(socket);
            } else {
                c.args(["--api", &w.url, "--token-file"]).arg(token);
            }
            c.stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::inherit())
                .kill_on_drop(true);
            if control {
                c.arg("--allow-control");
            }
            let mut child = c.spawn().unwrap();
            let input = child.stdin.take().unwrap();
            let output = BufReader::new(child.stdout.take().unwrap());
            let mut client = Self {
                child,
                input,
                output,
                version: version.into(),
            };
            if version == "2026-07-28" {
                let discovery = client
                    .rpc(json!({"jsonrpc":"2.0","id":1,"method":"server/discover","params":{}}))
                    .await;
                assert!(
                    discovery["result"]["supportedVersions"]
                        .as_array()
                        .unwrap()
                        .contains(&json!(version))
                );
                return client;
            }
            let initialized=client.rpc(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":version,"capabilities":{},"clientInfo":{"name":"zeesm-e2e","version":"1"}}})).await;
            assert_eq!(initialized["result"]["protocolVersion"], version);
            client
                .send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
                .await;
            client
        }
        async fn send(&mut self, v: Value) {
            self.input
                .write_all(format!("{v}\n").as_bytes())
                .await
                .unwrap();
            self.input.flush().await.unwrap();
        }
        pub(crate) async fn rpc(&mut self, mut v: Value) -> Value {
            if self.version == "2026-07-28" {
                v["params"]["_meta"] = json!({"io.modelcontextprotocol/protocolVersion":self.version,"io.modelcontextprotocol/clientInfo":{"name":"zeesm-e2e","version":"1"},"io.modelcontextprotocol/clientCapabilities":{}});
            }
            let id = v["id"].clone();
            self.send(v).await;
            loop {
                let mut line = String::new();
                let n = tokio::time::timeout(Wait::from_secs(5), self.output.read_line(&mut line))
                    .await
                    .unwrap()
                    .unwrap();
                assert!(n > 0, "MCP closed unexpectedly");
                let response: Value = serde_json::from_str(&line).unwrap();
                if response["id"] == id {
                    return response;
                }
            }
        }
    }
    impl Drop for Mcp {
        fn drop(&mut self) {
            let _ = self.child.start_kill();
        }
    }
    #[tokio::test]
    async fn official_mcp_stdio_discovers_devices_and_enforces_read_only() {
        let w = World::start(false).await;
        let mut mcp = Mcp::start(&w, false, "2026-07-28").await;
        let list = mcp
            .rpc(json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}))
            .await;
        assert_eq!(list["result"]["tools"].as_array().unwrap().len(), 14);
        // Nothing is scheduled on a fresh gateway; the listing is read-only.
        let schedules=mcp.rpc(json!({"jsonrpc":"2.0","id":32,"method":"tools/call","params":{"name":"firmware_schedules","arguments":{}}})).await;
        assert_eq!(
            schedules["result"]["structuredContent"],
            json!({"items":[],"next_cursor":null}),
            "{schedules}"
        );
        let runtime=mcp.rpc(json!({"jsonrpc":"2.0","id":30,"method":"tools/call","params":{"name":"runtime_summary","arguments":{}}})).await;
        assert_eq!(
            runtime["result"]["structuredContent"]["app"]["name"], "zeesm",
            "{runtime}"
        );
        // The default fixture has no battery-powered device.
        let batteries=mcp.rpc(json!({"jsonrpc":"2.0","id":31,"method":"tools/call","params":{"name":"battery_planner","arguments":{"network_id":NETWORK}}})).await;
        assert_eq!(
            batteries["result"]["structuredContent"]["items"],
            json!([]),
            "{batteries}"
        );
        let devices=mcp.rpc(json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"list_devices","arguments":{}}})).await;
        assert_eq!(
            devices["result"]["structuredContent"]["items"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        let (_, component) = w.component().await;
        let actions=mcp.rpc(json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"available_actions","arguments":{"target_kind":"component","target_id":component}}})).await;
        let available = actions["result"]["structuredContent"]["items"]
            .as_array()
            .unwrap();
        assert_eq!(available.len(), 2);
        assert!(available.iter().any(|v| v["action"] == "device.read"));
        assert!(available.iter().any(|v| v["action"] == "reporting.read"));
        let denied=mcp.rpc(json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"execute","arguments":{"request":request("component",&component,"switch.toggle",json!({}))}}})).await;
        assert_eq!(denied["result"]["isError"], true);
    }
    #[tokio::test]
    async fn mcp_control_uses_the_same_durable_operation_contract() {
        let w = World::start(false).await;
        let mut mcp = Mcp::start(&w, true, "2025-11-25").await;
        let (_, component) = w.component().await;
        let req = request("component", &component, "switch.set", json!({"on":true}));
        let accepted=mcp.rpc(json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"execute","arguments":{"request":req}}})).await;
        let id = accepted["result"]["structuredContent"]["operation_id"]
            .as_str()
            .unwrap();
        assert_eq!(w.complete(id).await["status"], "succeeded");
        let retry: Value = w.submit(&req).await.json().await.unwrap();
        assert_eq!(retry["operation_id"], id);
    }
    #[tokio::test]
    async fn mcp_runs_a_dangerous_action_on_the_network_manage_scope() {
        let mut w = World::start(false).await;
        let (resource, _) = w.component().await;
        w.grant("operator", &["read", "network.manage"], &[&resource])
            .await;
        w.grant("viewer", &["read", "control"], &[&resource]).await;
        let token = |name: &str| w.dir.path().join(format!("{name}.token"));
        let mut operator = Mcp::start_token(&w, &token("operator"), "2026-07-28").await;
        let actions=operator.rpc(json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"available_actions","arguments":{"target_kind":"resource","target_id":resource}}})).await;
        let forget = actions["result"]["structuredContent"]["items"]
            .as_array()
            .unwrap_or_else(|| panic!("{actions}"))
            .iter()
            .find(|item| item["action"] == "device.forget")
            .unwrap_or_else(|| panic!("{actions}"))
            .clone();
        assert_eq!(forget["dangerous"], true, "{forget}");
        assert_eq!(forget["available"], true, "{forget}");
        let mut req = request(
            "resource",
            &resource,
            "device.forget",
            json!({"detach":true}),
        );
        req["expected_revision"] =
            w.get(&format!("/api/v1/resources/{resource}")).await["revision"].clone();
        let mut viewer = Mcp::start_token(&w, &token("viewer"), "2025-11-25").await;
        let denied=viewer.rpc(json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"execute","arguments":{"request":req}}})).await;
        assert_eq!(denied["result"]["isError"], true, "{denied}");
        let removed=operator.rpc(json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"prepare_management","arguments":{"request":req}}})).await;
        assert!(
            removed.get("error").is_some() || removed["result"]["isError"] == true,
            "{removed}"
        );
        let resources = w.get("/api/v1/resources").await;
        assert!(
            resources["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["id"] == resource)
        );
        let executed=operator.rpc(json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"execute","arguments":{"request":req}}})).await;
        let id = executed["result"]["structuredContent"]["operation_id"]
            .as_str()
            .unwrap_or_else(|| panic!("{executed}"));
        let done = w.complete(id).await;
        assert_eq!(done["status"], "succeeded", "{done}");
        let resources = w.get("/api/v1/resources").await;
        assert!(
            !resources["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["id"] == resource)
        );
    }
}

#[cfg(feature = "mqtt")]
mod mqtt_tests {
    use super::*;
    use rumqttc::{AsyncClient, Event, Incoming, MqttOptions, QoS};
    struct BrokerClient {
        client: AsyncClient,
        rx: tokio::sync::mpsc::Receiver<rumqttc::Publish>,
        task: tokio::task::JoinHandle<()>,
    }
    impl Drop for BrokerClient {
        fn drop(&mut self) {
            self.task.abort();
        }
    }
    impl BrokerClient {
        async fn connect(port: u16) -> Self {
            Self::connect_with_limit(port, 256 * 1024).await
        }
        async fn connect_with_limit(port: u16, packet_bytes: usize) -> Self {
            let mut options =
                MqttOptions::new(format!("zeesm-test-{}", Uuid::new_v4()), "127.0.0.1", port);
            options.set_keep_alive(Wait::from_secs(10));
            options.set_max_packet_size(packet_bytes, 256 * 1024);
            let (client, mut events) = AsyncClient::new(options, 64);
            let (tx, rx) = tokio::sync::mpsc::channel(256);
            let task = tokio::spawn(async move {
                loop {
                    match events.poll().await {
                        Ok(Event::Incoming(Incoming::Publish(p))) => {
                            if tx.send(p).await.is_err() {
                                break;
                            }
                        }
                        Ok(_) => {}
                        Err(_) => tokio::time::sleep(Wait::from_millis(50)).await,
                    }
                }
            });
            client.subscribe("#", QoS::AtLeastOnce).await.unwrap();
            tokio::time::sleep(Wait::from_millis(100)).await;
            Self { client, rx, task }
        }
        async fn publish(&self, topic: &str, value: Value, retain: bool) {
            self.client
                .publish(topic, QoS::AtLeastOnce, retain, value.to_string())
                .await
                .unwrap();
        }
        async fn wait(&mut self, topic: &str, field: &str, value: Value) -> Value {
            self.wait_within(topic, field, value, 8).await
        }
        async fn wait_within(
            &mut self,
            topic: &str,
            field: &str,
            value: Value,
            seconds: u64,
        ) -> Value {
            tokio::time::timeout(Wait::from_secs(seconds), async {
                loop {
                    let p = self.rx.recv().await.unwrap();
                    if p.topic == topic {
                        let Ok(body) = serde_json::from_slice::<Value>(&p.payload) else {
                            continue;
                        };
                        if body[field] == value {
                            return body;
                        }
                    }
                }
            })
            .await
            .unwrap_or_else(|_| panic!("MQTT message missing: topic={topic}, {field}={value}"))
        }
    }

    include!("support/mqtt_discovery.rs");
    include!("support/mqtt_configuration.rs");
    include!("support/mqtt_cleanup.rs");
    include!("support/mqtt_transport.rs");
    include!("support/mqtt_color.rs");
    include!("support/connector_settings.rs");
    include!("support/mqtt_multiple_networks.rs");
    include!("support/mqtt_management.rs");
    include!("support/mqtt_groups.rs");
    include!("support/mqtt_json_input.rs");
    include!("support/mqtt_snapshot_budget.rs");
    include!("support/mqtt_button_events.rs");
    include!("support/mqtt_network_removal.rs");
    include!("support/mqtt_saved_network.rs");
    include!("support/mqtt_entities.rs");
    include!("support/mqtt_outage.rs");

    #[tokio::test]
    async fn mqtt_standard_sensors_discovery_brightness_and_endpoint_commands_are_consistent() {
        let port = port();
        let _broker = Process(
            Command::new("mosquitto")
                .args(["-p", &port.to_string()])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
        let mut client = BrokerClient::connect(port).await;
        let files = tempfile::tempdir().unwrap();
        let attributes = files.path().join("attributes.json");
        let mut w = World::start_extra(
            false,
            0,
            2,
            0,
            true,
            &[
                "--standard-capabilities",
                "--attribute-file",
                attributes.to_str().unwrap(),
            ],
        )
        .await;
        let config = std::fs::read_to_string(&w.config).unwrap();
        std::fs::write(
            &w.config,
            format!(
                "{config}\n[mqtt]\nenabled=true\ndiscovery=true\nbroker=\"127.0.0.1:{port}\"\n"
            ),
        )
        .unwrap();
        w.restart().await;
        let base = format!("zeesm/{NETWORK}");
        let device = format!("{base}/0x00124b0000000001");
        // The emulator's backend reports last-hop LQI, so its devices expose `linkquality`.
        let inventory = format!("{base}/bridge/devices");
        let (entry, linkquality) = tokio::time::timeout(Wait::from_secs(8), async {
            loop {
                let p = client.rx.recv().await.unwrap();
                if p.topic != inventory {
                    continue;
                }
                let devices: Value = serde_json::from_slice(&p.payload).unwrap();
                let entry = devices
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|d| d["ieee_address"] == "0x00124b0000000001");
                if let Some((entry, expose)) = entry.and_then(|d| {
                    d["definition"]["exposes"]
                        .as_array()
                        .and_then(|e| e.iter().find(|e| e["property"] == "linkquality"))
                        .map(|expose| (d.clone(), expose.clone()))
                }) {
                    break (entry, expose);
                }
            }
        })
        .await
        .expect("bridge/devices lacks the linkquality expose");
        // An interviewed device reports a completed interview, as Zigbee2MQTT does.
        assert_eq!(entry["interview_completed"], true, "{entry}");
        assert_eq!(entry["interview_state"], "SUCCESSFUL", "{entry}");
        assert_eq!(linkquality["type"], "numeric");
        assert_eq!(linkquality["access"], 1);
        assert_eq!(linkquality["unit"], "lqi");
        assert_eq!(linkquality["value_min"], 0);
        assert_eq!(linkquality["value_max"], 255);
        let state = client.wait(&device, "humidity", json!(45.5)).await;
        // Values the coordinator held at attach are not frames: the LQI is still unknown,
        // so the field is absent rather than null.
        assert!(state.get("linkquality").is_none(), "{state}");
        assert_eq!(state["battery"], 55.0);
        assert_eq!(state["illuminance"], 100.0);
        assert_eq!(state["occupancy"], true);
        assert_eq!(state["brightness"], 127);
        assert_eq!(state["state_1"], "OFF");
        assert_eq!(state["state_2"], "OFF");
        assert!(state.get("state").is_none());
        let data = w.get("/api/v1/resources").await;
        let resource = data["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["external_ids"]["ieee"] == "0x00124b0000000001")
            .unwrap();
        let component = |key: &str| {
            resource["components"]
                .as_array()
                .unwrap()
                .iter()
                .find(|c| c["key"] == key)
                .unwrap()["id"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        for (key, domain, class, state_class) in [
            ("humidity", "sensor", "humidity", json!("measurement")),
            ("occupancy", "binary_sensor", "occupancy", Value::Null),
        ] {
            let topic = format!("homeassistant/{domain}/zeesm_{}/config", component(key));
            client
                .client
                .subscribe(&topic, QoS::AtLeastOnce)
                .await
                .unwrap();
            let config = client.wait(&topic, "state_topic", json!(device)).await;
            assert_eq!(config["availability_mode"], "all");
            assert_eq!(config["availability"].as_array().unwrap().len(), 2);
            assert_eq!(config["device_class"], class);
            assert_eq!(config["state_class"], state_class);
            assert_eq!(
                config["device"]["via_device"],
                format!("zeesm_bridge_{NETWORK}")
            );
            assert_eq!(config["origin"]["name"], "zeesm");
        }
        // The first endpoint's switch and level are one light. Its keys carry the endpoint
        // (`state_1`), so it has an endpoint state and command topic of its own.
        let topic = format!(
            "homeassistant/light/zeesm_{}_light/config",
            component("output")
        );
        client
            .client
            .subscribe(&topic, QoS::AtLeastOnce)
            .await
            .unwrap();
        let light = client
            .wait(&topic, "state_topic", json!(format!("{device}/1")))
            .await;
        assert_eq!(light["command_topic"], format!("{device}/1/set"));
        assert_eq!(light["schema"], "json");
        assert_eq!(light["brightness"], true);
        assert_eq!(light["brightness_scale"], 254);
        assert_eq!(light["supported_color_modes"], json!(["brightness"]));
        assert_eq!(light["name"], Value::Null);
        assert_eq!(light["availability_mode"], "all");
        client
            .publish(&format!("{device}/set"), json!({"brightness":180.0}), false)
            .await;
        let changed = client.wait(&device, "brightness", json!(180)).await;
        assert_eq!(changed["state_1"], "OFF");
        assert_eq!(changed["state_2"], "OFF");
        client
            .publish(&format!("{device}/set"), json!({"state_2":"ON"}), false)
            .await;
        let changed = client.wait(&device, "state_2", json!("ON")).await;
        assert_eq!(changed["state_1"], "OFF");
        client
            .publish(&format!("{device}/set"), json!({"state":"ON"}), false)
            .await;
        client
            .publish(&format!("{device}/set"), json!({"brightness":255}), false)
            .await;
        client
            .publish(&format!("{device}/set"), json!({"brightness":180.5}), false)
            .await;
        tokio::time::sleep(Wait::from_millis(100)).await;
        assert_eq!(
            execute(&w, "network", NETWORK, "diagnostics.scan", json!({})).await["result"]["actuations"],
            2
        );
        // A report from the device carries the emulator's last-hop LQI (200 for the first
        // device) into the state payload that report publishes anyway.
        std::fs::write(
            &attributes,
            r#"[{"endpoint":1,"cluster":6,"attribute":0,"value":true}]"#,
        )
        .unwrap();
        let heard = client.wait(&device, "linkquality", json!(200)).await;
        assert_eq!(heard["state_1"], "ON", "{heard}");
        // Home Assistant's JSON light commands its endpoint topic with one-endpoint keys.
        client
            .publish(
                &format!("{device}/1/set"),
                json!({"state":"ON","brightness":90}),
                false,
            )
            .await;
        let own = client
            .wait(&format!("{device}/1"), "brightness", json!(90))
            .await;
        assert_eq!(own, json!({"state":"ON","brightness":90}));
        assert_eq!(
            client.wait(&device, "brightness", json!(90)).await["state_1"],
            "ON"
        );
        assert_eq!(
            execute(&w, "network", NETWORK, "diagnostics.scan", json!({})).await["result"]["actuations"],
            3
        );
        // The level of a light endpoint has no number entity; the light is retained.
        let level = format!("homeassistant/number/zeesm_{}/config", component("level"));
        let mut fresh = BrokerClient::connect(port).await;
        let until = tokio::time::Instant::now() + Wait::from_millis(500);
        let mut retained_light = false;
        while let Ok(Some(p)) = tokio::time::timeout_at(until, fresh.rx.recv()).await {
            assert_ne!(
                p.topic, level,
                "a light endpoint's level became a number entity"
            );
            retained_light |= p.topic == topic && p.retain;
        }
        assert!(
            retained_light,
            "the light's discovery record is not retained"
        );
    }
    #[tokio::test]
    async fn mqtt_invalid_sensor_values_remain_null_instead_of_zero() {
        let port = port();
        let _broker = Process(
            Command::new("mosquitto")
                .args(["-p", &port.to_string()])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
        let mut client = BrokerClient::connect(port).await;
        let mut w = World::start_extra(
            false,
            0,
            2,
            0,
            false,
            &["--standard-capabilities", "--invalid-standard-values"],
        )
        .await;
        let config = std::fs::read_to_string(&w.config).unwrap();
        std::fs::write(
            &w.config,
            format!("{config}\n[mqtt]\nenabled=true\nbroker=\"127.0.0.1:{port}\"\n"),
        )
        .unwrap();
        w.restart().await;
        let state = client
            .wait(
                &format!("zeesm/{NETWORK}/0x00124b0000000001"),
                "occupancy",
                json!(true),
            )
            .await;
        for field in [
            "temperature",
            "humidity",
            "brightness",
            "battery",
            "illuminance",
        ] {
            assert!(state.get(field).is_some_and(Value::is_null), "{state}");
        }
    }
    #[tokio::test]
    async fn mqtt_updates_only_the_changed_device_in_a_full_inventory() {
        let port = port();
        let _broker = Process(
            Command::new("mosquitto")
                .args(["-p", &port.to_string()])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
        let mut client = BrokerClient::connect(port).await;
        let mut w = World::start_fixture(false, 0, 250).await;
        let config = std::fs::read_to_string(&w.config).unwrap();
        std::fs::write(
            &w.config,
            format!("{config}\n[mqtt]\nenabled=true\nbroker=\"127.0.0.1:{port}\"\n"),
        )
        .unwrap();
        w.restart().await;
        let base = format!("zeesm/{NETWORK}");
        client
            .wait(&format!("{base}/bridge/state"), "state", json!("online"))
            .await;
        while tokio::time::timeout(Wait::from_millis(300), client.rx.recv())
            .await
            .is_ok()
        {}
        let device = format!("{base}/0x00124b0000000001");
        client
            .publish(
                &format!("{device}/set"),
                json!({"state":"ON","unexpected":true}),
                false,
            )
            .await;
        tokio::time::sleep(Wait::from_millis(100)).await;
        assert_eq!(
            execute(&w, "network", NETWORK, "diagnostics.scan", json!({})).await["result"]["actuations"],
            0
        );
        client
            .publish(&format!("{device}/set"), json!({"state":"ON"}), false)
            .await;
        let mut changed = false;
        let mut unexpected = vec![];
        tokio::time::timeout(Wait::from_secs(5), async {
            while !changed {
                let message = client.rx.recv().await.unwrap();
                if message.topic.starts_with(&format!("{base}/0x"))
                    && !message.topic[base.len() + 1..].contains('/')
                {
                    if message.topic == device {
                        let value: Value = serde_json::from_slice(&message.payload).unwrap();
                        changed = value["state"] == "ON";
                    } else {
                        unexpected.push(message.topic);
                    }
                }
            }
        })
        .await
        .unwrap();
        while let Ok(Some(message)) =
            tokio::time::timeout(Wait::from_millis(200), client.rx.recv()).await
        {
            if message.topic.starts_with(&format!("{base}/0x"))
                && !message.topic[base.len() + 1..].contains('/')
                && message.topic != device
            {
                unexpected.push(message.topic);
            }
        }
        assert!(
            unexpected.is_empty(),
            "unrelated device states were republished: {unexpected:?}"
        );
    }
    #[tokio::test]
    async fn real_broker_control_discovery_retained_safety_and_transaction_replay() {
        let port = port();
        let _broker = Process(
            Command::new("mosquitto")
                .args(["-p", &port.to_string()])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("Mosquitto required; use Dockerfile.test"),
        );
        let mut client = BrokerClient::connect(port).await;
        let mut w = World::start(false).await;
        let base = format!("zeesm/{NETWORK}");
        client
            .publish(
                &format!("{base}/0x00124b0000000001/set"),
                json!({"state":"ON"}),
                true,
            )
            .await;
        tokio::time::sleep(Wait::from_millis(100)).await;
        let config = std::fs::read_to_string(&w.config).unwrap();
        std::fs::write(
            &w.config,
            format!(
                "{config}\n[mqtt]\nenabled=true\nbroker=\"127.0.0.1:{port}\"\ndiscovery=true\n"
            ),
        )
        .unwrap();
        w.restart().await;
        client
            .wait(&format!("{base}/bridge/state"), "state", json!("online"))
            .await;
        let (resource, component) = w.component().await;
        let discovery = client
            .wait(
                &format!("homeassistant/switch/zeesm_{component}/config"),
                "state_topic",
                json!(format!("{base}/0x00124b0000000001")),
            )
            .await;
        assert!(
            discovery["unique_id"]
                .as_str()
                .unwrap()
                .contains(&component)
        );
        let scan: Value = w
            .submit(&request("network", NETWORK, "diagnostics.scan", json!({})))
            .await
            .json()
            .await
            .unwrap();
        assert_eq!(
            w.complete(scan["operation_id"].as_str().unwrap()).await["result"]["actuations"],
            0
        );
        client
            .publish(
                &format!("{base}/0x00124b0000000001/set"),
                json!({"state":"ON"}),
                false,
            )
            .await;
        client
            .wait(&format!("{base}/0x00124b0000000001"), "state", json!("ON"))
            .await;
        assert_eq!(
            w.get(&format!("/api/v1/resources/{resource}/state")).await["items"][0]["observation"]
                ["value"],
            true
        );
        let topic = format!("{base}/bridge/request/permit_join");
        let response = format!("{base}/bridge/response/permit_join");
        let req = json!({"time":60.0,"transaction":"join-1"});
        client.publish(&topic, req.clone(), false).await;
        let first = client.wait(&response, "transaction", json!("join-1")).await;
        assert_eq!(first["status"], "ok");
        w.restart().await;
        client
            .wait(&format!("{base}/bridge/state"), "state", json!("online"))
            .await;
        client.publish(&topic, req, false).await;
        let retry = client.wait(&response, "transaction", json!("join-1")).await;
        assert_eq!(retry["data"], first["data"]);
        client
            .publish(&topic, json!({"time":120,"transaction":"join-1"}), false)
            .await;
        let conflict = client.wait(&response, "transaction", json!("join-1")).await;
        assert_eq!(conflict["status"], "error");
        w.daemon.take();
        client
            .wait(&format!("{base}/bridge/state"), "state", json!("offline"))
            .await;
    }
}

async fn assignment_catalog(w: &mut World, renamed: bool) -> std::path::PathBuf {
    use zeesm::profiles::{Catalog, Profile};
    let mut first = Profile::parse(include_str!("../profiles/standard-on-off.toml")).unwrap();
    first.id = "test.switch_a".into();
    first.matches[0].manufacturer = Some("zeesm emulator".into());
    first.matches[0].model = Some("Emulated switch".into());
    let mut second = first.clone();
    second.id = "test.switch_b".into();
    if renamed {
        second.components[0].key = "renamed".into();
        second.mappings[0].component = "renamed".into();
        for step in &mut second.setup {
            *step.component_mut() = "renamed".into();
        }
    }
    let catalog = w.dir.path().join("assignment.cbor");
    Catalog::new(vec![first, second])
        .unwrap()
        .save(&catalog)
        .unwrap();
    let original = std::fs::read_to_string(&w.config).unwrap();
    std::fs::write(
        &w.config,
        format!(
            "development_catalog={:?}\n{original}",
            catalog.to_string_lossy()
        ),
    )
    .unwrap();
    w.restart().await;
    catalog
}
#[tokio::test]
async fn profile_assignment_resolves_ambiguity_and_is_durable_idempotent_and_reversible() {
    let mut w = World::start(false).await;
    let (resource, component) = w.component().await;
    let catalog = assignment_catalog(&mut w, false).await;
    let interview = w
        .get(&format!("/api/v1/resources/{resource}/interview"))
        .await;
    assert_eq!(interview["profile_id"], "unresolved");
    assert_eq!(interview["candidates"].as_array().unwrap().len(), 2);
    let mut assign = request(
        "resource",
        &resource,
        "profile.assign",
        json!({"profile_id":"test.switch_a"}),
    );
    assign["expected_revision"] =
        w.get(&format!("/api/v1/resources/{resource}")).await["revision"].clone();
    let response = w.submit(&assign).await;
    assert_eq!(response.status(), 202, "{}", response.text().await.unwrap());
    let accepted: Value = response.json().await.unwrap();
    let operation = w.complete(accepted["operation_id"].as_str().unwrap()).await;
    assert_eq!(operation["status"], "succeeded");
    assert_eq!(operation["evidence"][0]["kind"], "durable_local_commit");
    let selected = w.get(&format!("/api/v1/resources/{resource}")).await;
    assert_eq!(selected["profile_id"], "test.switch_a");
    assert_eq!(selected["components"][0]["id"], component);
    assert_eq!(
        w.submit(&assign).await.json::<Value>().await.unwrap()["operation_id"],
        accepted["operation_id"]
    );
    let mut stale = assign.clone();
    stale["request_id"] = json!(Uuid::new_v4());
    assert_eq!(w.submit(&stale).await.status(), 409);
    assert_eq!(
        execute(
            &w,
            "component",
            &component,
            "switch.set",
            json!({"on":true})
        )
        .await["status"],
        "succeeded"
    );
    execute(
        &w,
        "resource",
        &resource,
        "profile.assign",
        json!({"profile_id":"test.switch_b"}),
    )
    .await;
    let state = w.get(&format!("/api/v1/resources/{resource}/state")).await;
    assert_eq!(state["items"][0]["observation"]["quality"], "unknown");
    assert!(state["items"][0]["observation"]["value"].is_null());
    assert_eq!(state["items"][0]["observation"]["stale"], true);
    w.restart().await;
    let interview = w
        .get(&format!("/api/v1/resources/{resource}/interview"))
        .await;
    assert_eq!(interview["assignment"], "test.switch_b");
    assert_eq!(interview["profile_id"], "test.switch_b");
    assert_eq!(
        execute(&w, "component", &component, "device.read", json!({})).await["status"],
        "succeeded"
    );
    assert_eq!(
        w.get(&format!("/api/v1/resources/{resource}/state")).await["items"][0]["observation"]["value"],
        true
    );
    zeesm::profiles::Catalog::new(vec![])
        .unwrap()
        .save(&catalog)
        .unwrap();
    w.restart().await;
    let missing = w
        .get(&format!("/api/v1/resources/{resource}/interview"))
        .await;
    assert_eq!(missing["assignment"], "test.switch_b");
    assert_eq!(missing["profile_id"], "unresolved");
    // Clearing persists even when the assigned profile is no longer installed.
    assert_eq!(
        execute(&w, "resource", &resource, "profile.clear", json!({})).await["status"],
        "succeeded"
    );
    w.restart().await;
    assert!(
        w.get(&format!("/api/v1/resources/{resource}/interview"))
            .await["assignment"]
            .is_null()
    );
}
#[tokio::test]
async fn profile_assignment_enforces_permissions_and_interview_compatibility() {
    let mut w = World::start(false).await;
    let (resource, _) = w.component().await;
    let resources = w.get("/api/v1/resources").await;
    let other = resources["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] != resource)
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut request = request(
        "resource",
        &resource,
        "profile.assign",
        json!({"profile_id":"standard.on_off"}),
    );
    assert_eq!(w.submit(&request).await.status(), 428);
    request["expected_revision"] =
        w.get(&format!("/api/v1/resources/{resource}")).await["revision"].clone();
    let read = w
        .grant("assignment-reader", &["read", "control"], &[&resource])
        .await;
    assert_eq!(
        w.client
            .post(format!("{}/api/v1/operations", w.url))
            .bearer_auth(read)
            .json(&request)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    let wrong = w
        .grant("assignment-wrong-resource", &["profiles.manage"], &[&other])
        .await;
    assert_eq!(
        w.client
            .post(format!("{}/api/v1/operations", w.url))
            .bearer_auth(wrong)
            .json(&request)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    let manager = w
        .grant("assignment-manager", &["profiles.manage"], &[&resource])
        .await;
    request["expected_revision"] =
        w.get(&format!("/api/v1/resources/{resource}")).await["revision"].clone();
    assert_eq!(
        w.client
            .post(format!("{}/api/v1/operations", w.url))
            .bearer_auth(manager)
            .json(&request)
            .send()
            .await
            .unwrap()
            .status(),
        202
    );
    let mut bad = request.clone();
    bad["expected_revision"] =
        w.get(&format!("/api/v1/resources/{resource}")).await["revision"].clone();
    bad["request_id"] = json!(Uuid::new_v4());
    bad["arguments"]["profile_id"] = json!("standard.temperature");
    assert_eq!(w.submit(&bad).await.status(), 422);
    bad["arguments"]["profile_id"] = json!("missing");
    assert_eq!(w.submit(&bad).await.status(), 422);
    bad["arguments"] = json!({"profile_id":"standard.on_off","force":true});
    assert_eq!(w.submit(&bad).await.status(), 422);
}
#[tokio::test]
async fn profile_assignment_protects_scene_dependencies_and_clears_ambiguous_match() {
    let mut w = World::start(false).await;
    let (resource, component) = w.component().await;
    assignment_catalog(&mut w, true).await;
    execute(
        &w,
        "resource",
        &resource,
        "profile.assign",
        json!({"profile_id":"test.switch_a"}),
    )
    .await;
    let scene=execute(&w,"network",NETWORK,"scene.store",json!({"name":"Protected","execution":"host","values":[{"component_id":component,"values":{"on":true}}]})).await;
    assert_eq!(scene["status"], "succeeded");
    let mut changed = request(
        "resource",
        &resource,
        "profile.assign",
        json!({"profile_id":"test.switch_b"}),
    );
    changed["expected_revision"] =
        w.get(&format!("/api/v1/resources/{resource}")).await["revision"].clone();
    let response = w.submit(&changed).await;
    assert_eq!(response.status(), 409);
    assert_eq!(
        response.json::<Value>().await.unwrap()["code"],
        "profile_dependency_conflict"
    );
    assert_eq!(
        w.get(&format!("/api/v1/resources/{resource}/interview"))
            .await["assignment"],
        "test.switch_a"
    );
    let scenes = w.get("/api/v1/scenes").await;
    let id = scenes["items"][0]["id"].as_str().unwrap();
    execute(&w, "scene", id, "scene.remove", json!({})).await;
    execute(&w, "resource", &resource, "profile.clear", json!({})).await;
    let interview = w
        .get(&format!("/api/v1/resources/{resource}/interview"))
        .await;
    assert!(interview["assignment"].is_null());
    assert_eq!(interview["profile_id"], "unresolved");
}

#[tokio::test]
async fn browser_session_resumes_without_credentials_and_retains_csrf_protection() {
    let w = World::start(false).await;
    let created = w
        .client
        .post(format!("{}/api/v1/session", w.url))
        .bearer_auth(&w.token)
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), 200);
    let cookie = created.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let body: Value = created.json().await.unwrap();
    let resumed = w
        .client
        .get(format!("{}/api/v1/session", w.url))
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(resumed.status(), 200);
    assert_eq!(resumed.headers()["cache-control"], "no-store");
    let resumed: Value = resumed.json().await.unwrap();
    assert_eq!(resumed["csrf_token"], body["csrf_token"]);
    assert_eq!(
        w.client
            .get(format!("{}/api/v1/session", w.url))
            .header("cookie", &cookie)
            .header("origin", "https://attacker.invalid")
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    let (_, component) = w.component().await;
    let command = request("component", &component, "switch.set", json!({"on":true}));
    assert_eq!(
        w.client
            .post(format!("{}/api/v1/operations", w.url))
            .header("cookie", &cookie)
            .json(&command)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(
        w.client
            .post(format!("{}/api/v1/operations", w.url))
            .header("cookie", &cookie)
            .header("x-csrf-token", resumed["csrf_token"].as_str().unwrap())
            .json(&command)
            .send()
            .await
            .unwrap()
            .status(),
        202
    );
    assert_eq!(
        w.client
            .delete(format!("{}/api/v1/session", w.url))
            .header("cookie", &cookie)
            .header("x-csrf-token", resumed["csrf_token"].as_str().unwrap())
            .send()
            .await
            .unwrap()
            .status(),
        204
    );
    assert_eq!(
        w.client
            .get(format!("{}/api/v1/session", w.url))
            .header("cookie", &cookie)
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
}

#[tokio::test]
async fn profile_assignment_waits_for_device_operations_and_reports_do_not_change_configuration_revision()
 {
    let w = World::start_options(false, 500).await;
    let (resource, component) = w.component().await;
    let before = w.get(&format!("/api/v1/resources/{resource}")).await["revision"].clone();
    let admitted: Value = w
        .submit(&request(
            "component",
            &component,
            "switch.set",
            json!({"on":true}),
        ))
        .await
        .json()
        .await
        .unwrap();
    let mut assignment = request(
        "resource",
        &resource,
        "profile.assign",
        json!({"profile_id":"standard.on_off"}),
    );
    assignment["expected_revision"] = before.clone();
    let rejected = w.submit(&assignment).await;
    assert_eq!(rejected.status(), 409);
    assert_eq!(
        rejected.json::<Value>().await.unwrap()["code"],
        "profile_operation_conflict"
    );
    assert_eq!(
        w.complete(admitted["operation_id"].as_str().unwrap()).await["status"],
        "succeeded"
    );
    assert_eq!(
        w.get(&format!("/api/v1/resources/{resource}")).await["revision"],
        before
    );
    assert_eq!(w.submit(&assignment).await.status(), 202);
}

#[tokio::test]
async fn action_discovery_shares_contracts_across_http_and_websocket_and_filters_scope() {
    let mut w = World::start(false).await;
    let (resource, component) = w.component().await;
    let path = format!("/api/v1/actions?target_kind=component&target_id={component}");
    let actions = w.get(&path).await;
    let items = actions["items"].as_array().unwrap();
    assert_eq!(items.len(), 5);
    let switch = items.iter().find(|d| d["action"] == "switch.set").unwrap();
    assert_eq!(switch["permission"], "control");
    assert_eq!(switch["available"], true);
    assert_eq!(switch["arguments"]["properties"]["on"]["type"], "boolean");
    let mut ws_request = format!("{}/api/v1/ws", w.url.replace("http:", "ws:"))
        .into_client_request()
        .unwrap();
    ws_request.headers_mut().insert(
        "Authorization",
        format!("Bearer {}", w.token).parse().unwrap(),
    );
    ws_request
        .headers_mut()
        .insert("Sec-WebSocket-Protocol", "zeesm.v1".parse().unwrap());
    let (mut ws, _) = connect_async(ws_request).await.unwrap();
    ws.send(Message::Text(json!({"jsonrpc":"2.0","id":"actions","method":"actions.list","params":{"target":{"kind":"component","id":component}}}).to_string().into())).await.unwrap();
    let value = loop {
        let reply = tokio::time::timeout(Wait::from_secs(3), ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        if let Message::Text(text) = reply {
            break serde_json::from_str::<Value>(&text).unwrap();
        }
    };
    assert_eq!(value["result"], actions);
    drop(ws);
    let read = w.grant("action-reader", &["read"], &[&resource]).await;
    let visible: Value = w
        .client
        .get(format!("{}{path}", w.url))
        .bearer_auth(&read)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(visible["items"].as_array().unwrap().len(), 2);
    assert!(
        visible["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["action"] == "device.read")
    );
    assert_eq!(
        w.client
            .get(format!(
                "{}/api/v1/actions?target_kind=network&target_id={NETWORK}",
                w.url
            ))
            .bearer_auth(&read)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(
        w.submit(&request(
            "component",
            &component,
            "switch.set",
            json!({"on":true,"unexpected":true})
        ))
        .await
        .status(),
        422
    );
    assert_eq!(
        w.submit(&request(
            "component",
            &component,
            "switch.set",
            json!({"on":"true"})
        ))
        .await
        .status(),
        422
    );
    assert_eq!(
        execute(
            &w,
            "component",
            &component,
            "switch.set",
            json!({"on":true})
        )
        .await["status"],
        "succeeded"
    );
}
#[tokio::test]
async fn executable_openapi_contract_has_stable_hash_and_authenticates_conditional_requests() {
    use sha2::{Digest, Sha256};
    let w = World::start(false).await;
    let response = w
        .client
        .get(format!("{}/api/v1/schema", w.url))
        .bearer_auth(&w.token)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let etag = response.headers()["etag"].to_str().unwrap().to_owned();
    assert_eq!(
        response.headers()["cache-control"],
        "private, max-age=0, must-revalidate"
    );
    let bytes = response.bytes().await.unwrap();
    assert_eq!(etag, format!("\"{}\"", hex::encode(Sha256::digest(&bytes))));
    let schema: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(schema["openapi"], "3.1.0");
    assert_eq!(schema["x-actions"].as_array().unwrap().len(), 124);
    // Power-on behavior is a device setting written like any other control.
    let power_on = schema["x-actions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["action"] == "switch.power_on.set")
        .expect("switch.power_on.set missing");
    assert_eq!(power_on["permission"], "control");
    assert_eq!(power_on["revision_required"], false);
    assert_eq!(
        power_on["arguments"]["properties"]["power_on_behavior"]["enum"],
        json!(["off", "on", "toggle", "previous"])
    );
    // Scheduled firmware updates are managed like installs.
    for action in ["device.ota.schedule", "device.ota.unschedule"] {
        let definition = schema["x-actions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["action"] == action)
            .unwrap_or_else(|| panic!("{action} missing"));
        assert_eq!(definition["permission"], "network.manage");
        assert_eq!(definition["revision_required"], true);
    }
    assert!(schema["paths"]["/api/v1/ota-schedules"]["get"].is_object());
    // The narrow HA exposure action MQTT device/options uses.
    let exposure = schema["x-actions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["action"] == "device.exposure")
        .unwrap();
    assert_eq!(exposure["permission"], "network.manage");
    assert!(schema["paths"]["/api/v1/actions"]["get"].is_object());
    assert!(schema["components"]["schemas"]["OperationRequest"]["oneOf"].is_array());
    let conditional = w
        .client
        .get(format!("{}/api/v1/schema", w.url))
        .bearer_auth(&w.token)
        .header("if-none-match", &etag)
        .send()
        .await
        .unwrap();
    assert_eq!(conditional.status(), 304);
    assert!(conditional.bytes().await.unwrap().is_empty());
    assert_eq!(
        w.client
            .get(format!("{}/api/v1/schema", w.url))
            .header("if-none-match", &etag)
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    // Persist the exact wire document for an independent schema validator.
    if let Ok(path) = std::env::var("ZEESM_SCHEMA_OUTPUT") {
        std::fs::write(path, &bytes).unwrap();
    }
}

#[tokio::test]
async fn standard_capability_profiles_decode_sensors_and_control_level_without_guessed_switch_effects()
 {
    let w = World::start_extra(false, 0, 2, 0, false, &["--standard-capabilities"]).await;
    let data = w.get("/api/v1/resources").await;
    let resource = data["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["profile_id"] == "standard.composite")
        .unwrap();
    let id = resource["id"].as_str().unwrap();
    let component = |key: &str| {
        resource["components"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["key"] == key)
            .unwrap()["id"]
            .as_str()
            .unwrap()
    };
    let state = w.get(&format!("/api/v1/resources/{id}/state")).await;
    for (property, value) in [
        ("humidity", json!(45.5)),
        ("battery", json!(55.0)),
        ("illuminance", json!(100.0)),
        ("occupancy", json!(true)),
        ("level", json!(127)),
    ] {
        let path = format!("{}/{property}", component(property));
        let observation = &state["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["path"] == path)
            .unwrap()["observation"];
        assert_eq!(observation["value"], value);
        assert_eq!(observation["quality"], "known");
    }
    let level = component("level");
    assert_eq!(
        execute(
            &w,
            "component",
            level,
            "level.set",
            json!({"level":200,"with_on_off":true,"transition_ms":300})
        )
        .await["status"],
        "succeeded"
    );
    let after = w.get(&format!("/api/v1/resources/{id}/state")).await;
    assert!(
        after["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["path"] == format!("{level}/level") && v["observation"]["value"] == 200)
    );
    let actions = w
        .get(&format!(
            "/api/v1/actions?target_kind=component&target_id={level}"
        ))
        .await;
    assert!(
        actions["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["action"] == "level.set")
    );
    assert!(
        !actions["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["action"] == "switch.set")
    );
    assert_eq!(
        w.submit(&request(
            "component",
            level,
            "level.set",
            json!({"level":255})
        ))
        .await
        .status(),
        422
    );
    assert_eq!(
        w.submit(&request(
            "component",
            component("humidity"),
            "level.set",
            json!({"level":100})
        ))
        .await
        .status(),
        422
    );
}

#[tokio::test]
async fn reporting_enforces_property_types_revision_and_scopes_and_reads_device_configuration() {
    let mut w = World::start_extra(false, 0, 2, 0, false, &["--standard-capabilities"]).await;
    let r = w.get("/api/v1/resources").await["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["components"].as_array().unwrap().len() == 7)
        .unwrap()
        .clone();
    let interview = w
        .get(&format!(
            "/api/v1/resources/{}/interview",
            r["id"].as_str().unwrap()
        ))
        .await;
    let options = interview["reporting"].as_array().unwrap();
    assert_eq!(options.len(), 7);
    let temp = options
        .iter()
        .find(|v| v["property"] == "temperature")
        .unwrap()["component_id"]
        .as_str()
        .unwrap();
    let args = json!({"property":"temperature","minimum_interval_s":5,"maximum_interval_s":300,"change_raw":25});
    let mut body = request("component", temp, "reporting.configure", args.clone());
    assert_eq!(w.submit(&body).await.status(), 428);
    body["expected_revision"] = json!("stale");
    assert_eq!(w.submit(&body).await.status(), 409);
    body["expected_revision"] = r["revision"].clone();
    for invalid in [
        json!({"property":"temperature","minimum_interval_s":5,"maximum_interval_s":300}),
        json!({"property":"temperature","minimum_interval_s":301,"maximum_interval_s":300,"change_raw":1}),
        json!({"property":"temperature","minimum_interval_s":0,"maximum_interval_s":65535,"change_raw":1}),
        json!({"property":"on","minimum_interval_s":5,"maximum_interval_s":300}),
        json!({"property":"temperature","minimum_interval_s":5,"maximum_interval_s":300,"change_raw":32768}),
        json!({"property":"temperature","minimum_interval_s":5,"maximum_interval_s":300,"change_raw":0.5}),
    ] {
        body["arguments"] = invalid;
        assert_eq!(w.submit(&body).await.status(), 422);
    }
    body["arguments"] = args;
    let read = w
        .grant("report-reader", &["read"], &[r["id"].as_str().unwrap()])
        .await;
    let denied = w
        .client
        .post(format!("{}/api/v1/operations", w.url))
        .bearer_auth(&read)
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), 403);
    body["expected_revision"] = w
        .get(&format!("/api/v1/resources/{}", r["id"].as_str().unwrap()))
        .await["revision"]
        .clone();
    let accepted: Value = w.submit(&body).await.json().await.unwrap();
    let op = w.complete(accepted["operation_id"].as_str().unwrap()).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    assert_eq!(op["result"]["configuration"]["change_raw"], 25);
    let reader = w
        .client
        .post(format!("{}/api/v1/operations", w.url))
        .bearer_auth(&read)
        .json(&request(
            "component",
            temp,
            "reporting.read",
            json!({"property":"temperature"}),
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(reader.status(), 202);
    let read_op: Value = reader.json().await.unwrap();
    let result = w.complete(read_op["operation_id"].as_str().unwrap()).await;
    assert_eq!(result["result"], op["result"]);
    w.restart().await;
    let result = execute(
        &w,
        "component",
        temp,
        "reporting.read",
        json!({"property":"temperature"}),
    )
    .await;
    assert_eq!(result["result"], op["result"]);
}

#[tokio::test]
async fn reporting_coordinator_binding_uses_verified_identity_and_rejects_other_networks() {
    let mut w = World::start(false).await;
    let (_, component) = w.component().await;
    let n = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
    assert_eq!(
        n["coordinator_identity"]["coordinator_ieee"],
        "0x00124b0000000000"
    );
    let args =
        json!({"source":component,"cluster":6,"destination":{"kind":"network","id":NETWORK}});
    let op = execute(&w, "network", NETWORK, "binding.set", args.clone()).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    assert_eq!(
        op["result"]["binding"]["destination"],
        json!({"kind":"device","ieee":"0x00124b0000000000","endpoint":1})
    );
    let binding = op["result"]["binding_id"].as_str().unwrap();
    w.restart().await;
    assert_eq!(
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["coordinator_identity"],
        n["coordinator_identity"]
    );
    assert_eq!(
        execute(&w, "binding", binding, "binding.read", json!({})).await["status"],
        "succeeded"
    );
    let mut wrong = args;
    wrong["destination"]["id"] = json!(Uuid::new_v4());
    assert_eq!(
        w.submit(&request("network", NETWORK, "binding.set", wrong))
            .await
            .status(),
        422
    );
    assert_eq!(
        execute(&w, "binding", binding, "binding.remove", json!({})).await["status"],
        "succeeded"
    );
}

#[tokio::test]
async fn device_settings_are_durable_scoped_revisioned_and_preserve_observations() {
    let mut w = World::start(false).await;
    let (resource, _) = w.component().await;
    let before = w.get(&format!("/api/v1/resources/{resource}")).await;
    let values = w.get(&format!("/api/v1/resources/{resource}/state")).await;
    let mut body = request(
        "resource",
        &resource,
        "device.settings",
        json!({"name":"Kitchen sensor","ha_exposure":"zha"}),
    );
    assert_eq!(w.submit(&body).await.status(), 428);
    body["expected_revision"] = json!("bad");
    assert_eq!(w.submit(&body).await.status(), 409);
    body["expected_revision"] = before["revision"].clone();
    let read = w
        .grant("settings-reader", &["read", "control"], &[&resource])
        .await;
    assert_eq!(
        w.client
            .post(format!("{}/api/v1/operations", w.url))
            .bearer_auth(&read)
            .json(&body)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    let editor = w
        .grant(
            "settings-editor",
            &["read", "configuration.manage"],
            &[&resource],
        )
        .await;
    body["expected_revision"] =
        w.get(&format!("/api/v1/resources/{resource}")).await["revision"].clone();
    let response = w
        .client
        .post(format!("{}/api/v1/operations", w.url))
        .bearer_auth(&editor)
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 202);
    let op: Value = response.json().await.unwrap();
    assert_eq!(op["status"], "succeeded");
    assert_eq!(
        w.client
            .post(format!("{}/api/v1/operations", w.url))
            .bearer_auth(&editor)
            .json(&body)
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap(),
        op
    );
    let changed = w.get(&format!("/api/v1/resources/{resource}")).await;
    assert_eq!(changed["name"], "Kitchen sensor");
    assert_eq!(changed["ha_exposure"], "zha");
    assert_eq!(changed["components"], before["components"]);
    let state = w.get(&format!("/api/v1/resources/{resource}/state")).await;
    assert_eq!(
        state["items"][0]["observation"]["value"],
        values["items"][0]["observation"]["value"]
    );
    w.restart().await;
    let after = w.get(&format!("/api/v1/resources/{resource}")).await;
    assert_eq!(after["name"], "Kitchen sensor");
    assert_eq!(after["ha_exposure"], "zha");
    assert_eq!(after["components"], before["components"]);
    for args in [
        json!({}),
        json!({"ha_exposure":"both"}),
        json!({"ha_exposure":["mqtt","zha"]}),
        json!({"name":"  "}),
        json!({"name":"line\nbreak"}),
    ] {
        let mut invalid = request("resource", &resource, "device.settings", args);
        invalid["expected_revision"] = after["revision"].clone();
        assert_eq!(w.submit(&invalid).await.status(), 422);
    }
}
#[path = "support/reinterview.rs"]
mod reinterview;

#[path = "support/host_scenes.rs"]
mod host_scene_tests;

#[path = "support/backup_snapshot.rs"]
mod backup_snapshot_tests;

#[path = "support/backup_refresh.rs"]
mod backup_refresh_tests;

#[path = "support/channel_scan.rs"]
mod channel_scan_tests;

#[path = "support/touchlink.rs"]
mod touchlink_tests;
