//! The configuration activation fault matrix: the daemon is killed at each defined point of
//! a restart activation and of a live activation, and the first start after a restart
//! activation fails once. Each restart must recover to one consistent outcome.
use super::*;

/// The daemon aborted by its debug-build fault point; waits for the process to end.
pub(crate) async fn crashed(w: &mut World) {
    let daemon = &mut w.daemon.as_mut().expect("daemon running").0;
    for _ in 0..600 {
        if let Some(status) = daemon.try_wait().unwrap() {
            assert!(!status.success(), "the daemon exited normally: {status}");
            #[cfg(unix)]
            {
                use std::os::unix::process::ExitStatusExt;
                assert_eq!(
                    status.signal(),
                    Some(6),
                    "the daemon did not abort: {status}"
                );
            }
            w.daemon = None;
            return;
        }
        tokio::time::sleep(Wait::from_millis(50)).await;
    }
    panic!("the daemon did not reach its fault point within 30 seconds");
}
/// Restart with `point` armed, so the next operation that reaches it ends the process.
pub(crate) async fn arm(w: &mut World, point: &str) {
    w.env.retain(|(name, _)| name != "ZEESM_TEST_FAULT");
    w.env.push(("ZEESM_TEST_FAULT".into(), point.into()));
    w.restart().await;
}
/// Restart without a fault point, as after power returns.
pub(crate) async fn recover(w: &mut World) {
    w.env.retain(|(name, _)| name != "ZEESM_TEST_FAULT");
    w.restart().await;
}
fn intents(w: &World) -> i64 {
    rusqlite::Connection::open(w.dir.path().join("data/zeesm.sqlite"))
        .unwrap()
        .query_row("SELECT count(*) FROM configuration_activation", [], |r| {
            r.get(0)
        })
        .unwrap()
}
async fn switch_works(w: &World) {
    let (_, component) = w.component().await;
    assert_eq!(
        execute(w, "component", &component, "switch.set", json!({"on":true})).await["status"],
        "succeeded"
    );
}

#[tokio::test]
async fn restart_activation_recovers_the_committed_settings_after_a_crash_at_every_step() {
    let mut w = World::start(false).await;
    for (round, point) in [
        "configuration.committed",
        "configuration.source_replaced",
        "configuration.restarting",
        "configuration.started",
        "configuration.finished",
    ]
    .into_iter()
    .enumerate()
    {
        // A different catalog each round, so each application restarts the runtime.
        let path = w.dir.path().join(format!("catalog-{round}.cbor"));
        scaled(&path, round as i64 + 2);
        let expected = hex::encode(Catalog::load(&path).unwrap().fingerprint());
        arm(&mut w, point).await;
        let (current, mut config) = candidate(&w).await;
        config.development_catalog = Some(path.clone());
        let body = application(&config, &current["revision"]);
        let receipt = accepted(&w, &body).await;
        crashed(&mut w).await;
        recover(&mut w).await;
        let id = receipt["operation_id"].as_str().unwrap();
        let op = outcome(&w, id).await;
        assert_eq!(op["status"], "succeeded", "{point}: {op}");
        assert_eq!(op["result"]["catalog_fingerprint"], expected, "{point}");
        assert_eq!(op["result"]["file_reconciled"], true, "{point}: {op}");
        let after = w.get("/api/v1/configuration").await;
        assert_eq!(
            after["revision"].as_str().unwrap().parse::<u64>().unwrap(),
            current["revision"]
                .as_str()
                .unwrap()
                .parse::<u64>()
                .unwrap()
                + 1,
            "{point}"
        );
        assert_eq!(
            zeesm::config::Config::load(&w.config)
                .unwrap()
                .development_catalog,
            Some(path.clone()),
            "{point}: the source file holds the committed settings"
        );
        assert_eq!(intents(&w), 0, "{point}: the activation intent is finished");
        // A retry of the same request finds the original operation.
        assert_eq!(
            accepted(&w, &body).await["operation_id"],
            receipt["operation_id"],
            "{point}"
        );
        switch_works(&w).await;
    }
}

