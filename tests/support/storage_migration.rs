//! Explicit storage migration through the API: the data directory moves with the gateway
//! stopped, is verified, and survives a crash at each step.
use super::api_contract_tests::Contract;
use super::configuration_apply_tests::{accepted, outcome};
use super::configuration_catalog_tests::activation_fault_tests::{arm, crashed, recover};
use super::*;

fn migration(to: &std::path::Path, revision: &Value) -> Value {
    let mut body = request(
        "service",
        "daemon",
        "storage.migrate",
        json!({"data_dir":to.to_str().unwrap()}),
    );
    body["expected_revision"] = revision.clone();
    body["timeout_ms"] = json!(600_000);
    body
}
/// Submit and wait through the restart for the outcome.
async fn migrate(w: &World, to: &std::path::Path) -> Value {
    let revision = w.get("/api/v1/configuration").await["revision"].clone();
    let receipt = accepted(w, &migration(to, &revision)).await;
    outcome(w, receipt["operation_id"].as_str().unwrap()).await
}
fn names(dir: &std::path::Path) -> Vec<String> {
    let mut names = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    names.sort();
    names
}
async fn switch_works(w: &World) {
    let (_, component) = w.component().await;
    assert_eq!(
        execute(w, "component", &component, "switch.set", json!({"on":true})).await["status"],
        "succeeded"
    );
}
/// The gateway runs from `to` with its devices, operation history and settings.
async fn moved(
    w: &World,
    op: &Value,
    from: &std::path::Path,
    to: &std::path::Path,
    devices: &Value,
) {
    assert_eq!(op["status"], "succeeded", "{op}");
    assert_eq!(op["result"]["previous_data_dir"], from.to_str().unwrap());
    assert_eq!(op["result"]["data_dir"], to.to_str().unwrap());
    assert!(op["result"]["files"].as_u64().unwrap() >= 1, "{op}");
    assert!(op["result"]["bytes"].as_u64().unwrap() > 4096, "{op}");
    assert!(
        op["evidence"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "durable_local_commit")
    );
    let configuration = w.get("/api/v1/configuration").await;
    assert_eq!(
        configuration["configuration"]["data_dir"],
        to.to_str().unwrap()
    );
    assert_eq!(zeesm::config::Config::load(&w.config).unwrap().data_dir, to);
    assert_eq!(
        std::fs::read_to_string(from.join(".zeesm-moved")).unwrap(),
        to.to_str().unwrap()
    );
    let left = names(to);
    for marker in [".zeesm-migration-incomplete", ".zeesm-migration.json"] {
        assert!(
            !left.iter().any(|n| n == marker),
            "{marker} left in {left:?}"
        );
    }
    assert!(left.iter().any(|n| n == "zeesm.sqlite"));
    let after = w.get("/api/v1/resources").await["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].clone())
        .collect::<Vec<_>>();
    assert_eq!(&json!(after), devices, "devices keep their identities");
    switch_works(w).await;
}
async fn device_ids(w: &World) -> Value {
    json!(
        w.get("/api/v1/resources").await["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["id"].clone())
            .collect::<Vec<_>>()
    )
}

#[tokio::test]
async fn storage_migration_moves_the_data_directory_and_keeps_devices_history_and_settings() {
    let mut w = World::start(false).await;
    let c = Contract::load(&w).await;
    let from = w.dir.path().join("data");
    let to = w.dir.path().join("moved");
    switch_works(&w).await;
    let devices = device_ids(&w).await;
    let before = w.get("/api/v1/configuration").await;
    let history = w.get("/api/v1/operations").await["items"]
        .as_array()
        .unwrap()
        .len();
    let discovered = w
        .get("/api/v1/actions?target_kind=service&target_id=daemon")
        .await;
    let action = discovered["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["action"] == "storage.migrate")
        .unwrap()
        .clone();
    assert_eq!(
        (&action["available"], &action["dangerous"]),
        (&json!(true), &json!(false))
    );
    let op = migrate(&w, &to).await;
    c.named("Operation", &op);
    moved(&w, &op, &from, &to, &devices).await;
    let after = w.get("/api/v1/configuration").await;
    assert!(
        after["revision"].as_str().unwrap().parse::<u64>().unwrap()
            > before["revision"].as_str().unwrap().parse::<u64>().unwrap()
    );
    // The history moved with the data; the previous directory is kept as it was.
    assert!(
        w.get("/api/v1/operations").await["items"]
            .as_array()
            .unwrap()
            .len()
            > history
    );
    assert!(from.join("zeesm.sqlite").exists());
    // A restart stays on the new directory with the same outcome.
    w.restart().await;
    assert_eq!(outcome(&w, op["operation_id"].as_str().unwrap()).await, op);
    // A daemon started with the old settings follows the marker to the new directory.
    let mut config = zeesm::config::Config::load(&w.config).unwrap();
    config.data_dir = from.clone();
    std::fs::write(&w.config, toml::to_string(&config).unwrap()).unwrap();
    w.restart().await;
    assert_eq!(zeesm::config::Config::load(&w.config).unwrap().data_dir, to);
    assert_eq!(device_ids(&w).await, devices);
    c.finish();
}

#[tokio::test]
async fn storage_migration_refuses_unsafe_destinations_and_keeps_the_directory_in_use() {
    let w = World::start(false).await;
    let from = w.dir.path().join("data");
    let current = w.get("/api/v1/configuration").await;
    let revision = current["revision"].clone();
    // Paths are checked at admission.
    for to in [
        std::path::PathBuf::from("relative/data"),
        from.join("inner"),
        w.dir.path().to_path_buf(),
        w.dir.path().join("x/../data"),
    ] {
        let response = w.submit(&migration(&to, &revision)).await;
        assert_eq!(response.status(), 422, "{to:?}");
        let error: Value = response.json().await.unwrap();
        assert_eq!(error["code"], "storage_destination_invalid", "{to:?}");
    }
    let stale = w
        .submit(&migration(&w.dir.path().join("stale"), &json!("999")))
        .await;
    assert_eq!(stale.status(), 409);
    // The destination itself is checked before anything changes.
    let occupied = w.dir.path().join("occupied");
    std::fs::create_dir_all(&occupied).unwrap();
    std::fs::write(occupied.join("keep"), b"someone else's file").unwrap();
    for (to, code) in [
        (occupied.clone(), "storage_destination_not_empty"),
        (
            w.dir.path().join("missing/parent/data"),
            "storage_destination_unavailable",
        ),
    ] {
        let op = migrate(&w, &to).await;
        assert_eq!(op["status"], "failed", "{op}");
        assert_eq!(op["error"]["code"], code, "{op}");
    }
    assert_eq!(names(&occupied), ["keep"]);
    assert_eq!(
        zeesm::config::Config::load(&w.config).unwrap().data_dir,
        from
    );
    assert!(!from.join(".zeesm-moved").exists());
    // Settings changes cannot move the directory.
    let mut config: zeesm::config::Config =
        toml::from_str(current["document"].as_str().unwrap()).unwrap();
    config.data_dir = w.dir.path().join("elsewhere");
    let mut apply = request(
        "service",
        "daemon",
        "configuration.apply",
        json!({"document":toml::to_string(&config).unwrap()}),
    );
    apply["expected_revision"] = w.get("/api/v1/configuration").await["revision"].clone();
    let refused = outcome(
        &w,
        accepted(&w, &apply).await["operation_id"].as_str().unwrap(),
    )
    .await;
    assert_eq!(refused["status"], "failed", "{refused}");
    assert_eq!(refused["error"]["code"], "migration_required", "{refused}");
    assert!(
        refused["error"]["message"]
            .as_str()
            .unwrap()
            .contains("storage.migrate")
    );
    switch_works(&w).await;
}

#[tokio::test]
async fn storage_migration_recovers_after_a_crash_at_each_step_and_reports_a_failed_copy() {
    for point in ["storage.copying", "storage.copied", "storage.switched"] {
        let mut w = World::start(false).await;
        let from = w.dir.path().join("data");
        let to = w.dir.path().join("moved");
        let devices = device_ids(&w).await;
        arm(&mut w, point).await;
        let revision = w.get("/api/v1/configuration").await["revision"].clone();
        let receipt = accepted(&w, &migration(&to, &revision)).await;
        crashed(&mut w).await;
        recover(&mut w).await;
        let op = outcome(&w, receipt["operation_id"].as_str().unwrap()).await;
        moved(&w, &op, &from, &to, &devices).await;
    }
    // A copy that fails leaves the previous directory in use and removes the unfinished copy.
    let mut w = World::start(false).await;
    let from = w.dir.path().join("data");
    let to = w.dir.path().join("moved");
    arm(&mut w, "storage.copy").await;
    let op = migrate(&w, &to).await;
    assert_eq!(op["status"], "failed", "{op}");
    assert_eq!(op["error"]["code"], "storage_migration_failed");
    assert!(
        op["error"]["message"]
            .as_str()
            .unwrap()
            .contains("injected copy failure"),
        "{op}"
    );
    assert_eq!(
        zeesm::config::Config::load(&w.config).unwrap().data_dir,
        from
    );
    assert!(!from.join(".zeesm-moved").exists());
    assert_eq!(names(&to), Vec::<String>::new());
    switch_works(&w).await;
    // The failure was recorded once; a new request moves the directory.
    recover(&mut w).await;
    let devices = device_ids(&w).await;
    let op = migrate(&w, &to).await;
    moved(&w, &op, &from, &to, &devices).await;
}
