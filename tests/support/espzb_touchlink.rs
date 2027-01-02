//! Touchlink through the ESPZB Inter-PAN extension (protocol 1.2) against the simulator's
//! Touchlink light. Needs ESPZB_REFERENCE on an espzb-ncp checkout with that extension.
use super::*;

const LIGHT: &str = "0x0017880100abcdef";
impl World {
    async fn state(&self) -> Value {
        self.client
            .get(format!("{}/state", self.control))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap()
    }
    async fn submit_touchlink(&self, action: &str, arguments: Value) -> Value {
        let network = self.get(&format!("networks/{NETWORK}")).await;
        let body = json!({"request_id":Uuid::new_v4(),"admit_before":(chrono::Utc::now()+chrono::Duration::seconds(30)).to_rfc3339(),
            "target":{"kind":"network","id":NETWORK},"action":action,"arguments":arguments,"timeout_ms":60000,"expected_revision":network["revision"]});
        let r = self
            .client
            .post(format!("{}/api/v1/operations", self.url))
            .bearer_auth(&self.token)
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 202, "{}", r.text().await.unwrap());
        let receipt: Value = r.json().await.unwrap();
        for _ in 0..1200 {
            let op = self
                .get(&format!(
                    "operations/{}",
                    receipt["operation_id"].as_str().unwrap()
                ))
                .await;
            if !matches!(op["status"].as_str(), Some("queued" | "running")) {
                return op;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("ESPZB Touchlink operation timeout");
    }
}

#[tokio::test]
#[ignore = "requires Node 22.18+ and ESPZB_REFERENCE with the Inter-PAN extension (protocol 1.2)"]
async fn espzb_touchlink_scans_identifies_and_resets_through_the_inter_pan_extension() {
    let w = World::with_options(false, true, true).await;
    assert_eq!(
        w.execute(
            "network",
            NETWORK,
            "network.permit_join",
            json!({"seconds":60})
        )
        .await["status"],
        "succeeded"
    );
    let devices = w.devices().await;
    let plug = devices
        .iter()
        .find(|r| r["model"] == "BASICZBR3")
        .expect("interviewed relay");
    let switch = plug["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| {
            c["capabilities"]
                .as_array()
                .unwrap()
                .iter()
                .any(|cap| cap["id"] == "zeesm.switch")
        })
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let network = w.get(&format!("networks/{NETWORK}")).await;
    assert_eq!(network["capabilities"]["touchlink"], true, "{network}");
    let channel = network["channel"].clone();

    let scan = w
        .submit_touchlink("network.touchlink.scan", json!({}))
        .await;
    assert_eq!(scan["status"], "succeeded", "{scan}");
    assert_eq!(scan["result"]["network_channel"], channel);
    assert_eq!(scan["result"]["channel_restored"], true);
    let found = scan["result"]["devices"].as_array().unwrap();
    assert_eq!(found.len(), 1, "{scan}");
    assert_eq!(found[0]["ieee"], LIGHT);
    assert_eq!(found[0]["channel"], 20);
    assert_eq!(found[0]["factory_new"], false);
    assert!(found[0]["rssi_dbm"].is_i64(), "{scan}");
    let state = w.state().await;
    assert_eq!(state["ncp"]["interPan"]["active"], false, "{state}");
    assert_eq!(state["ncp"]["channel"], channel);
    // Device traffic flows again once the radio is back on the network's channel.
    assert_eq!(
        w.execute("component", &switch, "switch.set", json!({"on":true}))
            .await["status"],
        "succeeded"
    );

    let identify = w
        .submit_touchlink(
            "network.touchlink.identify",
            json!({"ieee":LIGHT,"channel":20,"duration":3}),
        )
        .await;
    assert_eq!(identify["status"], "succeeded", "{identify}");
    let reset = w
        .submit_touchlink(
            "network.touchlink.reset",
            json!({"ieee":LIGHT,"channel":20}),
        )
        .await;
    assert_eq!(reset["status"], "succeeded", "{reset}");
    assert_eq!(reset["result"]["factory_new"], true, "{reset}");
    let light = &w.state().await["touchlink"][0];
    assert_eq!(light["factoryNew"], true, "{light}");
    let received: Vec<&str> = light["received"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["kind"].as_str().unwrap())
        .collect();
    assert!(received.contains(&"identify"), "{light}");
    assert!(received.contains(&"reset"), "{light}");

    let hue = w
        .submit_touchlink(
            "network.touchlink.hue_reset",
            json!({"serial_numbers":["a1b2c3"]}),
        )
        .await;
    assert_eq!(hue["status"], "succeeded", "{hue}");
    assert_eq!(hue["result"]["channels_sent"].as_array().unwrap().len(), 16);
    let light = &w.state().await["touchlink"][0];
    assert!(
        light["received"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["kind"] == "hue_reset" && r["matched"] == true),
        "{light}"
    );
    assert_eq!(w.state().await["ncp"]["interPan"]["active"], false);
    assert_eq!(
        w.execute("component", &switch, "switch.set", json!({"on":false}))
            .await["status"],
        "succeeded"
    );
}