#[tokio::test]
async fn live_activation_recovers_the_committed_settings_after_a_crash_at_every_step() {
    let mut w = World::start(false).await;
    for point in [
        "configuration.committed",
        "configuration.source_replaced",
        "configuration.finished",
    ] {
        arm(&mut w, point).await;
        let (current, mut config) = candidate(&w).await;
        config.networks[0].name = format!("After {point}");
        let receipt = accepted(&w, &application(&config, &current["revision"])).await;
        crashed(&mut w).await;
        recover(&mut w).await;
        let op = outcome(&w, receipt["operation_id"].as_str().unwrap()).await;
        assert_eq!(op["status"], "succeeded", "{point}: {op}");
        assert_eq!(
            w.get(&format!("/api/v1/networks/{NETWORK}")).await["name"],
            format!("After {point}")
        );
        assert_eq!(
            zeesm::config::Config::load(&w.config).unwrap().networks[0].name,
            format!("After {point}")
        );
        assert_eq!(intents(&w), 0, "{point}");
        switch_works(&w).await;
    }
}

#[tokio::test]
async fn a_catalog_corrupted_while_the_daemon_was_down_rolls_the_activation_back() {
    let mut w = World::start(false).await;
    let path = w.dir.path().join("catalog.cbor");
    scaled(&path, 2);
    arm(&mut w, "configuration.committed").await;
    let (current, mut config) = candidate(&w).await;
    config.development_catalog = Some(path.clone());
    let receipt = accepted(&w, &application(&config, &current["revision"])).await;
    crashed(&mut w).await;
    // The committed catalog is damaged before power returns.
    let mut bytes = std::fs::read(&path).unwrap();
    let middle = bytes.len() / 2;
    bytes[middle] ^= 0xff;
    bytes.truncate(middle + 16);
    std::fs::write(&path, bytes).unwrap();
    recover(&mut w).await;
    let op = outcome(&w, receipt["operation_id"].as_str().unwrap()).await;
    assert_eq!(op["status"], "failed", "{op}");
    assert_eq!(op["error"]["code"], "configuration_startup_failed");
    let after = w.get("/api/v1/configuration").await;
    assert!(after["configuration"]["development_catalog"].is_null());
    assert!(
        zeesm::config::Config::load(&w.config)
            .unwrap()
            .development_catalog
            .is_none()
    );
    assert_eq!(intents(&w), 0);
    switch_works(&w).await;
}

#[tokio::test]
async fn a_failed_first_start_after_activation_rolls_back_to_the_previous_settings() {
    let mut w = World::start(false).await;
    let path = w.dir.path().join("catalog.cbor");
    scaled(&path, 3);
    arm(&mut w, "configuration.start").await;
    let (current, mut config) = candidate(&w).await;
    config.development_catalog = Some(path);
    let receipt = accepted(&w, &application(&config, &current["revision"])).await;
    // The new settings fail to start once; the daemon restores and restarts the previous
    // ones without leaving the process.
    let op = outcome(&w, receipt["operation_id"].as_str().unwrap()).await;
    assert_eq!(op["status"], "failed", "{op}");
    assert_eq!(op["error"]["code"], "configuration_startup_failed");
    assert_eq!(
        op["result"]["catalog_fingerprint"],
        hex::encode(Catalog::builtin().fingerprint()),
        "{op}"
    );
    assert!(w.daemon.as_mut().unwrap().0.try_wait().unwrap().is_none());
    let after = w.get("/api/v1/configuration").await;
    assert!(
        after["revision"].as_str().unwrap().parse::<u64>().unwrap()
            > current["revision"]
                .as_str()
                .unwrap()
                .parse::<u64>()
                .unwrap(),
        "revisions stay monotonic across a rollback"
    );
    assert!(after["configuration"]["development_catalog"].is_null());
    assert!(
        zeesm::config::Config::load(&w.config)
            .unwrap()
            .development_catalog
            .is_none(),
        "the source file holds the previous settings again"
    );
    assert_eq!(intents(&w), 0);
    switch_works(&w).await;
    // The outcome is final across a restart, and a new request applies the settings.
    recover(&mut w).await;
    assert_eq!(
        outcome(&w, receipt["operation_id"].as_str().unwrap()).await["status"],
        "failed"
    );
    let (current, mut config) = candidate(&w).await;
    config.development_catalog = Some(w.dir.path().join("catalog.cbor"));
    let receipt = accepted(&w, &application(&config, &current["revision"])).await;
    assert_eq!(
        outcome(&w, receipt["operation_id"].as_str().unwrap()).await["status"],
        "succeeded"
    );
}

