use super::*;
use crate::configuration_catalog_tests::activation_fault_tests::arm;
use zeesm::profiles::Catalog;
#[path = "catalog_faults.rs"]
mod catalog_fault_tests;

fn stored_selection(w: &World) -> Value {
    let body: String = db(w)
        .query_row("SELECT body FROM catalog_selection WHERE id=1", [], |r| {
            r.get(0)
        })
        .unwrap();
    serde_json::from_str(&body).unwrap()
}

fn scaled(f: &Fixture, numerator: i64) -> Vec<u8> {
    let mut profiles = Catalog::builtin().profiles;
    let p = profiles
        .iter_mut()
        .find(|p| p.id == "standard.temperature")
        .unwrap();
    p.mappings[0].numerator = Some(numerator);
    p.mappings[0].denominator = Some(1);
    let files = members_for_catalog(f._directory.path(), &Catalog::new(profiles).unwrap());
    let bytes = package(&manifest(&files), &files, "");
    f.publish(&bytes);
    bytes
}
fn renamed(f: &Fixture, from: &str, to: &str, prior: &str, version: u64) -> Vec<u8> {
    let mut profiles = Catalog::builtin().profiles;
    let profile = profiles
        .iter_mut()
        .find(|p| p.id == "standard.on_off")
        .unwrap();
    profile.version = format!("{version}.0.0");
    profile.components[0].key = to.into();
    profile.mappings[0].component = to.into();
    for step in &mut profile.setup {
        *step.component_mut() = to.into();
    }
    profile.migration = vec![zeesm::profiles::Migration {
        from_profile: profile.id.clone(),
        from_versions: vec![prior.into()],
        aliases: vec![zeesm::profiles::ComponentAlias {
            from: from.into(),
            to: to.into(),
        }],
    }];
    let source = toml::to_string(&profile).unwrap();
    assert_eq!(zeesm::profiles::Profile::parse(&source).unwrap(), *profile);
    for fault in 0..4 {
        let mut bad = profile.clone();
        match fault {
            0 => bad.migration[0].from_versions.push(prior.into()),
            1 => bad.migration[0].aliases[0].from = to.into(),
            2 => bad.migration[0]
                .aliases
                .push(zeesm::profiles::ComponentAlias {
                    from: "other".into(),
                    to: to.into(),
                }),
            _ => bad.migration[0].aliases[0].to = "missing".into(),
        }
        assert!(zeesm::profiles::Profile::parse(&toml::to_string(&bad).unwrap()).is_err());
    }
    let files = members_for_catalog(f._directory.path(), &Catalog::new(profiles).unwrap());
    let bytes = package(&manifest(&files), &files, "");
    f.publish(&bytes);
    bytes
}
async fn install(w: &World, bytes: &[u8]) -> String {
    let artifact = upload(w, &w.token, bytes).await;
    let receipt = accepted(w, &install_request(w, &artifact).await).await;
    let op = outcome(w, receipt["operation_id"].as_str().unwrap()).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    op["result"]["generation_id"].as_str().unwrap().into()
}
async fn selection(w: &World, generation: Option<&str>) -> Value {
    let mut body = request(
        "service",
        "daemon",
        if generation.is_some() {
            "catalog.activate"
        } else {
            "catalog.rollback"
        },
        generation.map_or(json!({}), |id| json!({"generation_id":id})),
    );
    body["expected_revision"] = w.get("/api/v1/catalogs").await["revision"].clone();
    body["timeout_ms"] = json!(30000);
    body
}
async fn finish(w: &World, body: &Value) -> Value {
    let receipt = accepted(w, body).await;
    outcome(w, receipt["operation_id"].as_str().unwrap()).await
}
async fn temperature(w: &World) -> (String, f64) {
    let resources = w.get("/api/v1/resources").await;
    let r = resources["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["profile_id"] == "standard.temperature")
        .unwrap();
    let component = r["components"][0]["id"].as_str().unwrap().to_owned();
    let mut body = request("component", &component, "device.read", json!({}));
    body["timeout_ms"] = json!(15000);
    let op = finish(w, &body).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    let value = op["evidence"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["kind"] == "observed_state")
        .unwrap()["observations"][0]["value"]
        .as_f64()
        .unwrap();
    (component, value)
}

#[tokio::test]
async fn catalog_selection_switches_live_restarts_and_rolls_back() {
    let mut w = World::start(false).await;
    let f = Fixture::new().await;
    let bytes = scaled(&f, 2);
    setup(&w, &f).await;
    let old = temperature(&w).await;
    let epoch = w.get("/api/v1/info").await["epoch"].clone();
    let config = w.get("/api/v1/configuration").await;
    let id = install(&w, &bytes).await;
    let body = selection(&w, Some(&id)).await;
    let op = finish(&w, &body).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    assert_eq!(w.get("/api/v1/info").await["epoch"], epoch);
    assert_eq!(
        w.get("/api/v1/configuration").await["revision"],
        config["revision"]
    );
    assert_eq!(w.get("/api/v1/catalogs").await["revision"], "1");
    assert_eq!(temperature(&w).await, (old.0.clone(), old.1 * 2.0));
    assert_eq!(finish(&w, &body).await["operation_id"], op["operation_id"]);
    // An installed catalog needs its package list for nothing: neither to start nor to
    // return from it.
    f.server.abort();
    w.restart().await;
    assert_eq!(temperature(&w).await, (old.0.clone(), old.1 * 2.0));
    let rollback = selection(&w, None).await;
    let restored = finish(&w, &rollback).await;
    assert_eq!(restored["status"], "succeeded", "{restored}");
    assert_eq!(temperature(&w).await, old);
    w.restart().await;
    assert_eq!(temperature(&w).await, old);
    assert_eq!(w.get("/api/v1/catalogs").await["revision"], "2");
}

#[tokio::test]
async fn catalog_selection_failed_commit_and_changed_retained_content_preserve_current_state() {
    let w = World::start(false).await;
    let f = Fixture::new().await;
    let bytes = scaled(&f, 2);
    setup(&w, &f).await;
    let old = temperature(&w).await;
    let id = install(&w, &bytes).await;
    db(&w).execute_batch("CREATE TRIGGER fail_catalog_selection BEFORE UPDATE ON catalog_selection WHEN json_extract(NEW.body,'$.active') IS NOT NULL BEGIN SELECT RAISE(ABORT,'injected activation failure'); END").unwrap();
    let failed = finish(&w, &selection(&w, Some(&id)).await).await;
    assert_eq!(failed["status"], "failed", "{failed}");
    assert_eq!(w.get("/api/v1/catalogs").await["revision"], "0");
    assert_eq!(temperature(&w).await, old);
    db(&w)
        .execute_batch("DROP TRIGGER fail_catalog_selection")
        .unwrap();
    let path = w.dir.path().join(format!(
        "data/catalogs/generations/{id}/licenses/Apache-2.0.txt"
    ));
    let original = std::fs::read(&path).unwrap();
    std::fs::write(&path, b"changed notice").unwrap();
    assert_eq!(
        finish(&w, &selection(&w, Some(&id)).await).await["status"],
        "failed"
    );
    assert_eq!(temperature(&w).await, old);
    std::fs::write(&path, original).unwrap();
    let success = finish(&w, &selection(&w, Some(&id)).await).await;
    assert_eq!(success["status"], "succeeded", "{success}");
}

#[tokio::test]
async fn catalog_selection_needs_global_scope_and_no_longer_the_package_list() {
    let w = World::start(false).await;
    let f = Fixture::new().await;
    let bytes = scaled(&f, 2);
    setup(&w, &f).await;
    let id = install(&w, &bytes).await;
    let old = temperature(&w).await;
    let (resource, _) = w.component().await;
    let restricted = token(
        &w,
        "scoped-profile",
        &["read", "profiles.manage"],
        &[&resource],
    )
    .await;
    let response = w
        .client
        .post(format!("{}/api/v1/operations", w.url))
        .bearer_auth(restricted)
        .json(&selection(&w, Some(&id)).await)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 403);
    assert_eq!(w.get("/api/v1/catalogs").await["revision"], "0");
    // The list has moved on to another package: the installed one stays usable.
    scaled(&f, 3);
    let op = finish(&w, &selection(&w, Some(&id)).await).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    assert_eq!(temperature(&w).await, (old.0, old.1 * 2.0));
}

