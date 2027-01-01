use super::backup_export_tests::{control, done, run};
use super::*;
fn db(w: &World) -> rusqlite::Connection {
    rusqlite::Connection::open(w.dir.path().join("data/zeesm.sqlite")).unwrap()
}
#[tokio::test]
async fn coordinator_snapshot_live_and_stopped_need_no_recipients_and_survive_retry_restart() {
    let mut w = World::start_fixture(false, 0, 50).await;
    let body = control(&w, "network.backup", json!({})).await;
    let op = run(&w, &body).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    assert_eq!(op["result"]["source_state"], "ready");
    assert_eq!(op["result"]["restorable"], false);
    assert_eq!(
        w.submit(&body).await.json::<Value>().await.unwrap()["operation_id"],
        op["operation_id"]
    );
    assert_eq!(
        db(&w)
            .query_row("SELECT count(*) FROM artifacts", [], |r| r.get::<_, u32>(0))
            .unwrap(),
        0
    );
    w.restart().await;
    assert_eq!(
        w.get(&format!(
            "/api/v1/operations/{}",
            op["operation_id"].as_str().unwrap()
        ))
        .await["status"],
        "succeeded"
    );
    super::backup_export_tests::stop(&w).await;
    let op = run(&w, &control(&w, "network.backup", json!({})).await).await;
    assert_eq!(op["status"], "succeeded");
    assert_eq!(op["result"]["restorable"], true);
    assert_eq!(op["result"]["source_state"], "stopped");
}
#[tokio::test]
async fn coordinator_snapshot_and_receipt_roll_back_together_on_storage_failure() {
    let w = World::start(false).await;
    let first = run(&w, &control(&w, "network.backup", json!({})).await).await;
    assert_eq!(first["status"], "succeeded");
    let old: String = db(&w)
        .query_row(
            "SELECT metadata FROM coordinator_checkpoints WHERE slot=0",
            [],
            |r| r.get(0),
        )
        .unwrap();
    db(&w).execute_batch("CREATE TRIGGER fail_snapshot BEFORE INSERT ON operations WHEN json_extract(NEW.body,'$.action')='network.backup' AND json_extract(NEW.body,'$.status')='succeeded' BEGIN SELECT RAISE(ABORT,'injected snapshot failure'); END;").unwrap();
    let failed = run(&w, &control(&w, "network.backup", json!({})).await).await;
    assert_eq!(failed["status"], "failed", "{failed}");
    assert_eq!(
        db(&w)
            .query_row(
                "SELECT metadata FROM coordinator_checkpoints WHERE slot=0",
                [],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
        old
    );
    assert_eq!(
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["state"],
        "ready"
    );
}
#[tokio::test]
async fn coordinator_snapshot_rechecks_authority_and_keeps_foreground_control_available() {
    let gate = Gate::new();
    let mut w = World::start_extra(false, 0, 2, 0, false, &["--backup-gate", &gate.path()]).await;
    let body = control(&w, "network.backup", json!({})).await;
    let reader = w.grant("snapshot-reader", &["read"], &[]).await;
    let denied = w
        .client
        .post(format!("{}/api/v1/operations", w.url))
        .bearer_auth(&reader)
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), 403);
    let token = w
        .grant("snapshot-owner", &["read", "backup.manage"], &[])
        .await;
    let body = control(&w, "network.backup", json!({})).await;
    let receipt: Value = w
        .client
        .post(format!("{}/api/v1/operations", w.url))
        .bearer_auth(&token)
        .json(&body)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let id = receipt["operation_id"].as_str().unwrap();
    for _ in 0..50 {
        if w.get(&format!("/api/v1/operations/{id}")).await["status"] == "running" {
            break;
        }
        tokio::time::sleep(Wait::from_millis(20)).await;
    }
    let (_, component) = w.component().await;
    let action = execute(
        &w,
        "component",
        &component,
        "switch.set",
        json!({"on":true}),
    )
    .await;
    assert_eq!(action["status"], "succeeded", "{action}");
    let held = w.get(&format!("/api/v1/operations/{id}")).await;
    assert_eq!(held["status"], "running", "{}", timeline(&[&held, &action]));
    let response=w.client.post(format!("{}/api/v1/credentials/snapshot-owner/revoke",w.url)).bearer_auth(&w.token).json(&json!({"request_id":Uuid::new_v4(),"admit_before":(Utc::now()+Duration::seconds(30)).to_rfc3339()})).send().await.unwrap();
    assert_eq!(response.status(), 202);
    // The owner lost authority before the capture finished.
    gate.release();
    let outcome = done(&w, id).await;
    assert_eq!(
        outcome["status"],
        "failed",
        "{}",
        timeline(&[&held, &outcome])
    );
    assert_eq!(
        db(&w)
            .query_row("SELECT count(*) FROM coordinator_checkpoints", [], |r| r
                .get::<_, u32>(0))
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn coordinator_snapshot_queued_cancellation_survives_late_worker_failure() {
    use zeesm::app::{Action, App};
    use zeesm::backup_snapshot::Control;
    use zeesm::configuration_apply::Command;
    let mut w = World::start(false).await;
    super::backup_export_tests::stop(&w).await;
    w.daemon.take();
    let mut config = zeesm::config::Config::load(&w.config).unwrap();
    config.networks[0].autostart = false;
    let (sender, mut jobs) = tokio::sync::mpsc::channel(1);
    let app = App::start_managed(config, sender, w.config.clone())
        .await
        .unwrap();
    let query = |collection: &str, id: &str| Action::Query {
        collection: collection.into(),
        id: Some(id.into()),
        limit: 1,
        cursor: None,
    };
    let network = app.call("admin", query("networks", NETWORK)).await.unwrap();
    let mut body = request("network", NETWORK, "network.backup", json!({}));
    body["expected_revision"] = network["revision"].clone();
    app.call(
        "admin",
        Action::Submit(serde_json::from_value(body).unwrap()),
    )
    .await
    .unwrap();
    let job = jobs.recv().await.unwrap();
    let cancel = zeesm::model::CancellationRequest {
        request_id: Uuid::new_v4(),
        admit_before: (Utc::now() + Duration::seconds(30)).to_rfc3339(),
    };
    let receipt = app
        .call(
            "admin",
            Action::Cancel {
                operation: job.id,
                request: cancel,
            },
        )
        .await
        .unwrap();
    let cancellation = app
        .call(
            "admin",
            query("operations", receipt["operation_id"].as_str().unwrap()),
        )
        .await
        .unwrap();
    assert_eq!(cancellation["result"]["cancelled"], true);
    let (reply, _) = tokio::sync::oneshot::channel();
    let error = app
        .call(
            "admin",
            Action::ConfigurationControl(Command::Snapshot(Control::Prepare {
                id: job.id,
                expected: job.expected,
                reply,
            })),
        )
        .await
        .unwrap_err();
    app.call(
        "admin",
        Action::ConfigurationControl(Command::Failed {
            id: job.id,
            error: json!({"code":error.code,"message":error.message}),
        }),
    )
    .await
    .unwrap();
    let op = app
        .call("admin", query("operations", &job.id.to_string()))
        .await
        .unwrap();
    assert_eq!(op["status"], "cancelled");
    let stored: String = db(&w)
        .query_row(
            "SELECT body FROM operations WHERE id=?1",
            [job.id.to_string()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&stored).unwrap()["status"],
        "cancelled"
    );
    // A completed cancellation releases the shared management reservation.
    let mut body = request("network", NETWORK, "network.backup", json!({}));
    body["expected_revision"] = network["revision"].clone();
    app.call(
        "admin",
        Action::Submit(serde_json::from_value(body).unwrap()),
    )
    .await
    .unwrap();
    app.shutdown().await.unwrap();
}
