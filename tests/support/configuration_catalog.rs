use super::configuration_apply_tests::{accepted, application, candidate, outcome};
use super::*;
use zeesm::profiles::Catalog;
#[path = "activation_faults.rs"]
pub(crate) mod activation_fault_tests;

async fn apply(w: &World, config: &zeesm::config::Config, revision: &Value) -> Value {
    let body = application(config, revision);
    let receipt = accepted(w, &body).await;
    let result = outcome(w, receipt["operation_id"].as_str().unwrap()).await;
    assert_eq!(
        accepted(w, &body).await["operation_id"],
        receipt["operation_id"]
    );
    result
}
async fn preserved(w: &World, current: &Value, source: &[u8], epoch: &Value) {
    assert_eq!(
        w.get("/api/v1/configuration").await["revision"],
        current["revision"]
    );
    assert_eq!(std::fs::read(&w.config).unwrap(), source);
    assert_eq!(w.get("/api/v1/info").await["epoch"], *epoch);
    let resources = mixed_workload_tests::all(w, "resources").await;
    let component = resources
        .iter()
        .flat_map(|r| r["components"].as_array().unwrap())
        .find(|c| {
            c["capabilities"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p["properties"].get("on").is_some())
        })
        .unwrap()["id"]
        .as_str()
        .unwrap();
    assert_eq!(
        execute(w, "component", component, "switch.set", json!({"on":true})).await["status"],
        "succeeded"
    );
}
fn scaled(path: &std::path::Path, numerator: i64) {
    let mut profiles = Catalog::builtin().profiles;
    let profile = profiles
        .iter_mut()
        .find(|p| p.id == "standard.temperature")
        .unwrap();
    profile.mappings[0].numerator = Some(numerator);
    profile.mappings[0].denominator = Some(1);
    Catalog::new(profiles).unwrap().save(path).unwrap();
}

#[tokio::test]
async fn configuration_catalog_checks_complete_candidate_working_set_before_committing() {
    let w = World::start_fixture(false, 0, 800).await;
    let original = mixed_workload_tests::all(&w, "resources").await;
    // Large distinct profiles for the first `count` devices: all 800 exceed the 16 MiB plan
    // budget, 250 of them fit. Short descriptions keep the catalog index within 2 MiB.
    let catalog = |count: usize, name: &str| {
        let mut profiles = Catalog::builtin().profiles;
        for (i, resource) in original.iter().take(count).enumerate() {
            let mut p = profiles
                .iter()
                .find(|p| p.id == resource["profile_id"].as_str().unwrap())
                .unwrap()
                .clone();
            p.id = format!("fixture.prepared.{i}");
            p.matches[0].model = Some(resource["model"].as_str().unwrap().into());
            let mut alternative = p.matches[0].clone();
            alternative.manufacturer = Some("x".repeat(512));
            p.matches.extend(std::iter::repeat_n(alternative, 63));
            p.description = "d".repeat(256);
            profiles.push(p);
        }
        let path = w.dir.path().join(name);
        Catalog::new(profiles).unwrap().save(&path).unwrap();
        path
    };
    let oversized = catalog(original.len(), "oversized.cbor");
    let path = catalog(250, "candidate.cbor");
    let (current, mut config) = candidate(&w).await;
    let source = std::fs::read(&w.config).unwrap();
    let epoch = w.get("/api/v1/info").await["epoch"].clone();
    config.development_catalog = Some(oversized);
    let body = application(&config, &current["revision"]);
    let receipt = accepted(&w, &body).await;
    let status_path = format!(
        "/api/v1/operations/{}",
        receipt["operation_id"].as_str().unwrap()
    );
    let mut probes = 0;
    let deadline = std::time::Instant::now() + Wait::from_secs(20);
    let result = loop {
        let info = tokio::time::timeout(Wait::from_secs(1), w.get("/api/v1/info"))
            .await
            .expect("catalog preparation blocked the API");
        assert_eq!(info["epoch"], epoch);
        let operation = w.get(&status_path).await;
        if !["queued", "running"].contains(&operation["status"].as_str().unwrap()) {
            break operation;
        }
        probes += 1;
        assert!(
            std::time::Instant::now() < deadline,
            "catalog preparation did not finish"
        );
        tokio::time::sleep(Wait::from_millis(200)).await;
    };
    assert!(
        probes > 0,
        "large candidate did not exercise API reads while preparation was pending"
    );
    assert_eq!(
        accepted(&w, &body).await["operation_id"],
        receipt["operation_id"]
    );
    assert_eq!(result["status"], "failed", "{result}");
    assert_eq!(result["error"]["code"], "catalog_working_set_capacity");
    preserved(&w, &current, &source, &epoch).await;
    assert!(
        mixed_workload_tests::all(&w, "resources")
            .await
            .iter()
            .all(|r| !r["profile_id"]
                .as_str()
                .unwrap()
                .starts_with("fixture.prepared."))
    );
    config.development_catalog = Some(path.clone());
    let result = apply(&w, &config, &current["revision"]).await;
    assert_eq!(result["status"], "succeeded", "{result}");
    assert_eq!(
        result["result"]["catalog_fingerprint"],
        hex::encode(Catalog::load(&path).unwrap().fingerprint())
    );
    let mut complete = false;
    for _ in 0..100 {
        let resources = mixed_workload_tests::all(&w, "resources").await;
        if resources.len() == original.len()
            && resources
                .iter()
                .filter(|r| {
                    r["profile_id"]
                        .as_str()
                        .unwrap()
                        .starts_with("fixture.prepared.")
                })
                .count()
                == 250
        {
            complete = true;
            break;
        }
        tokio::time::sleep(Wait::from_millis(40)).await;
    }
    assert!(
        complete,
        "prepared generation did not resolve every fixture device"
    );
    let ids = |items: &[Value]| {
        items
            .iter()
            .map(|r| r["id"].as_str().unwrap().to_owned())
            .collect::<std::collections::BTreeSet<_>>()
    };
    assert_eq!(
        ids(&original),
        ids(&mixed_workload_tests::all(&w, "resources").await)
    );
}

