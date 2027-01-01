use super::*;

async fn reading(w: &World, resource: &Value) -> Value {
    w.get(&format!(
        "/api/v1/resources/{}/state",
        resource["id"].as_str().unwrap()
    ))
    .await["items"][0]["observation"]["value"]
        .clone()
}

#[tokio::test]
async fn shared_profile_plans_keep_device_interpretation_and_assignment_independent_across_restart()
{
    let mut w = World::start_fixture(false, 0, 250).await;
    let mut catalog = zeesm::profiles::Catalog::builtin();
    let mut special =
        zeesm::profiles::Profile::parse(include_str!("../../profiles/standard-temperature.toml"))
            .unwrap();
    special.id = "fixture.scaled".into();
    special.matches[0].manufacturer = Some("zeesm emulator".into());
    special.matches[0].model = Some("Emulated temperature".into());
    special.mappings[0].numerator = Some(2);
    special.mappings[0].denominator = Some(1);
    catalog.profiles.push(special);
    let catalog_path = w.dir.path().join("profiles.cbor");
    zeesm::profiles::Catalog::new(catalog.profiles)
        .unwrap()
        .save(&catalog_path)
        .unwrap();
    let config = std::fs::read_to_string(&w.config).unwrap();
    std::fs::write(
        &w.config,
        format!(
            "development_catalog={:?}\n{config}",
            catalog_path.to_string_lossy()
        ),
    )
    .unwrap();
    w.restart().await;
    let resources = mixed_workload_tests::all(&w, "resources").await;
    assert_eq!(resources.len(), 250);
    let selected = resources
        .iter()
        .find(|r| r["profile_id"] == "fixture.scaled")
        .unwrap();
    let others = resources
        .iter()
        .filter(|r| r["profile_id"] == "standard.temperature")
        .take(3)
        .collect::<Vec<_>>();
    assert_eq!(others.len(), 3);
    assert_eq!(reading(&w, selected).await, 43.0);
    for resource in &others {
        assert_eq!(reading(&w, resource).await, 21.5);
    }
    let resource_id = selected["id"].as_str().unwrap();
    let component_id = selected["components"][0]["id"].as_str().unwrap();
    assert_eq!(
        execute(
            &w,
            "resource",
            resource_id,
            "profile.assign",
            json!({"profile_id":"standard.temperature"})
        )
        .await["status"],
        "succeeded"
    );
    assert!(reading(&w, selected).await.is_null());
    assert_eq!(
        execute(&w, "component", component_id, "device.read", json!({})).await["status"],
        "succeeded"
    );
    assert_eq!(reading(&w, selected).await, 21.5);
    for resource in &others {
        assert_eq!(reading(&w, resource).await, 21.5);
    }
    w.restart().await;
    assert_eq!(reading(&w, selected).await, 21.5);
    assert_eq!(
        execute(&w, "resource", resource_id, "profile.clear", json!({})).await["status"],
        "succeeded"
    );
    assert_eq!(
        execute(&w, "component", component_id, "device.read", json!({})).await["status"],
        "succeeded"
    );
    assert_eq!(reading(&w, selected).await, 43.0);
    w.restart().await;
    let restored = w.get(&format!("/api/v1/resources/{resource_id}")).await;
    assert_eq!(restored["components"], selected["components"]);
    assert_eq!(reading(&w, selected).await, 43.0);
    for resource in &others {
        assert_eq!(reading(&w, resource).await, 21.5);
    }
}