#[tokio::test]
async fn catalog_selection_keeps_inflight_interpretation_and_releases_the_old_generation() {
    let w = World::start_options(false, 5000).await;
    let f = Fixture::new().await;
    let bytes = scaled(&f, 2);
    setup(&w, &f).await;
    let old = temperature(&w).await;
    let generation = install(&w, &bytes).await;
    let mut read = request("component", &old.0, "device.read", json!({}));
    read["timeout_ms"] = json!(15000);
    let receipt = accepted(&w, &read).await;
    let id = receipt["operation_id"].as_str().unwrap();
    for _ in 0..100 {
        if w.get(&format!("/api/v1/operations/{id}")).await["status"] == "running" {
            break;
        }
        tokio::time::sleep(Wait::from_millis(150)).await;
    }
    let selected = finish(&w, &selection(&w, Some(&generation)).await).await;
    assert_eq!(selected["status"], "succeeded", "{selected}");
    assert_eq!(
        w.get(&format!("/api/v1/operations/{id}")).await["status"],
        "running",
        "fixture did not overlap activation"
    );
    let premature = selection(&w, None).await;
    let denied = finish(&w, &premature).await;
    assert_eq!(
        denied["error"]["code"], "catalog_generation_in_use",
        "{denied}"
    );
    let result = outcome(&w, id).await;
    assert_eq!(result["status"], "succeeded", "{result}");
    let observed = result["evidence"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["kind"] == "observed_state")
        .unwrap();
    assert_eq!(observed["observations"][0]["value"], old.1);
    assert_eq!(observed["interpretation"]["scope"], "admitted_command");
    assert!(
        observed["observations"][0]
            .get("observation_revision")
            .is_none()
    );
    assert_eq!(temperature(&w).await, (old.0.clone(), old.1 * 2.0));
    let rollback = selection(&w, None).await;
    let result = finish(&w, &rollback).await;
    assert_eq!(result["status"], "succeeded", "{result}");
    assert_eq!(temperature(&w).await, old);
}