#[tokio::test]
async fn configuration_catalog_rejects_lost_interpretation_and_dependent_component_changes() {
    let w = World::start(false).await;
    let (resource, component) = w.component().await;
    let (current, mut config) = candidate(&w).await;
    let source = std::fs::read(&w.config).unwrap();
    let epoch = w.get("/api/v1/info").await["epoch"].clone();
    let path = w.dir.path().join("candidate.cbor");
    let profiles = Catalog::builtin()
        .profiles
        .into_iter()
        .filter(|p| p.id != "standard.on_off")
        .collect();
    let group = execute(
        &w,
        "network",
        NETWORK,
        "group.create",
        json!({"name":"Catalog dependency","zigbee_group_id":42,"members":[component]}),
    )
    .await;
    assert_eq!(group["status"], "succeeded", "{group}");
    // Without its friendly profile the switch falls back to the generic On/Off cluster
    // capability: a different component, which the group still references.
    Catalog::new(profiles).unwrap().save(&path).unwrap();
    config.development_catalog = Some(path.clone());
    let fallback = apply(&w, &config, &current["revision"]).await;
    assert_eq!(fallback["status"], "failed", "{fallback}");
    assert_eq!(fallback["error"]["code"], "catalog_dependency_conflict");
    preserved(&w, &current, &source, &epoch).await;
    let group_id = group["result"]["group_id"].as_str().unwrap();
    let mut profiles = Catalog::builtin().profiles;
    let switch = profiles
        .iter_mut()
        .find(|p| p.id == "standard.on_off")
        .unwrap();
    switch.components[0].key = "replacement".into();
    switch.mappings[0].component = "replacement".into();
    for step in &mut switch.setup {
        *step.component_mut() = "replacement".into();
    }
    Catalog::new(profiles).unwrap().save(&path).unwrap();
    let denied = apply(&w, &config, &current["revision"]).await;
    assert_eq!(denied["status"], "failed", "{denied}");
    assert_eq!(denied["error"]["code"], "catalog_dependency_conflict");
    preserved(&w, &current, &source, &epoch).await;
    assert_eq!(
        execute(
            &w,
            "group",
            group_id,
            "group.switch.set",
            json!({"on":false})
        )
        .await["status"],
        "succeeded"
    );
    assert_eq!(
        execute(&w, "group", group_id, "group.remove", json!({})).await["status"],
        "succeeded"
    );
    let applied = apply(&w, &config, &current["revision"]).await;
    assert_eq!(applied["status"], "succeeded", "{applied}");
    let mut replacement = None;
    for _ in 0..100 {
        let value = w.get(&format!("/api/v1/resources/{resource}")).await;
        if value["components"][0]["key"] == "replacement" {
            replacement = Some(value["components"][0]["id"].as_str().unwrap().to_owned());
            break;
        }
        tokio::time::sleep(Wait::from_millis(30)).await;
    }
    let replacement = replacement.expect("replacement component did not activate");
    assert_ne!(replacement, component);
    assert_eq!(
        execute(
            &w,
            "component",
            &replacement,
            "switch.set",
            json!({"on":true})
        )
        .await["status"],
        "succeeded"
    );
}

