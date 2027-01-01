//! A sleepy device that never acknowledges the coordinator's reply while 100 reports arrive
//! (emulator `--reply-flood`): the gateway sends replies from a bounded queue, so the frame
//! observer keeps reading, the coordinator link stays up and the failed reply is counted.
use super::*;

/// Every daemon log line at WARN or above that the log ring retains, oldest first.
pub(crate) async fn warnings(w: &World) -> Vec<String> {
    logged(w, "warn").await
}
/// Every daemon log line at `level` or above that the log ring retains, oldest first.
pub(crate) async fn logged(w: &World, level: &str) -> Vec<String> {
    let mut lines = vec![];
    let mut after = 0u64;
    for _ in 0..80 {
        let response = w
            .client
            .get(format!(
                "{}/api/v1/logs?level={level}&limit=250&after={after}",
                w.url
            ))
            .bearer_auth(&w.token)
            .send()
            .await
            .unwrap();
        if response.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
            tokio::time::sleep(Wait::from_millis(100)).await;
            continue;
        }
        assert_eq!(response.status(), 200);
        let page: Value = response.json().await.unwrap();
        lines.extend(
            page["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|line| line["message"].as_str().unwrap().to_owned()),
        );
        if page["more"] != true {
            return lines;
        }
        after = page["next_after"].as_str().unwrap().parse().unwrap();
    }
    panic!("the daemon log pages did not end");
}
/// A property's current observation: value and revision.
pub(crate) async fn observation(
    w: &World,
    resource: &str,
    component: &str,
    property: &str,
) -> (Value, u64) {
    let path = format!("{component}/{property}");
    let state = w.get(&format!("/api/v1/resources/{resource}/state")).await;
    let item = state["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["path"] == path)
        .unwrap_or_else(|| panic!("no observation of {path}: {state}"))
        .clone();
    let revision = item["observation"]["revision"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    (item["observation"]["value"].clone(), revision)
}

#[tokio::test]
async fn native_unacknowledged_reply_during_a_report_flood_keeps_the_link_and_every_report() {
    let w = World::start_extra(false, &["--reply-flood"]).await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    let id = resource["id"].as_str().unwrap();
    let temperature = component(&resource, "temperature");
    let second = component(&resource, "ep2.output");
    let (_, before) = observation(&w, id, temperature, "temperature").await;
    // The command to endpoint 2 makes the device send its check-in and then the reports; the
    // coordinator's Check-in Response is never acknowledged, and its failure is confirmed
    // only after the last report.
    let op = w
        .execute("component", second, "switch.set", json!({"on": true}))
        .await;
    assert_eq!(op["status"], "succeeded", "{op}");
    let mut last = (Value::Null, before);
    for _ in 0..300 {
        last = observation(&w, id, temperature, "temperature").await;
        if last.1 >= before + 100 {
            break;
        }
        tokio::time::sleep(Wait::from_millis(100)).await;
    }
    // Every report became an observation, the last one 20.99 °C.
    assert_eq!(last.1, before + 100, "{last:?}");
    assert_eq!(last.0, json!(20.99));
    let mut failed = false;
    for _ in 0..100 {
        failed = warnings(&w).await.iter().any(|line| {
            line.contains("device reply not delivered")
                && line.split(' ').any(|field| field == "failed=1")
        });
        if failed {
            break;
        }
        tokio::time::sleep(Wait::from_millis(100)).await;
    }
    assert!(
        failed,
        "the failed reply was not counted: {:?}",
        warnings(&w).await
    );
    // The coordinator's own delivery status is logged once, by its firmware's name, with
    // zeesm's cause; a driver whose frame channel the reports overran never saw the status
    // and logs none (`FLOOD_DELIVERY_STATUS`).
    let lines = logged(&w, "info").await;
    let undelivered: Vec<&String> = lines
        .iter()
        .filter(|line| line.contains("coordinator did not deliver a frame"))
        .collect();
    match super::FLOOD_DELIVERY_STATUS {
        Some(status) => {
            assert_eq!(undelivered.len(), 1, "{lines:?}");
            let expected = format!("cause=no_ack status={status}");
            assert!(undelivered[0].ends_with(&expected), "{lines:?}");
        }
        None => assert!(undelivered.is_empty(), "{lines:?}"),
    }
    // The link stayed up throughout and still carries commands.
    let network = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
    assert_eq!(network["state"], "ready", "{network}");
    let off = w
        .execute("component", second, "switch.set", json!({"on": false}))
        .await;
    assert_eq!(off["status"], "succeeded", "{off}");
    let lines = warnings(&w).await;
    assert!(
        !lines
            .iter()
            .any(|line| line.contains("connection unavailable")),
        "{lines:?}"
    );
}