/// The daemon crashed between committing a change and writing its configuration file, and
/// is started again with the configuration file at another path: the change is rolled back
/// and that file's settings are used, instead of refusing to start.
#[tokio::test]
async fn a_change_saved_for_another_configuration_file_is_rolled_back_at_startup() {
    let mut w = World::start(false).await;
    arm(&mut w, "configuration.committed").await;
    let (current, mut config) = candidate(&w).await;
    config.networks[0].name = "Saved to the old path".into();
    let receipt = accepted(&w, &application(&config, &current["revision"])).await;
    crashed(&mut w).await;
    let moved = w.dir.path().join("moved.toml");
    std::fs::copy(&w.config, &moved).unwrap();
    let old = std::mem::replace(&mut w.config, moved);
    recover(&mut w).await;
    let op = outcome(&w, receipt["operation_id"].as_str().unwrap()).await;
    assert_eq!(op["status"], "failed", "{op}");
    assert_eq!(op["error"]["code"], "configuration_source_changed", "{op}");
    assert_eq!(op["result"]["file_reconciled"], false, "{op}");
    assert_eq!(intents(&w), 0);
    assert_eq!(
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["name"],
        "Test network"
    );
    switch_works(&w).await;
    // Settings save again, to the file the gateway now runs with.
    let (current, mut config) = candidate(&w).await;
    config.networks[0].name = "Saved to the new path".into();
    let receipt = accepted(&w, &application(&config, &current["revision"])).await;
    let op = outcome(&w, receipt["operation_id"].as_str().unwrap()).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    assert_eq!(
        zeesm::config::Config::load(&w.config).unwrap().networks[0].name,
        "Saved to the new path"
    );
    assert_eq!(
        zeesm::config::Config::load(&old).unwrap().networks[0].name,
        "Test network",
        "the earlier file is left as it was"
    );
}

/// The committed change cannot be written to the configuration file when the daemon starts
/// again: it is rolled back with a plain error and the gateway starts with the file's
/// settings, instead of refusing to start.
#[tokio::test]
async fn a_change_the_configuration_file_cannot_take_at_startup_is_rolled_back() {
    use sha2::Digest;
    let mut w = World::start(false).await;
    arm(&mut w, "configuration.committed").await;
    let (current, mut config) = candidate(&w).await;
    config.networks[0].name = "Never written".into();
    let receipt = accepted(&w, &application(&config, &current["revision"])).await;
    crashed(&mut w).await;
    // The replacement's temporary file cannot be created beside the source.
    let source = std::fs::canonicalize(&w.config).unwrap();
    let blocked = source.parent().unwrap().join(format!(
        ".zeesm-configuration-{}.tmp",
        hex::encode(sha2::Sha256::digest(source.to_str().unwrap().as_bytes()))
    ));
    std::fs::create_dir(&blocked).unwrap();
    recover(&mut w).await;
    let op = outcome(&w, receipt["operation_id"].as_str().unwrap()).await;
    assert_eq!(op["status"], "failed", "{op}");
    assert_eq!(op["error"]["code"], "configuration_file_failed", "{op}");
    assert_eq!(op["error"]["cause"], "write_failed", "{op}");
    assert_eq!(intents(&w), 0);
    assert_eq!(
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["name"],
        "Test network"
    );
    assert_eq!(
        zeesm::config::Config::load(&w.config).unwrap().networks[0].name,
        "Test network"
    );
    switch_works(&w).await;
    std::fs::remove_dir(&blocked).unwrap();
    let (current, mut config) = candidate(&w).await;
    config.networks[0].name = "Written now".into();
    let receipt = accepted(&w, &application(&config, &current["revision"])).await;
    assert_eq!(
        outcome(&w, receipt["operation_id"].as_str().unwrap()).await["status"],
        "succeeded"
    );
    assert_eq!(
        zeesm::config::Config::load(&w.config).unwrap().networks[0].name,
        "Written now"
    );
}
