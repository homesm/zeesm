//! Coordinator-side Zigbee Direct on the host stack: the RCP emulator's light is a Zigbee
//! Direct Device whose virtual device joins through it (APS Update Device with joiner TLVs
//! marking it virtual). The trust center admits it, records it as virtual and sends it a Basic
//! Authorization Key, never the network key, also after a network key update; the light checks
//! each key against the network key it was derived from, independently of the host stack.
use super::management_tests::joined;
use super::*;

const VIRTUAL_DEVICE: &str = "00124b005a5a0d01";

/// Wait until `check` holds for the light's persisted state.
async fn light_until(w: &World, what: &str, check: impl Fn(&Value) -> bool) -> Value {
    for _ in 0..1200 {
        let path = w.directory.path().join("peers/peer-0.json");
        if let Ok(bytes) = std::fs::read(path)
            && let Ok(peer) = serde_json::from_slice::<Value>(&bytes)
            && check(&peer)
        {
            return peer;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the light never showed {what}: {}", w.peer(0));
}

/// The host stack's record of the virtual device, once written.
async fn recorded(w: &World) -> Value {
    for _ in 0..400 {
        if let Ok(bytes) = std::fs::read(w.state_path())
            && let Ok(state) = serde_json::from_slice::<Value>(&bytes)
            && let Some(record) = state["devices"].as_array().and_then(|d| {
                d.iter().find(|d| {
                    d["ieee"]
                        .as_str()
                        .is_some_and(|i| i.trim_start_matches("0x") == VIRTUAL_DEVICE)
                })
            })
        {
            return record.clone();
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the virtual device was never recorded: {}", w.state());
}

#[tokio::test]
async fn host_stack_admits_a_zigbee_direct_virtual_device_with_its_basic_authorization_key() {
    let w = World::start_with("light", &["--cues", "--zigbee-direct"]).await;
    joined(&w, 1).await;
    // The trust center admits devices that routers report while pairing is open.
    let open = w
        .execute(
            "network",
            NETWORK,
            "network.permit_join",
            json!({"seconds":60}),
        )
        .await;
    assert_eq!(open["status"], "succeeded", "{open}");
    std::fs::write(w.directory.path().join("peers/zvd-join"), b"").unwrap();
    let peer = light_until(&w, "the virtual device's key", |p| {
        p["virtual_device"]["keys"]
            .as_array()
            .is_some_and(|k| !k.is_empty())
    })
    .await;
    let zvd = &peer["virtual_device"];
    assert_eq!(zvd["keys"], json!([{"sequence":0,"matches":true}]), "{zvd}");
    assert_eq!(zvd["network_key"], false, "{zvd}");
    // The host stack's record marks it virtual.
    let record = recorded(&w).await;
    assert_eq!(record["virtual_device"], true, "{record}");
    assert_eq!(record["child"], false, "{record}");
    let close = w
        .execute(
            "network",
            NETWORK,
            "network.permit_join",
            json!({"seconds":0}),
        )
        .await;
    assert_eq!(close["status"], "succeeded", "{close}");

    // A network key update sends it the Basic Authorization Key derived from the new key, in
    // a unicast routed through its Zigbee Direct Device.
    let op = w
        .execute_within("network", NETWORK, "network.key.rotate", json!({}), 60_000)
        .await;
    assert_eq!(op["status"], "succeeded", "{op}");
    assert_eq!(op["result"]["devices"], 2, "{op}");
    let peer = light_until(
        &w,
        "the virtual device's key under the new network key",
        |p| {
            p["net"]["key_seq"] == 1
                && p["virtual_device"]["keys"]
                    .as_array()
                    .is_some_and(|k| k.len() == 2)
        },
    )
    .await;
    let zvd = &peer["virtual_device"];
    assert_eq!(
        zvd["keys"],
        json!([{"sequence":0,"matches":true},{"sequence":1,"matches":true}]),
        "{zvd}"
    );
    assert_eq!(zvd["network_key"], false, "{zvd}");
}
