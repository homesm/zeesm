//! Drivers whose host protocol has no Inter-PAN commands report Touchlink as unavailable,
//! shared by the deCONZ and XBee gateway tests.
use super::*;

#[tokio::test]
async fn native_touchlink_is_reported_unavailable_without_inter_pan_commands() {
    let w = World::start(false).await;
    let network = w.get(&format!("/api/v1/networks/{NETWORK}")).await;
    assert_eq!(network["capabilities"]["touchlink"], false, "{network}");
    let actions = w
        .get(&format!(
            "/api/v1/actions?target_kind=network&target_id={NETWORK}"
        ))
        .await;
    let touchlink: Vec<&Value> = actions["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|a| {
            a["action"]
                .as_str()
                .is_some_and(|name| name.starts_with("network.touchlink."))
        })
        .collect();
    assert_eq!(touchlink.len(), 4);
    for action in touchlink {
        assert_eq!(action["available"], false, "{action}");
        assert_eq!(action["unavailable_reason"], "touchlink_unavailable");
    }
}
