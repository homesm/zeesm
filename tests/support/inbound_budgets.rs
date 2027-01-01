use super::*;

#[tokio::test]
async fn decoded_radio_input_limits_mark_loss_reconnect_and_never_replay_an_uncertain_toggle() {
    for fault in ["reports", "completion", "frame"] {
        let mut w = World::start_extra(false, 0, 2, 0, false, &["--inbound-fault", fault]).await;
        let (resource, component) = w.component().await;
        let body = request("component", &component, "switch.toggle", json!({}));
        let accepted: Value = w.submit(&body).await.json().await.unwrap();
        let op_id = accepted["operation_id"].as_str().unwrap();
        assert_eq!(w.complete(op_id).await["status"], "unknown");
        let mut degraded = false;
        for _ in 0..12 {
            let n = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
            if n["state"] == "degraded" {
                assert!(n["error"].as_str().unwrap().contains("reports may be lost"));
                degraded = true;
                break;
            }
            tokio::time::sleep(Wait::from_millis(60)).await;
        }
        assert!(degraded, "{fault} did not expose input loss");
        assert_eq!(
            w.get(&format!("/api/v1/resources/{resource}")).await["availability"],
            "unavailable"
        );
        assert_eq!(
            w.submit(&body).await.json::<Value>().await.unwrap()["operation_id"],
            op_id
        );
        let mut ready = false;
        for _ in 0..40 {
            tokio::time::sleep(Wait::from_millis(100)).await;
            let n = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
            if n["state"] == "ready" {
                assert!(n["error"].is_null());
                ready = true;
                break;
            }
        }
        assert!(ready);
        assert_eq!(
            execute(&w, "network", NETWORK, "diagnostics.scan", json!({})).await["result"]["actuations"],
            1
        );
        assert_eq!(
            w.get(&format!("/api/v1/operations/{op_id}")).await["status"],
            "unknown"
        );
        assert_eq!(
            execute(&w, "component", &component, "switch.toggle", json!({})).await["result"]["actuations"],
            2
        );
        w.restart().await;
        assert_eq!(
            w.submit(&body).await.json::<Value>().await.unwrap()["operation_id"],
            op_id
        );
        assert_eq!(
            execute(&w, "network", NETWORK, "diagnostics.scan", json!({})).await["result"]["actuations"],
            2
        );
    }
}
