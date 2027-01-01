use super::*;
use zeesm::profiles::{Catalog, Profile};
fn fixture() -> Profile {
    Profile::parse(include_str!("../../profiles/standard-temperature.toml")).unwrap()
}
#[tokio::test]
async fn indexed_catalog_metadata_assignment_and_restart_use_lazy_records() {
    let mut w = World::start(false).await;
    let original = w.get("/api/v1/resources").await;
    let source = original["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["profile_id"] == "standard.temperature")
        .unwrap();
    let resource = source["id"].as_str().unwrap().to_owned();
    let mut profiles = Catalog::builtin().profiles;
    for i in 0..1000 {
        let mut p = fixture();
        p.id = format!("extra.{i:04}");
        p.matches[0].model = Some(format!("Unused device {i}"));
        profiles.push(p);
    }
    let mut assigned = fixture();
    assigned.id = "fixture.assigned".into();
    assigned.matches[0].model = Some(source["model"].as_str().unwrap().to_owned());
    assigned.mappings[0].numerator = Some(2);
    assigned.mappings[0].denominator = Some(1);
    profiles.push(assigned);
    let expected_profiles = profiles.len();
    let path = w.dir.path().join("catalog.cbor");
    Catalog::new(profiles).unwrap().save(&path).unwrap();
    assert!(Catalog::load(&path).unwrap().profiles.is_empty());
    let config = std::fs::read_to_string(&w.config).unwrap();
    std::fs::write(
        &w.config,
        format!("development_catalog={:?}\n{config}", path.to_string_lossy()),
    )
    .unwrap();
    w.restart().await;
    let mut cursor = None;
    let mut found = 0;
    loop {
        let page = w
            .get(&format!(
                "/api/v1/profiles?limit=250{}",
                cursor
                    .as_ref()
                    .map_or(String::new(), |c: &String| format!("&cursor={c}"))
            ))
            .await;
        found += page["items"].as_array().unwrap().len();
        cursor = page["next_cursor"].as_str().map(String::from);
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(found, expected_profiles);
    assert_eq!(
        w.get("/api/v1/profiles/extra.0999").await["id"],
        "extra.0999"
    );
    assert_eq!(
        w.get(&format!("/api/v1/resources/{resource}")).await["profile_id"],
        "fixture.assigned"
    );
    let changed = execute(
        &w,
        "resource",
        &resource,
        "profile.assign",
        json!({"profile_id":"fixture.assigned"}),
    )
    .await;
    assert_eq!(changed["status"], "succeeded");
    w.restart().await;
    let restored = w.get(&format!("/api/v1/resources/{resource}")).await;
    assert_eq!(
        restored["components"][0]["id"],
        source["components"][0]["id"]
    );
    let (_, switch) = w.component().await;
    assert_eq!(
        execute(&w, "component", &switch, "switch.toggle", json!({})).await["status"],
        "succeeded"
    );
}

#[tokio::test]
async fn corrupt_catalog_startup_preserves_inventory_and_existing_output() {
    let mut w = World::start(false).await;
    let resource = w.get("/api/v1/resources").await;
    let path = w.dir.path().join("catalog.cbor");
    Catalog::builtin().save(&path).unwrap();
    let valid = std::fs::read(&path).unwrap();
    w.daemon.take();
    let database = rusqlite::Connection::open(w.dir.path().join("data/zeesm.sqlite")).unwrap();
    let before: String = database
        .query_row("SELECT json_group_object(name, json(value)) FROM (SELECT substr(section,2) AS name, body AS value FROM inventory_entries WHERE section LIKE '=%' UNION ALL SELECT section, json_group_object(key, json(body)) FROM inventory_entries WHERE section NOT LIKE '=%' GROUP BY section)", [], |r| r.get(0))
        .unwrap();
    let config = std::fs::read_to_string(&w.config).unwrap();
    std::fs::write(
        &w.config,
        format!("development_catalog={:?}\n{config}", path.to_string_lossy()),
    )
    .unwrap();
    for damaged in [vec![0x9b, 255, 255, 255, 255, 255, 255, 255, 255], {
        let mut v = valid.clone();
        *v.last_mut().unwrap() ^= 1;
        v
    }] {
        std::fs::write(&path, &damaged).unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_zeesm"))
            .args(["serve", "--config"])
            .arg(&w.config)
            .output()
            .unwrap();
        assert!(!output.status.success());
        let after: String = database
            .query_row("SELECT json_group_object(name, json(value)) FROM (SELECT substr(section,2) AS name, body AS value FROM inventory_entries WHERE section LIKE '=%' UNION ALL SELECT section, json_group_object(key, json(body)) FROM inventory_entries WHERE section NOT LIKE '=%' GROUP BY section)", [], |r| r.get(0))
            .unwrap();
        assert_eq!(before, after);
        assert_eq!(std::fs::read(&path).unwrap(), damaged);
    }
    std::fs::write(&path, valid).unwrap();
    w.restart().await;
    let restored = w.get("/api/v1/resources").await;
    for before in resource["items"].as_array().unwrap() {
        assert!(
            restored["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|after| after["id"] == before["id"]
                    && after["components"] == before["components"])
        );
    }
}

#[tokio::test]
async fn catalog_working_set_rejects_assignment_without_mutation_and_recovers_after_release() {
    let mut w = World::start_fixture(false, 0, 800).await;
    let original = mixed_workload_tests::all(&w, "resources").await;
    let mut profiles = Catalog::builtin().profiles;
    let mut identities = std::collections::BTreeMap::new();
    for (i, resource) in original.iter().enumerate() {
        let mut p = profiles
            .iter()
            .find(|p| p.id == resource["profile_id"].as_str().unwrap())
            .unwrap()
            .clone();
        let ordinary = p.id.clone();
        p.id = format!("fixture.heavy.{i}");
        p.matches[0].model = Some(resource["model"].as_str().unwrap().into());
        // Extra valid alternatives make each execution plan own meaningful
        // memory while every device still has an independent exact model.
        let mut extra = p.matches[0].clone();
        extra.manufacturer = Some("x".repeat(512));
        p.matches.extend(std::iter::repeat_n(extra, 63));
        p.description = "d".repeat(256);
        identities.insert(
            resource["id"].as_str().unwrap().to_owned(),
            (p.id.clone(), ordinary),
        );
        profiles.push(p);
    }
    let path = w.dir.path().join("catalog.cbor");
    Catalog::new(profiles).unwrap().save(&path).unwrap();
    let config = std::fs::read_to_string(&w.config).unwrap();
    std::fs::write(
        &w.config,
        format!("development_catalog={:?}\n{config}", path.to_string_lossy()),
    )
    .unwrap();
    w.restart().await;
    let resources = mixed_workload_tests::all(&w, "resources").await;
    assert_eq!(resources.len(), original.len());
    let full = resources
        .iter()
        .filter(|r| {
            r["profile_id"]
                .as_str()
                .unwrap()
                .starts_with("fixture.heavy.")
        })
        .collect::<Vec<_>>();
    assert!(
        !full.is_empty() && full.len() < original.len(),
        "active plans must be bounded: {}",
        full.len()
    );
    let denied = resources
        .iter()
        .find(|r| r["profile_id"] == "unresolved")
        .unwrap();
    let denied_id = denied["id"].as_str().unwrap();
    let mut attempt = request(
        "resource",
        denied_id,
        "profile.assign",
        json!({"profile_id":identities[denied_id].0}),
    );
    attempt["expected_revision"] = denied["revision"].clone();
    let response = w.submit(&attempt).await;
    assert_eq!(response.status(), 429);
    assert_eq!(
        response.json::<Value>().await.unwrap()["code"],
        "resource_limit"
    );
    assert_eq!(
        w.get(&format!("/api/v1/resources/{denied_id}")).await,
        *denied
    );
    // Releasing one unique heavy plan returns capacity, without a daemon restart.
    let released_id = full[0]["id"].as_str().unwrap();
    assert_eq!(
        execute(
            &w,
            "resource",
            released_id,
            "profile.assign",
            json!({"profile_id":identities[released_id].1})
        )
        .await["status"],
        "succeeded"
    );
    assert_eq!(
        execute(
            &w,
            "resource",
            denied_id,
            "profile.assign",
            json!({"profile_id":identities[denied_id].0})
        )
        .await["status"],
        "succeeded"
    );
    let resolved = w.get(&format!("/api/v1/resources/{denied_id}")).await;
    let component = resolved["components"][0]["id"].as_str().unwrap();
    assert_eq!(
        execute(&w, "component", component, "device.read", json!({})).await["status"],
        "succeeded"
    );
}