#[tokio::test]
async fn configuration_catalog_reapplication_reloads_an_unchanged_path_and_binds_the_generation() {
    let w = World::start(false).await;
    let path = w.dir.path().join("catalog.cbor");
    scaled(&path, 1);
    let (current, mut config) = candidate(&w).await;
    config.development_catalog = Some(path.clone());
    let first = apply(&w, &config, &current["revision"]).await;
    assert_eq!(first["status"], "succeeded", "{first}");
    let epoch = w.get("/api/v1/info").await["epoch"].clone();
    let source = w.get("/api/v1/resources").await["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["profile_id"] == "standard.temperature")
        .unwrap()
        .clone();
    let id = source["id"].as_str().unwrap();
    let component = source["components"][0]["id"].as_str().unwrap();
    assert_eq!(
        execute(&w, "component", component, "device.read", json!({})).await["status"],
        "succeeded"
    );
    let before =
        w.get(&format!("/api/v1/resources/{id}/state")).await["items"][0]["observation"]["value"]
            .as_f64()
            .unwrap();
    scaled(&path, 2);
    let (current, config) = candidate(&w).await;
    let second = apply(&w, &config, &current["revision"]).await;
    assert_eq!(second["status"], "succeeded", "{second}");
    assert_ne!(
        first["result"]["catalog_fingerprint"],
        second["result"]["catalog_fingerprint"]
    );
    assert_ne!(w.get("/api/v1/info").await["epoch"], epoch);
    assert_eq!(
        w.get(&format!("/api/v1/resources/{id}")).await["components"][0]["id"],
        component
    );
    assert_eq!(
        execute(&w, "component", component, "device.read", json!({})).await["status"],
        "succeeded"
    );
    let after =
        w.get(&format!("/api/v1/resources/{id}/state")).await["items"][0]["observation"]["value"]
            .as_f64()
            .unwrap();
    assert_eq!(after, before * 2.0);
}

#[tokio::test]
async fn configuration_catalog_recovery_refuses_a_different_valid_generation_and_restores_previous_settings()
 {
    let mut w = World::start(false).await;
    let path = w.dir.path().join("catalog.cbor");
    scaled(&path, 1);
    let (current, mut config) = candidate(&w).await;
    config.development_catalog = Some(path.clone());
    let mut operation = apply(&w, &config, &current["revision"]).await;
    assert_eq!(operation["status"], "succeeded");
    w.daemon.take();
    operation["status"] = json!("running");
    operation["evidence"] = json!([]);
    operation["result"]["file_reconciled"] = json!(false);
    let id = operation["operation_id"].as_str().unwrap();
    let conn = rusqlite::Connection::open(w.dir.path().join("data/zeesm.sqlite")).unwrap();
    conn.execute(
        "UPDATE operations SET body=?1 WHERE id=?2",
        rusqlite::params![operation.to_string(), id],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO configuration_activation VALUES(1,?1,?2,'committed')",
        rusqlite::params![
            id,
            std::fs::canonicalize(&w.config).unwrap().to_str().unwrap()
        ],
    )
    .unwrap();
    conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
        .unwrap();
    drop(conn);
    scaled(&path, 2);
    w.restart().await;
    let recovered = outcome(&w, id).await;
    assert_eq!(recovered["status"], "failed", "{recovered}");
    assert_eq!(recovered["error"]["code"], "configuration_startup_failed");
    assert_eq!(w.get("/api/v1/configuration").await["revision"], "2");
    assert!(
        zeesm::config::Config::load(&w.config)
            .unwrap()
            .development_catalog
            .is_none()
    );
    assert_eq!(
        recovered["result"]["catalog_fingerprint"],
        hex::encode(Catalog::builtin().fingerprint())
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
}
