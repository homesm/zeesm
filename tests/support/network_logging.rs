use super::*;
use configuration_apply_tests::{accepted, candidate, outcome};
use network_configuration_tests::edit;

fn lines(path: &std::path::Path, text: &str) -> usize {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter(|l| l.contains(text))
        .count()
}
async fn apply(w: &World, logging: Option<zeesm::logging::Settings>) -> Value {
    let (current, mut config) = candidate(w).await;
    config.networks[0].logging = logging;
    let receipt = accepted(w, &edit(&config.networks[0], &current["revision"])).await;
    outcome(w, receipt["operation_id"].as_str().unwrap()).await
}

#[tokio::test]
async fn network_log_level_applies_live_scopes_to_its_network_and_expires() {
    let mut w = World::start(false).await;
    let log = w.dir.path().join("daemon.log");
    w.log = Some(log.clone());
    w.restart().await;
    let (_, component) = w.component().await;
    let marker = "coordinator command dequeued";
    execute(
        &w,
        "component",
        &component,
        "switch.set",
        json!({"on":true}),
    )
    .await;
    assert_eq!(
        lines(&log, marker),
        0,
        "the daemon default excludes debug events"
    );

    let verbose = zeesm::logging::Settings {
        level: "debug".into(),
        expires_at: Some((Utc::now() + Duration::hours(1)).to_rfc3339()),
    };
    let applied = apply(&w, Some(verbose)).await;
    assert_eq!(
        applied["status"],
        "succeeded",
        "{applied}
{}",
        std::fs::read_to_string(&log).unwrap_or_default()
    );
    assert_eq!(
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["state"],
        "ready",
        "a log level change does not reattach the coordinator"
    );
    let op = execute(
        &w,
        "component",
        &component,
        "switch.set",
        json!({"on":false}),
    )
    .await;
    let text = std::fs::read_to_string(&log).unwrap();
    let line = text
        .lines()
        .find(|l| l.contains(marker) && l.contains(op["operation_id"].as_str().unwrap()))
        .unwrap_or_else(|| panic!("missing debug event:\n{text}"));
    assert!(
        line.contains(NETWORK),
        "events carry their network scope: {line}"
    );
    assert!(line.contains("switch.set"));

    // Verbose levels without an expiry are rejected before activation.
    let (current, mut config) = candidate(&w).await;
    config.networks[0].logging = Some(zeesm::logging::Settings {
        level: "trace".into(),
        expires_at: None,
    });
    let refused = w
        .client
        .post(format!("{}/api/v1/configuration/networks/validate", w.url))
        .bearer_auth(&w.token)
        .json(&json!({"network":config.networks[0],"base_revision":current["revision"]}))
        .send()
        .await
        .unwrap();
    let review: Value = refused.json().await.unwrap();
    assert_eq!(review["valid"], false, "{review}");

    // An expired level returns the network to the daemon default.
    let expired = zeesm::logging::Settings {
        level: "debug".into(),
        expires_at: Some((Utc::now() - Duration::minutes(1)).to_rfc3339()),
    };
    assert_eq!(apply(&w, Some(expired)).await["status"], "succeeded");
    let before = lines(&log, marker);
    execute(
        &w,
        "component",
        &component,
        "switch.set",
        json!({"on":true}),
    )
    .await;
    assert_eq!(lines(&log, marker), before);
}
