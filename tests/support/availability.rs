use super::*;

/// Availability time runs ten times faster in these tests (debug builds only): a 60-second
/// timeout passes in 6 seconds and the gateway evaluates every 3 seconds.
const SCALE: u32 = 10;
fn faster(w: &mut World) {
    w.env
        .push(("ZEESM_TEST_AVAILABILITY_SCALE".into(), SCALE.to_string()));
}

async fn configure(w: &mut World, section: &str) {
    let config = std::fs::read_to_string(&w.config).unwrap();
    std::fs::write(&w.config, format!("{config}\n[availability]\n{section}\n")).unwrap();
    w.restart().await;
}
async fn availability(w: &World, id: &str) -> String {
    w.get(&format!("/api/v1/resources/{id}")).await["availability"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[tokio::test]
async fn availability_pings_keep_silent_mains_devices_online_without_operation_records() {
    let mut w = World::start(false).await;
    faster(&mut w);
    configure(&mut w, "active_timeout_seconds = 60").await;
    let (resource, _) = w.component().await;
    // 100 seconds of availability time: past the timeout, kept online by pings.
    let started = std::time::Instant::now();
    while started.elapsed() < Wait::from_secs(100) / SCALE {
        assert_eq!(availability(&w, &resource).await, "online");
        tokio::time::sleep(Wait::from_millis(200)).await;
    }
    let operations = w.get("/api/v1/operations?limit=250").await;
    assert!(
        !operations["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|o| o["action"] == "device.read"),
        "pings must not create operation records: {operations}"
    );
}

#[tokio::test]
async fn silent_devices_go_offline_stay_controllable_and_return_online_on_reply() {
    let mut w = World::start(false).await;
    faster(&mut w);
    configure(&mut w, "active_timeout_seconds = 60\nping = false").await;
    let (resource, component) = w.component().await;
    let mut state = String::new();
    for _ in 0..75 {
        state = availability(&w, &resource).await;
        if state == "offline" {
            break;
        }
        tokio::time::sleep(Wait::from_secs(2) / SCALE).await;
    }
    assert_eq!(state, "offline");
    // The network stays ready; a timed-out device is still addressable.
    assert_eq!(
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["state"],
        "ready"
    );
    let op = execute(
        &w,
        "component",
        &component,
        "switch.set",
        json!({"on":true}),
    )
    .await;
    assert_eq!(op["status"], "succeeded", "{op}");
    assert_eq!(availability(&w, &resource).await, "online");
}

#[tokio::test]
async fn a_device_with_its_own_timeout_goes_offline_alone_and_returns_to_the_gateway_rule() {
    // The gateway keeps its defaults (600 s, pings); one device gets 60 s without pings.
    let mut w = World::start(false).await;
    faster(&mut w);
    w.restart().await;
    let (resource, component) = w.component().await;
    let others: Vec<String> = w.get("/api/v1/resources").await["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["id"] != resource.as_str())
        .map(|r| r["id"].as_str().unwrap().to_owned())
        .collect();
    assert!(!others.is_empty());
    let signal = |id: String| {
        let w = &w;
        async move { w.get(&format!("/api/v1/resources/{id}/signal")).await }
    };
    assert_eq!(
        signal(resource.clone()).await["availability"],
        json!({"tracked":true,"timeout_seconds":600,"ping":true,"battery":false,"own_settings":false})
    );
    // Out of range and a stale revision are refused before anything changes.
    let mut short = request(
        "resource",
        &resource,
        "device.availability.set",
        json!({"timeout_seconds":59}),
    );
    short["expected_revision"] =
        w.get(&format!("/api/v1/resources/{resource}")).await["revision"].clone();
    assert_eq!(w.submit_settled(&short).await.status(), 422);
    let mut stale = request(
        "resource",
        &resource,
        "device.availability.set",
        json!({"timeout_seconds":60}),
    );
    stale["expected_revision"] = json!("999999");
    assert_eq!(w.submit_settled(&stale).await.status(), 409);
    let own = execute(
        &w,
        "resource",
        &resource,
        "device.availability.set",
        json!({"timeout_seconds":60,"ping":false}),
    )
    .await;
    assert_eq!(own["status"], "succeeded", "{own}");
    assert_eq!(
        own["result"]["effective"],
        json!({"tracked":true,"timeout_seconds":60,"ping":false,"battery":false,"own_settings":true}),
        "{own}"
    );
    let record = w.get(&format!("/api/v1/resources/{resource}")).await;
    assert_eq!(
        record["availability_settings"],
        json!({"timeout_seconds":60,"ping":false}),
        "{record}"
    );
    let mut state = String::new();
    for _ in 0..60 {
        state = availability(&w, &resource).await;
        if state == "offline" {
            break;
        }
        tokio::time::sleep(Wait::from_secs(2) / SCALE).await;
    }
    assert_eq!(state, "offline");
    // The others keep the gateway's ten minutes.
    for other in &others {
        assert_eq!(availability(&w, other).await, "online", "{other}");
    }
    let op = execute(
        &w,
        "component",
        &component,
        "switch.set",
        json!({"on":true}),
    )
    .await;
    assert_eq!(op["status"], "succeeded", "{op}");
    assert_eq!(availability(&w, &resource).await, "online");
    // Null returns each setting to the gateway's; the record carries none afterwards.
    let cleared = execute(
        &w,
        "resource",
        &resource,
        "device.availability.set",
        json!({"timeout_seconds":null,"ping":null}),
    )
    .await;
    assert_eq!(cleared["status"], "succeeded", "{cleared}");
    let record = w.get(&format!("/api/v1/resources/{resource}")).await;
    assert!(record.get("availability_settings").is_none(), "{record}");
    assert_eq!(
        signal(resource.clone()).await["availability"]["own_settings"],
        false
    );
}