#[tokio::test]
async fn catalog_selection_snapshots_unsigned_catalog_and_restores_assignments_after_source_deletion()
 {
    let mut w = World::start(false).await;
    let f = Fixture::new().await;
    let mut catalog = Catalog::builtin();
    let profile = catalog
        .profiles
        .iter_mut()
        .find(|p| p.id == "standard.temperature")
        .unwrap();
    profile.mappings[0].numerator = Some(3);
    profile.mappings[0].denominator = Some(1);
    let path = w.dir.path().join("development.cbor");
    catalog.save(&path).unwrap();
    let (view, mut config) = candidate(&w).await;
    config.development_catalog = Some(path.clone());
    assert_eq!(
        finish(&w, &application(&config, &view["revision"])).await["status"],
        "succeeded"
    );
    setup(&w, &f).await;
    let old = temperature(&w).await;
    let resources = w.get("/api/v1/resources").await;
    let resource = resources["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["profile_id"] == "standard.temperature")
        .unwrap()["id"]
        .as_str()
        .unwrap();
    assert_eq!(
        execute(
            &w,
            "resource",
            resource,
            "profile.assign",
            json!({"profile_id":"standard.temperature"})
        )
        .await["status"],
        "succeeded"
    );
    let bytes = scaled(&f, 2);
    let generation = install(&w, &bytes).await;
    let result = finish(&w, &selection(&w, Some(&generation)).await).await;
    assert_eq!(result["status"], "succeeded", "{result}");
    assert_eq!(
        execute(&w, "resource", resource, "profile.clear", json!({})).await["status"],
        "succeeded"
    );
    std::fs::remove_file(path).unwrap();
    w.restart().await;
    let rollback = selection(&w, None).await;
    let result = finish(&w, &rollback).await;
    assert_eq!(result["status"], "succeeded", "{result}");
    assert_eq!(temperature(&w).await, old);
    w.restart().await;
    assert_eq!(temperature(&w).await, old);
    assert_eq!(
        w.get(&format!("/api/v1/resources/{resource}/interview"))
            .await["assignment"],
        "standard.temperature"
    );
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
async fn catalog_selection_collects_only_unprotected_generations_and_recovers_interrupted_deletion()
{
    let mut w = World::start(false).await;
    let f = Fixture::new().await;
    let bytes = scaled(&f, 2);
    setup(&w, &f).await;
    let mut ids = vec![];
    for n in 0..3 {
        let id = install(&w, &bytes).await;
        let op = finish(&w, &selection(&w, Some(&id)).await).await;
        assert_eq!(op["status"], "succeeded", "{op}");
        ids.push(id);
        if n == 2 {
            assert!(!w.dir.path().join("data/catalogs/baseline").exists());
        }
        tokio::time::sleep(Wait::from_millis(250)).await;
    }
    let state = w.get("/api/v1/catalogs").await;
    assert_eq!(state["active"]["source"]["generation_id"], ids[2]);
    assert_eq!(state["previous"]["source"]["generation_id"], ids[1]);
    assert_eq!(state["items"].as_array().unwrap().len(), 3);
    db(&w).execute_batch("CREATE TRIGGER interrupt_catalog_collection BEFORE DELETE ON catalog_installations BEGIN SELECT RAISE(ABORT,'injected collection interruption'); END").unwrap();
    let artifact = upload(&w, &w.token, &bytes).await;
    let op = finish(&w, &install_request(&w, &artifact).await).await;
    assert_eq!(op["status"], "failed", "{op}");
    assert_eq!(stored_selection(&w)["removing"]["generation_id"], ids[0]);
    assert!(
        !w.dir
            .path()
            .join(format!("data/catalogs/generations/{}", ids[0]))
            .exists()
    );
    for id in &ids[1..] {
        assert!(
            w.dir
                .path()
                .join(format!("data/catalogs/generations/{id}/catalog.cbor"))
                .exists()
        );
    }
    assert_eq!(
        w.get("/api/v1/catalogs").await["items"]
            .as_array()
            .unwrap()
            .len(),
        3,
        "interrupted cleanup released its durable record too early"
    );
    db(&w)
        .execute_batch("DROP TRIGGER interrupt_catalog_collection")
        .unwrap();
    w.restart().await;
    assert!(stored_selection(&w)["removing"].is_null());
    let state = w.get("/api/v1/catalogs").await;
    assert_eq!(state["items"].as_array().unwrap().len(), 2);
    assert_eq!(state["active"]["source"]["generation_id"], ids[2]);
    assert_eq!(state["previous"]["source"]["generation_id"], ids[1]);
    assert_eq!(temperature(&w).await.1, 43.0);
    install(&w, &bytes).await;
    assert_eq!(
        w.get("/api/v1/catalogs").await["items"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
}

#[tokio::test]
async fn catalog_selection_can_activate_from_full_unselected_history_and_rejects_stale_revision() {
    let w = World::start(false).await;
    let f = Fixture::new().await;
    let bytes = scaled(&f, 2);
    setup(&w, &f).await;
    let mut ids = vec![];
    for _ in 0..3 {
        ids.push(install(&w, &bytes).await);
    }
    let body = selection(&w, Some(&ids[2])).await;
    let op = finish(&w, &body).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    let state = w.get("/api/v1/catalogs").await;
    assert_eq!(state["items"].as_array().unwrap().len(), 2);
    assert_eq!(state["active"]["source"]["generation_id"], ids[2]);
    assert_eq!(state["previous"]["source"]["kind"], "baseline");
    let mut stale = body;
    stale["request_id"] = json!(Uuid::new_v4());
    let response = w.submit(&stale).await;
    assert_eq!(response.status(), 409);
    assert_eq!(
        response.json::<Value>().await.unwrap()["code"],
        "catalog_changed"
    );
    assert_eq!(temperature(&w).await.1, 43.0);
}

#[tokio::test]
async fn catalog_selection_deadline_and_revoked_executor_preserve_active_interpretation() {
    let mut w = World::start(false).await;
    let f = Fixture::new().await;
    let bytes = scaled(&f, 2);
    setup(&w, &f).await;
    let id = install(&w, &bytes).await;
    let original = temperature(&w).await;
    // The first activation of each run waits once its device plans are prepared.
    arm(&mut w, "catalog.prepared_late").await;
    let mut body = selection(&w, Some(&id)).await;
    body["timeout_ms"] = json!(100);
    let op = finish(&w, &body).await;
    assert!(
        matches!(op["status"].as_str(), Some("failed" | "expired")),
        "{op}"
    );
    arm(&mut w, "catalog.prepared_late").await;
    let t = token(&w, "selection-revoked", &["read", "profiles.manage"], &[]).await;
    let response = w
        .client
        .post(format!("{}/api/v1/operations", w.url))
        .bearer_auth(&t)
        .json(&selection(&w, Some(&id)).await)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 202);
    let receipt: Value = response.json().await.unwrap();
    let operation = receipt["operation_id"].as_str().unwrap();
    for _ in 0..40 {
        if w.get(&format!("/api/v1/operations/{operation}")).await["status"] == "running" {
            break;
        }
        tokio::time::sleep(Wait::from_millis(100)).await;
    }
    let revoked = w.client.post(format!("{}/api/v1/credentials/selection-revoked/revoke",w.url)).bearer_auth(&w.token)
        .json(&json!({"request_id":Uuid::new_v4(),"admit_before":(Utc::now()+Duration::seconds(30)).to_rfc3339()}))
        .send().await.unwrap();
    assert_eq!(revoked.status(), 202);
    assert_ne!(outcome(&w, operation).await["status"], "succeeded");
    assert_eq!(w.get("/api/v1/catalogs").await["revision"], "0");
    assert_eq!(temperature(&w).await, original);
}

#[tokio::test]
async fn catalog_selection_schema_six_upgrade_and_corrupt_selection_fail_before_radio_start() {
    let mut w = World::start(false).await;
    w.daemon.take();
    db(&w)
        .execute_batch(
            "DROP TABLE catalog_selection; PRAGMA user_version=6; PRAGMA wal_checkpoint(TRUNCATE)",
        )
        .unwrap();
    w.restart().await;
    assert_eq!(
        db(&w)
            .pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
            .unwrap(),
        16
    );
    let f = Fixture::new().await;
    let bytes = scaled(&f, 2);
    setup(&w, &f).await;
    let id = install(&w, &bytes).await;
    assert_eq!(
        finish(&w, &selection(&w, Some(&id)).await).await["status"],
        "succeeded"
    );
    w.daemon.take();
    db(&w)
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
        .unwrap();
    let database = w.dir.path().join("data/zeesm.sqlite");
    let original = std::fs::read(&database).unwrap();
    let radio_probe = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut probe_config = zeesm::config::Config::load(&w.config).unwrap();
    probe_config.networks[0].transport = format!("tcp:{}", radio_probe.local_addr().unwrap());
    let probe_path = w.dir.path().join("probe.toml");
    std::fs::write(&probe_path, toml::to_string(&probe_config).unwrap()).unwrap();
    for mutation in [
        "UPDATE catalog_selection SET body=json_set(body,'$.revision',42)",
        "UPDATE catalog_selection SET body=json_set(body,'$.removing',json_extract(body,'$.active.source'))",
        "UPDATE catalog_selection SET body=json_remove(body,'$.previous')",
    ] {
        db(&w).execute_batch(mutation).unwrap();
        db(&w)
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
            .unwrap();
        let output = tokio::time::timeout(
            Wait::from_secs(5),
            tokio::process::Command::new(env!("CARGO_BIN_EXE_zeesm"))
                .args(["serve", "--config"])
                .arg(&probe_path)
                .kill_on_drop(true)
                .output(),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(!output.status.success());
        assert!(!String::from_utf8_lossy(&output.stderr).contains("API ready"));
        assert!(
            tokio::time::timeout(Wait::from_millis(50), radio_probe.accept())
                .await
                .is_err(),
            "corrupt catalog selection contacted the radio"
        );
        std::fs::write(&database, &original).unwrap();
    }
    w.restart().await;
    assert_eq!(temperature(&w).await.1, 43.0);
}

#[tokio::test]
async fn catalog_selection_aliases_preserve_group_membership_and_rollback_identity_across_restart()
{
    let mut w = World::start(false).await;
    let f = Fixture::new().await;
    setup(&w, &f).await;
    let (resource, component) = w.component().await;
    let group = execute(
        &w,
        "network",
        NETWORK,
        "group.create",
        json!({"name":"Alias continuity","zigbee_group_id":4242,"members":[component]}),
    )
    .await;
    assert_eq!(group["status"], "succeeded", "{group}");
    let first = renamed(&f, "output", "relay", "1.1.0", 2);
    let a = install(&w, &first).await;
    let op = finish(&w, &selection(&w, Some(&a)).await).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    let device = w.get(&format!("/api/v1/resources/{resource}")).await;
    assert_eq!(device["components"][0]["id"], component);
    assert_eq!(device["components"][0]["key"], "relay");
    let second = renamed(&f, "relay", "main", "2.0.0", 3);
    let b = install(&w, &second).await;
    let op = finish(&w, &selection(&w, Some(&b)).await).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    w.restart().await;
    let device = w.get(&format!("/api/v1/resources/{resource}")).await;
    assert_eq!(device["components"][0]["id"], component);
    assert_eq!(device["components"][0]["key"], "main");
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
    let rollback = selection(&w, None).await;
    let op = finish(&w, &rollback).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    w.restart().await;
    let device = w.get(&format!("/api/v1/resources/{resource}")).await;
    assert_eq!(device["components"][0]["id"], component);
    assert_eq!(device["components"][0]["key"], "relay");
    let groups = w.get("/api/v1/groups").await;
    let group = groups["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|g| g["name"] == "Alias continuity")
        .unwrap();
    assert_eq!(group["members"], json!([component]));
    assert_eq!(
        execute(
            &w,
            "group",
            group["id"].as_str().unwrap(),
            "group.switch.set",
            json!({"on":false})
        )
        .await["status"],
        "succeeded"
    );
}
