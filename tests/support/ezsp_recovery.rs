use super::*;
use zeesm::backup_native_ember::Native;

fn radio_port(w: &World) -> u16 {
    let config = std::fs::read_to_string(&w.config).unwrap();
    let start = config.find("tcp:127.0.0.1:").unwrap() + "tcp:127.0.0.1:".len();
    config[start..].split('"').next().unwrap().parse().unwrap()
}
/// Stop the current radio before its replacement starts on the same port; replacing the
/// handle alone would start the new emulator before the old one releases the listener.
fn stop_radio(w: &mut World) {
    let _ = w._radio.0.kill();
    let _ = w._radio.0.wait();
}
/// Replace the source radio with a blank NCP on the same transport, auditing security writes.
fn replace_with_blank(w: &mut World, version: &str, mode: &str) -> PathBuf {
    replace_with_blank_using(w, version, mode, &[])
}
/// As above, with further emulator arguments.
fn replace_with_blank_using(w: &mut World, version: &str, mode: &str, extra: &[&str]) -> PathBuf {
    let audit = w
        ._dir
        .path()
        .join(format!("restore-audit-{}", Uuid::new_v4()));
    let port = radio_port(w);
    stop_radio(w);
    w._radio = Process(
        Command::new(env!("CARGO_BIN_EXE_zeesm-ezsp-emulator"))
            .args(["--listen", &format!("127.0.0.1:{port}"), "--fragment"])
            .args(["--no-network", "--protocol-version", version])
            .args(["--restore-mode", mode, "--restore-audit"])
            .arg(&audit)
            .args(extra)
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap(),
    );
    audit
}
fn audit(path: &PathBuf) -> Vec<String> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}
fn checkpoint(w: &World, slot: u8) -> (Value, Native) {
    let db = rusqlite::Connection::open(w._dir.path().join("data/zeesm.sqlite")).unwrap();
    let (metadata, body): (String, Vec<u8>) = db
        .query_row(
            "SELECT metadata, body FROM coordinator_checkpoints WHERE slot=?1",
            [slot],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    (
        serde_json::from_str(&metadata).unwrap(),
        Native::read(&mut body.as_slice()).unwrap(),
    )
}
async fn wait_radio(w: &World) {
    let port = radio_port(w);
    // A replacement emulator can take several seconds to listen on a loaded host.
    for _ in 0..1500 {
        if tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .is_ok()
        {
            return;
        }
        tokio::time::sleep(Wait::from_millis(20)).await;
    }
    panic!("replacement radio did not listen");
}
async fn recover(w: &World) -> Value {
    let mut body = request("network", NETWORK, "network.recover", json!({}));
    body["expected_revision"] =
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["revision"].clone();
    body["timeout_ms"] = json!(30000);
    let receipt = w.submit(&body).await;
    w.complete(receipt["operation_id"].as_str().unwrap()).await
}
async fn stop_with_bound(w: &World) -> Native {
    assert_eq!(
        power_control(w, "network.stop").await["status"],
        "succeeded"
    );
    let (metadata, native) = checkpoint(w, 0);
    assert_eq!(metadata["restorable"], true, "{metadata}");
    let bound = native.extra.counter_bound.expect("measured counter bound");
    assert!(bound.network > native.coordinator.network_key.frame_counter);
    assert!(bound.aps > native.extra.aps_frame_counter);
    native
}

#[tokio::test]
async fn ember_recovery_restores_blank_radio_with_measured_counter_bound() {
    for version in ["13", "14", "16", "17", "18", "19"] {
        let mut w = World::start_backend(false, &["--protocol-version", version], "ember").await;
        let resources = w.get("/api/v1/resources").await;
        let output = component(&resources["items"][0], "output").to_owned();
        let source = stop_with_bound(&w).await;
        let bound = source.extra.counter_bound.unwrap();
        let audit_path = replace_with_blank(&mut w, version, "normal");
        wait_radio(&w).await;
        let op = recover(&w).await;
        assert_eq!(op["status"], "succeeded", "version {version}: {op}");
        assert_eq!(op["result"]["security_state_verified"], true);
        let writes = audit(&audit_path);
        assert_eq!(
            writes.iter().filter(|w| *w == "0068").count(),
            1,
            "{writes:?}"
        );
        assert_eq!(
            writes.iter().filter(|w| *w == "001e").count(),
            1,
            "{writes:?}"
        );
        // The formed target used counters above the bound; neither generation stays restorable.
        let (current, restored) = checkpoint(&w, 0);
        assert_eq!(current["restorable"], false);
        assert_eq!(checkpoint(&w, 1).0["restorable"], false);
        assert!(restored.coordinator.network_key.frame_counter >= bound.network);
        assert!(restored.extra.aps_frame_counter >= bound.aps);
        assert!(
            source
                .coordinator
                .network_key
                .key
                .same(&restored.coordinator.network_key.key)
        );
        assert_eq!(
            restored.coordinator.identity(),
            source.coordinator.identity()
        );
        let start = power_control(&w, "network.start").await;
        assert_eq!(start["status"], "succeeded", "version {version}: {start}");
        assert_eq!(
            w.execute("component", &output, "switch.set", json!({"on":true}))
                .await["status"],
            "succeeded"
        );
    }
}

#[tokio::test]
async fn ember_automatic_start_restores_blank_radio_and_manual_policy_refuses() {
    let mut w = World::start_backend(false, &[], "ember").await;
    stop_with_bound(&w).await;
    // Manual policy: autostart inspects but never writes a replacement radio.
    let config = std::fs::read_to_string(&w.config).unwrap();
    std::fs::write(
        &w.config,
        config.replace(
            "mode=\"attach\"\n",
            "mode=\"attach\"\nrecovery=\"manual\"\n",
        ),
    )
    .unwrap();
    let audit_path = replace_with_blank(&mut w, "19", "normal");
    wait_radio(&w).await;
    restart_api(&mut w).await;
    start_and_settle(&w).await;
    let n = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
    assert_ne!(n["state"], "ready", "{n}");
    assert!(audit(&audit_path).is_empty());
    std::fs::write(&w.config, config).unwrap();
    restart_api(&mut w).await;
    for _ in 0..300 {
        if w.get(&format!("/api/v1/networks/{NETWORK}")).await["state"] == "ready" {
            break;
        }
        tokio::time::sleep(Wait::from_millis(100)).await;
    }
    assert_eq!(
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["state"],
        "ready"
    );
    assert_eq!(
        audit(&audit_path).iter().filter(|w| *w == "0068").count(),
        1
    );
}

#[tokio::test]
async fn ember_recovery_reconciles_lost_readback_without_rewriting() {
    let mut w = World::start_backend(false, &[], "ember").await;
    stop_with_bound(&w).await;
    let audit_path = replace_with_blank(&mut w, "19", "lost-readback");
    wait_radio(&w).await;
    let op = recover(&w).await;
    assert_eq!(op["status"], "unknown", "{op}");
    assert_eq!(op["error"]["code"], "restore_unresolved");
    assert_eq!(op["error"]["cause"], "coordinator_restore_uncertain");
    // Under the default policy, autostart reconciles the pinned intent by readback, then attaches.
    w.restart_without_discovery().await;
    let mut state = Value::Null;
    for _ in 0..300 {
        state = w.get(&format!("/api/v1/networks/{NETWORK}")).await["state"].clone();
        if state == "ready" {
            break;
        }
        tokio::time::sleep(Wait::from_millis(100)).await;
    }
    assert_eq!(state, "ready");
    let (metadata, restored) = checkpoint(&w, 0);
    assert_eq!(metadata["restorable"], false);
    assert!(restored.extra.counter_bound.is_none());
    let writes = audit(&audit_path);
    assert_eq!(
        writes.iter().filter(|w| *w == "0068").count(),
        1,
        "{writes:?}"
    );
    assert_eq!(
        writes.iter().filter(|w| *w == "001e").count(),
        1,
        "{writes:?}"
    );
}

fn restores(w: &World) -> i64 {
    let db = rusqlite::Connection::open(w._dir.path().join("data/zeesm.sqlite")).unwrap();
    db.query_row("SELECT count(*) FROM coordinator_restores", [], |r| {
        r.get(0)
    })
    .unwrap()
}
/// Apply a configuration that renames the network.
async fn rename(w: &World, name: &str) -> Value {
    let current = w.get("/api/v1/configuration").await;
    let mut config: zeesm::config::Config =
        toml::from_str(current["document"].as_str().unwrap()).unwrap();
    config.networks[0].name = name.into();
    let mut body = request(
        "service",
        "daemon",
        "configuration.apply",
        json!({"document":toml::to_string(&config).unwrap()}),
    );
    body["expected_revision"] = current["revision"].clone();
    body["timeout_ms"] = json!(30000);
    run(w, &body).await
}
async fn configured_name(w: &World) -> String {
    let current = w.get("/api/v1/configuration").await;
    let config: zeesm::config::Config =
        toml::from_str(current["document"].as_str().unwrap()).unwrap();
    config.networks[0].name.clone()
}

/// A restore whose writer refuses the radio in its read-only checks wrote nothing: recovery
/// fails with the reason and releases its journal, so the network's settings change again and
/// Start tries the restore afresh. A writer that fails after it began writing leaves the
/// restore unresolved, and a configuration changing the network is refused with that reason.
#[tokio::test]
async fn ember_restore_refused_before_writing_frees_the_network_but_a_partial_write_holds_it() {
    let mut w = World::start_backend(false, &[], "ember").await;
    stop_with_bound(&w).await;
    // The replacement radio's outgoing counters are ahead of the checkpoint's bound.
    let audit_path = replace_with_blank(&mut w, "19", "ahead-counters");
    wait_radio(&w).await;
    let op = recover(&w).await;
    assert_eq!(op["status"], "failed", "{op}");
    assert_eq!(op["error"]["code"], "restore_incompatible", "{op}");
    let message = op["error"]["message"].as_str().unwrap();
    assert!(
        message.contains("outgoing counters exceed the restore floor")
            && message.ends_with("Nothing was written."),
        "{op}"
    );
    assert!(op["error"]["cause"].is_null(), "{op}");
    assert!(audit(&audit_path).is_empty());
    assert_eq!(restores(&w), 0);
    let n = network(&w).await;
    assert!(n["lifecycle_operation"].is_null(), "{n}");
    assert!(n["error"].is_null(), "{n}");
    assert_eq!(checkpoint(&w, 0).0["restorable"], true);
    let renamed = rename(&w, "Ember fixture after a refused restore").await;
    assert_eq!(renamed["status"], "succeeded", "{renamed}");
    assert_eq!(
        configured_name(&w).await,
        "Ember fixture after a refused restore"
    );
    // Start restores the blank radio by itself under the default policy, which the radio
    // refuses again before anything is written: the network stays free.
    let started = run(&w, &network_request(&w, "network.start", json!({})).await).await;
    assert_eq!(started["status"], "failed", "{started}");
    assert_eq!(
        started["error"]["code"], "restore_incompatible",
        "{started}"
    );
    let operations = w.get("/api/v1/operations?limit=50").await;
    let automatic = operations["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["action"] == "network.recover" && o["operation_id"] != op["operation_id"])
        .cloned()
        .unwrap_or_else(|| panic!("no automatic restore: {operations}"));
    assert_eq!(automatic["status"], "failed", "{automatic}");
    assert_eq!(
        automatic["error"]["code"], "restore_incompatible",
        "{automatic}"
    );
    assert!(audit(&audit_path).is_empty());
    assert_eq!(restores(&w), 0);
    assert!(network(&w).await["lifecycle_operation"].is_null());

    // This radio rejects a link key after the network key was written.
    let audit_path = replace_with_blank(&mut w, "19", "reject-key");
    wait_radio(&w).await;
    let op = recover(&w).await;
    assert_eq!(op["status"], "unknown", "{op}");
    assert_eq!(op["error"]["code"], "restore_unresolved", "{op}");
    assert_eq!(
        op["error"]["cause"], "coordinator_restore_uncertain",
        "{op}"
    );
    assert!(audit(&audit_path).iter().any(|w| w == "0068"));
    assert_eq!(restores(&w), 1);
    assert_eq!(network(&w).await["lifecycle_operation"], op["operation_id"]);
    // The network's settings stay editable while the restore is unresolved; the restore stays
    // pending, and Start still waits for its check.
    let renamed = rename(&w, "Ember fixture during an unresolved restore").await;
    assert_eq!(renamed["status"], "succeeded", "{renamed}");
    assert_eq!(
        configured_name(&w).await,
        "Ember fixture during an unresolved restore"
    );
    assert_eq!(restores(&w), 1);
    assert_eq!(network(&w).await["lifecycle_operation"], op["operation_id"]);
}

/// The outgoing counters each networking start of the emulated radio used, as its counter log
/// records them: NWK from (inclusive) and to (exclusive), then APS from and to.
fn used_counters(log: &std::path::Path) -> Vec<[u32; 4]> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .map(|line| {
            let values: Vec<u32> = line.split(' ').map(|v| v.parse().unwrap()).collect();
            [values[0], values[1], values[2], values[3]]
        })
        .collect()
}
/// What the pinned intent of the network's unfinished restore records about its attempts.
fn recorded_attempts(w: &World) -> Value {
    let db = rusqlite::Connection::open(w._dir.path().join("data/zeesm.sqlite")).unwrap();
    let metadata: String = db
        .query_row("SELECT metadata FROM coordinator_restores", [], |r| {
            r.get(0)
        })
        .unwrap();
    serde_json::from_str::<Value>(&metadata).unwrap()["attempts"].clone()
}

/// A restore whose write formed the network and then failed its readback has used counters
/// above the checkpoint's bound, and the radio kept its network running. Recovery stops it and
/// records limits measured above them with the pinned intent; once the radio is erased, the
/// retry starts above every counter that attempt used, so none is used twice under the
/// network key, as a retry from the checkpoint's own bound would.
#[tokio::test]
async fn ember_recovery_retry_after_a_failed_readback_starts_above_the_counters_it_used() {
    let mut w = World::start_backend(false, &[], "ember").await;
    let source = stop_with_bound(&w).await;
    let bound = source.extra.counter_bound.unwrap();
    let log = w._dir.path().join("counters");
    let log_arg = log.to_str().unwrap().to_owned();
    replace_with_blank_using(
        &mut w,
        "19",
        "normal",
        &[
            "--traffic",
            "3000",
            "--readback-faults",
            "1",
            "--counter-log",
            &log_arg,
        ],
    );
    wait_radio(&w).await;
    let failed = recover(&w).await;
    assert_eq!(failed["status"], "unknown", "{failed}");
    assert_eq!(failed["error"]["code"], "restore_unresolved");
    assert_eq!(failed["error"]["cause"], "coordinator_restore_uncertain");
    // The formation and the readback's own start each sent traffic.
    let first = used_counters(&log);
    assert_eq!(first.len(), 2, "{first:?}");
    let network_end = first.iter().map(|u| u[1]).max().unwrap();
    let aps_end = first.iter().map(|u| u[3]).max().unwrap();
    assert!(network_end > bound.network && aps_end > bound.aps);
    // Measured once the radio stopped: no running attempt is left to add time for.
    let attempts = recorded_attempts(&w);
    assert!(attempts["running_since"].is_null(), "{attempts}");
    assert!(
        attempts["counters"]["network"].as_u64().unwrap() > u64::from(network_end)
            && attempts["counters"]["aps"].as_u64().unwrap() > u64::from(aps_end),
        "{attempts} {first:?}"
    );
    // The radio is erased, as a reflash with NVM erase leaves it.
    let port = radio_port(&w);
    let radio: zeesm::config::NetworkConfig =
        serde_json::from_value(json!({"id":NETWORK,"name":"radio",
        "backend":"ember","transport":format!("tcp:127.0.0.1:{port}"),"mode":"attach"}))
        .unwrap();
    zeesm::backends::ezsp_backup::formation::erase(
        &radio,
        tokio::time::Instant::now() + Wait::from_secs(15),
    )
    .await
    .unwrap_or_else(|e| panic!("{e:#}"));
    let retried = recover(&w).await;
    assert_eq!(retried["status"], "succeeded", "{retried}");
    assert_eq!(
        retried["result"]["restored_operation_id"], failed["operation_id"],
        "{retried}"
    );
    let retry = used_counters(&log)[2..].to_vec();
    assert_eq!(retry.len(), 2, "{retry:?}");
    for u in &retry {
        assert!(
            u[0] >= network_end && u[2] >= aps_end,
            "the retry used a counter the failed attempt used: {u:?} after {first:?}"
        );
    }
    let (_, restored) = checkpoint(&w, 0);
    assert!(restored.coordinator.network_key.frame_counter >= network_end);
    let start = power_control(&w, "network.start").await;
    assert_eq!(start["status"], "succeeded", "{start}");
}

/// Submits `network.recover` and returns its receipt. Work the gateway is finishing (the stop's
/// checkpoint, or startup after a restart) may hold the network for a moment with 409
/// `network_maintenance` and a retry hint; the request is sent again then, as a client does.
async fn recover_admitted(w: &World) -> Value {
    let admitted = tokio::time::Instant::now();
    loop {
        let mut body = request("network", NETWORK, "network.recover", json!({}));
        body["expected_revision"] =
            w.get(&format!("/api/v1/networks/{NETWORK}")).await["revision"].clone();
        body["timeout_ms"] = json!(30000);
        let response = w
            .client
            .post(format!("{}/api/v1/operations", w.url))
            .bearer_auth(&w.token)
            .json(&body)
            .send()
            .await
            .unwrap();
        let status = response.status().as_u16();
        let value: Value = response.json().await.unwrap();
        if status == 202 {
            assert!(value["operation_id"].is_string(), "{value}");
            return value;
        }
        assert!(
            status == 409
                && value["code"] == "network_maintenance"
                && admitted.elapsed() < Wait::from_secs(10),
            "{status} {value}"
        );
        tokio::time::sleep(Wait::from_millis(200)).await;
    }
}

/// A restore whose daemon ends mid-write (a kill or a power cut after the radio formed the
/// network and transmitted) leaves its attempt running in the pinned intent: nothing measured
/// where its counters stopped. The radio is erased while the gateway is down; when it comes
/// back, its automatic start retries the restore and adds one counter per started millisecond
/// since the attempt began, plus 7,620, so it starts above every counter the attempt used and
/// none is used twice under the network key.
#[tokio::test]
async fn ember_recovery_retry_after_the_daemon_ended_mid_write_starts_above_the_counters_it_used() {
    let mut w = World::start_backend(false, &[], "ember").await;
    let source = stop_with_bound(&w).await;
    let bound = source.extra.counter_bound.unwrap();
    let log = w._dir.path().join("counters");
    let log_arg = log.to_str().unwrap().to_owned();
    replace_with_blank_using(
        &mut w,
        "19",
        "normal",
        &["--traffic", "3000", "--counter-log", &log_arg],
    );
    wait_radio(&w).await;
    let receipt = recover_admitted(&w).await;
    // The daemon ends as soon as the formed network has transmitted: its first networking
    // start is in the radio's counter log.
    let formed = tokio::time::Instant::now();
    while used_counters(&log).is_empty() {
        assert!(
            formed.elapsed() < Wait::from_secs(30),
            "the restore never formed the network"
        );
        tokio::time::sleep(Wait::from_millis(5)).await;
    }
    w.daemon.take();
    let first = used_counters(&log);
    let network_end = first.iter().map(|u| u[1]).max().unwrap();
    let aps_end = first.iter().map(|u| u[3]).max().unwrap();
    assert!(
        network_end > bound.network && aps_end > bound.aps,
        "{first:?}"
    );
    // While the gateway is down the radio is erased, as a reflash with NVM erase leaves it.
    let port = radio_port(&w);
    let radio: zeesm::config::NetworkConfig =
        serde_json::from_value(json!({"id":NETWORK,"name":"radio",
        "backend":"ember","transport":format!("tcp:127.0.0.1:{port}"),"mode":"attach"}))
        .unwrap();
    zeesm::backends::ezsp_backup::formation::erase(
        &radio,
        tokio::time::Instant::now() + Wait::from_secs(15),
    )
    .await
    .unwrap_or_else(|e| panic!("{e:#}"));
    // Nothing stopped and measured the attempt, so the intent still shows it running.
    let attempts = recorded_attempts(&w);
    assert!(attempts["running_since"].is_string(), "{attempts}");
    // The gateway comes back and, under the default restore_blank policy, its automatic start
    // takes the unfinished restore up again onto the blank radio.
    restart_api(&mut w).await;
    start_and_settle(&w).await;
    let network = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
    assert_eq!(network["state"], "ready", "{network}");
    // The retry that completed the restore also completes the ended request, by its readback.
    let id = receipt["operation_id"].as_str().unwrap();
    let ended = w.get(&format!("/api/v1/operations/{id}")).await;
    assert_eq!(ended["status"], "succeeded", "{ended}");
    assert!(
        ended["evidence"].as_array().unwrap().iter().any(|e| {
            e["kind"] == "coordinator_security_readback"
                && e["reconciled_by"].as_str().is_some_and(|by| by != id)
        }),
        "{ended}"
    );
    let retry = used_counters(&log)[first.len()..].to_vec();
    assert!(!retry.is_empty(), "the retry started no network");
    for u in &retry {
        assert!(
            u[0] >= network_end && u[2] >= aps_end,
            "the retry used a counter the ended attempt used: {u:?} after {first:?}"
        );
    }
}

#[tokio::test]
async fn ember_recovery_refuses_unbounded_checkpoint_and_occupied_targets() {
    let mut w = World::start_backend(false, &[], "ember").await;
    stop_with_bound(&w).await;
    // Starting retires the bound; a hard kill takes no closing reading or shutdown capture.
    assert_eq!(
        power_control(&w, "network.start").await["status"],
        "succeeded"
    );
    assert_eq!(checkpoint(&w, 0).0["restorable"], false);
    w.daemon.take();
    let config = std::fs::read_to_string(&w.config).unwrap();
    std::fs::write(
        &w.config,
        config.replace("mode=\"attach\"\n", "mode=\"attach\"\nautostart=false\n"),
    )
    .unwrap();
    let audit_path = replace_with_blank(&mut w, "19", "normal");
    wait_radio(&w).await;
    restart_api(&mut w).await;
    let stale = recover(&w).await;
    assert_eq!(stale["status"], "failed", "{stale}");
    assert_eq!(stale["error"]["code"], "checkpoint_stale");
    assert!(audit(&audit_path).is_empty());

    // A different formed network on the replacement radio is never overwritten.
    let mut w = World::start_backend(false, &[], "ember").await;
    stop_with_bound(&w).await;
    let port = radio_port(&w);
    let audit_path = w._dir.path().join("occupied-audit");
    stop_radio(&mut w);
    w._radio = Process(
        Command::new(env!("CARGO_BIN_EXE_zeesm-ezsp-emulator"))
            .args(["--listen", &format!("127.0.0.1:{port}"), "--fragment"])
            .args(["--pan-id", "4660", "--restore-audit"])
            .arg(&audit_path)
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap(),
    );
    wait_radio(&w).await;
    let occupied = recover(&w).await;
    assert_eq!(occupied["status"], "failed", "{occupied}");
    assert_eq!(occupied["error"]["code"], "coordinator_not_blank");
    assert!(audit(&audit_path).is_empty());
}

#[tokio::test]
async fn ember_carried_forward_bound_survives_stopped_snapshot_and_export_resets() {
    let w = World::start_backend(false, &[], "ember").await;
    let first = stop_with_bound(&w).await.extra.counter_bound.unwrap();
    let mut body = request("network", NETWORK, "network.backup", json!({}));
    body["expected_revision"] =
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["revision"].clone();
    body["timeout_ms"] = json!(20000);
    let receipt = w.submit(&body).await;
    let op = w.complete(receipt["operation_id"].as_str().unwrap()).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    assert_eq!(op["result"]["restorable"], true, "{op}");
    let (metadata, native) = checkpoint(&w, 0);
    assert_eq!(metadata["restorable"], true);
    let carried = native.extra.counter_bound.unwrap();
    assert!(carried.network >= first.network && carried.aps >= first.aps);
}

async fn restart_api(w: &mut World) {
    w.daemon.take();
    w.daemon = Some(Process(
        Command::new(env!("CARGO_BIN_EXE_zeesm"))
            .args(["serve", "--config"])
            .arg(&w.config)
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap(),
    ));
    for _ in 0..200 {
        if w.client
            .get(format!("{}/api/v1/networks/{NETWORK}", w.url))
            .bearer_auth(&w.token)
            .send()
            .await
            .is_ok_and(|r| r.status() == 200)
        {
            return;
        }
        tokio::time::sleep(Wait::from_millis(50)).await;
    }
    panic!("daemon API failed restart");
}
/// Wait until automatic startup has resolved (ready, or stopped with a diagnostic).
async fn start_and_settle(w: &World) {
    for _ in 0..200 {
        let n = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
        if n["lifecycle_operation"].is_null() && n["state"] != "startup" {
            let ops = w.get("/api/v1/operations").await;
            if !ops["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|o| ["queued", "running"].contains(&o["status"].as_str().unwrap()))
            {
                return;
            }
        }
        tokio::time::sleep(Wait::from_millis(100)).await;
    }
    panic!("automatic start did not settle");
}
impl World {
    async fn restart_without_discovery(&mut self) {
        restart_api(self).await;
    }
}

/// A checkpoint restores onto other EmberZNet firmware only once the requester names both
/// versions; an automatic start never does. The restored coordinator
/// then holds the same network on its own firmware.
#[tokio::test]
async fn ember_recovery_restores_onto_other_firmware_only_when_accepted() {
    for (from, to) in [("14", "19"), ("19", "14"), ("13", "16"), ("16", "13")] {
        let mut w = World::start_backend(false, &["--protocol-version", from], "ember").await;
        let resources = w.get("/api/v1/resources").await;
        let output = component(&resources["items"][0], "output").to_owned();
        let source = stop_with_bound(&w).await;
        let (metadata, _) = checkpoint(&w, 0);
        let audit_path = replace_with_blank(&mut w, to, "normal");
        wait_radio(&w).await;
        if from == "14" {
            // Automatic start restores blank radios on the checkpoint's own firmware only; it
            // reports that the restore needs the firmware change accepted.
            let start = power_control(&w, "network.start").await;
            assert_eq!(start["status"], "failed", "{start}");
            assert_eq!(start["error"]["code"], "blank_radio", "{start}");
            assert_eq!(
                start["error"]["details"]["checkpoint"],
                json!({"available":true,"confirmation":"firmware_changed"}),
                "{start}"
            );
            assert!(audit(&audit_path).is_empty());
        }
        // Without acceptance nothing is written and both versions are named.
        let op = recover(&w).await;
        assert_eq!(op["status"], "failed", "{from} to {to}: {op}");
        assert_eq!(op["error"]["code"], "firmware_changed", "{op}");
        let change = op["error"]["firmware_change"].clone();
        assert_eq!(change["from"], metadata["firmware"], "{op}");
        assert_ne!(change["to"], change["from"]);
        assert_eq!(change["restorable"], true);
        assert!(audit(&audit_path).is_empty());
        assert_eq!(checkpoint(&w, 0).0["restorable"], true);
        // The request accepts the change by naming both versions.
        let mut body = request(
            "network",
            NETWORK,
            "network.recover",
            json!({"accept_firmware_change":{"from":change["from"],"to":change["to"]}}),
        );
        body["expected_revision"] =
            w.get(&format!("/api/v1/networks/{NETWORK}")).await["revision"].clone();
        body["timeout_ms"] = json!(30000);
        let receipt = w.submit(&body).await;
        let op = w.complete(receipt["operation_id"].as_str().unwrap()).await;
        assert_eq!(op["status"], "succeeded", "{from} to {to}: {op}");
        assert_eq!(op["result"]["security_state_verified"], true);
        assert_eq!(op["result"]["firmware_change"]["from"], change["from"]);
        assert_eq!(op["result"]["firmware_change"]["to"], change["to"]);
        let label = op["result"]["firmware_change"]["to_label"]
            .as_str()
            .unwrap_or("");
        assert!(
            label.starts_with("EmberZNet ") && label.ends_with(&format!("(EZSP {to})")),
            "{op}"
        );
        let (current, restored) = checkpoint(&w, 0);
        assert_eq!(current["firmware"], change["to"]);
        assert_eq!(
            restored.extra.protocol.to_string(),
            to,
            "the readback is the new firmware's"
        );
        assert!(
            source
                .coordinator
                .network_key
                .key
                .same(&restored.coordinator.network_key.key)
        );
        assert_eq!(
            restored.coordinator.identity(),
            source.coordinator.identity()
        );
        let bound = source.extra.counter_bound.unwrap();
        assert!(restored.coordinator.network_key.frame_counter >= bound.network);
        let start = power_control(&w, "network.start").await;
        assert_eq!(start["status"], "succeeded", "{from} to {to}: {start}");
        assert_eq!(
            w.execute("component", &output, "switch.set", json!({"on":true}))
                .await["status"],
            "succeeded"
        );
    }
}

#[tokio::test]
async fn ember_recovery_restores_the_rest_only_after_incomplete_devices_are_accepted() {
    // EZSP cannot import a link key's Zigbee 4.0 frame counter synchronization flag.
    let mut w = World::start_backend(false, &["--backup-mode", "zigbee4-keys"], "ember").await;
    let source = stop_with_bound(&w).await;
    assert!(
        source
            .extra
            .link_metadata
            .iter()
            .any(|m| m.flags & 0x0800 != 0)
    );
    let audit_path = replace_with_blank(&mut w, "19", "normal");
    wait_radio(&w).await;
    // Without naming the device, nothing is written and the device is named in the error.
    let op = recover(&w).await;
    assert_eq!(op["status"], "failed", "{op}");
    assert_eq!(op["error"]["code"], "checkpoint_incomplete");
    assert_eq!(
        op["error"]["incomplete_devices"],
        json!(["0x00124b0000000001"])
    );
    assert!(audit(&audit_path).is_empty());
    assert_eq!(checkpoint(&w, 0).0["restorable"], true);
    // The request accepts the device by naming it.
    let mut body = request(
        "network",
        NETWORK,
        "network.recover",
        json!({"accept_incomplete_devices":["0x00124b0000000001"]}),
    );
    body["expected_revision"] =
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["revision"].clone();
    body["timeout_ms"] = json!(30000);
    let receipt = w.submit(&body).await;
    let op = w.complete(receipt["operation_id"].as_str().unwrap()).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    // Everything else is verified; the restore reports the device it could not complete.
    assert_eq!(op["result"]["security_state_verified"], false);
    assert_eq!(
        op["result"]["incomplete_devices"],
        json!(["0x00124b0000000001"])
    );
    let (_, restored) = checkpoint(&w, 0);
    assert!(
        restored
            .coordinator
            .devices
            .iter()
            .any(|d| d.link_key.is_some())
    );
    assert!(!audit(&audit_path).is_empty());
}

/// A next network key the source distributed but never switched to is left out of the restore,
/// which says so: devices stay on the active key, and the restored radio holds no alternate key.
#[tokio::test]
async fn ember_recovery_leaves_a_pending_alternate_key_out_and_says_so() {
    let mut w = World::start_backend(false, &["--backup-mode", "alternate"], "ember").await;
    let source = stop_with_bound(&w).await;
    assert!(source.extra.alternate_network_key.is_some());
    let audit_path = replace_with_blank(&mut w, "19", "normal");
    wait_radio(&w).await;
    let op = recover(&w).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    assert_eq!(op["result"]["alternate_network_key_dropped"], true, "{op}");
    assert!(!audit(&audit_path).is_empty());
    let (_, restored) = checkpoint(&w, 0);
    assert!(restored.extra.alternate_network_key.is_none());
    assert!(
        restored
            .coordinator
            .network_key
            .key
            .same(&source.coordinator.network_key.key)
    );
    let db = rusqlite::Connection::open(w._dir.path().join("data/zeesm.sqlite")).unwrap();
    assert_eq!(
        db.query_row("SELECT count(*) FROM coordinator_restores", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
}

async fn network(w: &World) -> Value {
    w.get(&format!("/api/v1/networks/{NETWORK}")).await
}
/// A network request with the current revision and a deadline long enough for a radio check.
async fn network_request(w: &World, action: &str, arguments: Value) -> Value {
    let mut body = request("network", NETWORK, action, arguments);
    body["expected_revision"] = network(w).await["revision"].clone();
    body["timeout_ms"] = json!(30000);
    body
}
async fn run(w: &World, body: &Value) -> Value {
    let receipt = w.submit(body).await;
    w.complete(receipt["operation_id"].as_str().unwrap()).await
}

/// Start finds the radio blank and reports both ways back without writing anything: restore
/// the last backup, or start a fresh network on the same record. Both are carried out; the
/// fresh network marks the devices as left, and a device that pairs again keeps its record.
#[tokio::test]
async fn ember_blank_radio_restores_or_starts_fresh_on_the_same_record() {
    let mut w = World::start_backend(false, &[], "ember").await;
    let devices = w.get("/api/v1/resources").await["items"]
        .as_array()
        .unwrap()
        .clone();
    assert!(!devices.is_empty());
    let device = devices[0].clone();
    let id = device["id"].as_str().unwrap().to_owned();
    let original = network(&w).await;
    stop_with_bound(&w).await;
    // Manual policy: Start inspects but never writes a replacement radio.
    let config = std::fs::read_to_string(&w.config).unwrap();
    std::fs::write(
        &w.config,
        config.replace(
            "mode=\"attach\"\n",
            "mode=\"attach\"\nrecovery=\"manual\"\n",
        ),
    )
    .unwrap();
    let audit_path = replace_with_blank(&mut w, "19", "normal");
    wait_radio(&w).await;
    restart_api(&mut w).await;
    start_and_settle(&w).await;
    let n = network(&w).await;
    assert_eq!(n["state"], "stopped", "{n}");
    assert_eq!(n["diagnostic"], "blank_radio", "{n}");
    assert_eq!(n["blank_radio"]["checkpoint"]["available"], true, "{n}");
    assert_eq!(n["blank_radio"]["create_new"]["available"], true, "{n}");
    assert_eq!(n["blank_radio"]["archive"]["available"], true, "{n}");
    assert_eq!(n["blank_radio"]["devices"], devices.len(), "{n}");
    // An explicit Start reports the same choices on its operation.
    let started = run(&w, &network_request(&w, "network.start", json!({})).await).await;
    assert_eq!(started["status"], "failed", "{started}");
    assert_eq!(started["error"]["code"], "blank_radio", "{started}");
    assert_eq!(
        started["error"]["details"]["checkpoint"]["available"], true,
        "{started}"
    );
    assert!(audit(&audit_path).is_empty());

    // Restore the last backup: the network comes back with its identity.
    let recovered = recover(&w).await;
    assert_eq!(recovered["status"], "succeeded", "{recovered}");
    assert!(network(&w).await["blank_radio"].is_null());
    let started = run(&w, &network_request(&w, "network.start", json!({})).await).await;
    assert_eq!(started["status"], "succeeded", "{started}");
    let restored = network(&w).await;
    assert_eq!(
        restored["coordinator_identity"],
        original["coordinator_identity"]
    );

    // Blank again: a fresh network replaces the identity on this record.
    stop_with_bound(&w).await;
    replace_with_blank(&mut w, "19", "normal");
    wait_radio(&w).await;
    let started = run(&w, &network_request(&w, "network.start", json!({})).await).await;
    assert_eq!(started["error"]["code"], "blank_radio", "{started}");
    let fresh = network_request(
        &w,
        "network.create",
        json!({"channel":original["channel"],"replace_network":true}),
    )
    .await;
    let created = run(&w, &fresh).await;
    assert_eq!(created["status"], "succeeded", "{created}");
    assert_eq!(
        created["result"]["devices_to_pair_again"],
        devices.len(),
        "{created}"
    );
    let replaced = network(&w).await;
    assert!(replaced["blank_radio"].is_null(), "{replaced}");
    assert_ne!(
        replaced["coordinator_identity"]["extended_pan_id"],
        original["coordinator_identity"]["extended_pan_id"],
        "{replaced}"
    );
    let left = w.get(&format!("/api/v1/resources/{id}")).await;
    assert!(left["left_at"].is_string(), "{left}");
    // The old checkpoints stay.
    let db = rusqlite::Connection::open(w._dir.path().join("data/zeesm.sqlite")).unwrap();
    let kept: i64 = db
        .query_row("SELECT count(*) FROM coordinator_checkpoints", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert!(kept >= 1);

    // The fresh network starts; the device pairs again and is back on its record.
    let started = run(&w, &network_request(&w, "network.start", json!({})).await).await;
    assert_eq!(started["status"], "succeeded", "{started}");
    let mut back = Value::Null;
    for _ in 0..200 {
        back = w.get(&format!("/api/v1/resources/{id}")).await;
        if back["left_at"].is_null() {
            break;
        }
        tokio::time::sleep(Wait::from_millis(50)).await;
    }
    assert!(back["left_at"].is_null(), "{back}");
    assert_eq!(back["availability"], "online", "{back}");
    assert_eq!(back["name"], device["name"]);
    // It says when it joined again: after it was marked as left.
    let instant = |value: &Value| {
        chrono::DateTime::parse_from_rfc3339(value.as_str().unwrap_or_default()).ok()
    };
    let (left_at, joined_at) = (instant(&left["left_at"]), instant(&back["joined_at"]));
    assert!(
        left_at.is_some() && joined_at.is_some() && joined_at >= left_at,
        "{left} {back}"
    );
}
