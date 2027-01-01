//! Zigbee2MQTT Touchlink requests over a real broker, with `[mqtt].destructive_requests`
//! approving resets or refusing them.
use super::*;
use rumqttc::{AsyncClient, Event, Incoming, MqttOptions, QoS};

struct Bridge {
    client: AsyncClient,
    replies: tokio::sync::mpsc::Receiver<rumqttc::Publish>,
    task: tokio::task::JoinHandle<()>,
    base: String,
}
impl Drop for Bridge {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl Bridge {
    /// Connect and subscribe before the daemon starts, so no reply is missed.
    async fn connect(port: u16) -> Self {
        let mut options =
            MqttOptions::new(format!("touchlink-{}", Uuid::new_v4()), "127.0.0.1", port);
        options.set_keep_alive(Wait::from_secs(10));
        let (client, mut events) = AsyncClient::new(options, 16);
        let (tx, replies) = tokio::sync::mpsc::channel(64);
        let (subscribed, acknowledged) = tokio::sync::oneshot::channel();
        let mut subscribed = Some(subscribed);
        let task = tokio::spawn(async move {
            loop {
                match events.poll().await {
                    Ok(Event::Incoming(Incoming::Publish(p))) => {
                        if tx.send(p).await.is_err() {
                            break;
                        }
                    }
                    Ok(Event::Incoming(Incoming::SubAck(_))) => {
                        if let Some(subscribed) = subscribed.take() {
                            let _ = subscribed.send(());
                        }
                    }
                    Ok(_) => {}
                    Err(_) => tokio::time::sleep(Wait::from_millis(50)).await,
                }
            }
        });
        let base = format!("zeesm/{NETWORK}");
        client
            .subscribe(format!("{base}/bridge/#"), QoS::AtLeastOnce)
            .await
            .unwrap();
        tokio::time::timeout(Wait::from_secs(10), acknowledged)
            .await
            .expect("subscription not acknowledged")
            .unwrap();
        Self {
            client,
            replies,
            task,
            base,
        }
    }
    /// The bridge information the connector publishes once it is up.
    async fn info(&mut self) -> Value {
        let info = format!("{}/bridge/info", self.base);
        self.until(&info, |v| v["supported_operations"].is_array(), 60)
            .await
    }
    async fn until(&mut self, topic: &str, accept: impl Fn(&Value) -> bool, seconds: u64) -> Value {
        tokio::time::timeout(Wait::from_secs(seconds), async {
            loop {
                let p = self.replies.recv().await.unwrap();
                if p.topic == topic
                    && let Ok(value) = serde_json::from_slice::<Value>(&p.payload)
                    && accept(&value)
                {
                    return value;
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("no message on {topic}"))
    }
    async fn call(&mut self, operation: &str, payload: Value) -> Value {
        let transaction = payload["transaction"].clone();
        self.client
            .publish(
                format!("{}/bridge/request/{operation}", self.base),
                QoS::AtLeastOnce,
                false,
                payload.to_string(),
            )
            .await
            .unwrap();
        let topic = format!("{}/bridge/response/{operation}", self.base);
        self.until(&topic, |v| v["transaction"] == transaction, 60)
            .await
    }
}
fn with_mqtt(w: &World, port: u16, destructive: bool) {
    let config = std::fs::read_to_string(&w.config).unwrap();
    let config = match config.find("\n[mqtt]") {
        Some(at) => config[..at].to_owned(),
        None => config,
    };
    std::fs::write(
        &w.config,
        format!(
            "{config}\n[mqtt]\nenabled=true\nbroker=\"127.0.0.1:{port}\"\ndestructive_requests={destructive}\n"
        ),
    )
    .unwrap();
}

#[tokio::test]
async fn mqtt_touchlink_requests_follow_z2m_shapes_and_the_destructive_setting() {
    let port = ports::allocate();
    let _broker = Process(
        Command::new("mosquitto")
            .args(["-p", &port.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("Mosquitto required"),
    );
    let directory = tempfile::tempdir().unwrap();
    let log = directory.path().join("touchlink.log");
    let mut w = World::start_extra(
        false,
        &[
            "--touchlink-target",
            "20",
            "--touchlink-audit",
            log.to_str().unwrap(),
        ],
    )
    .await;
    with_mqtt(&w, port, true);
    let mut bridge = Bridge::connect(port).await;
    w.restart().await;
    let info = bridge.info().await;
    for operation in [
        "touchlink/scan",
        "touchlink/identify",
        "touchlink/factory_reset",
        "action",
    ] {
        assert!(
            info["supported_operations"]
                .as_array()
                .unwrap()
                .contains(&json!(operation)),
            "{operation}"
        );
    }
    let scan = bridge
        .call("touchlink/scan", json!({"transaction":"scan"}))
        .await;
    assert_eq!(
        scan,
        json!({"data":{"found":[{"ieee_address":"0x0017880100abcdef","channel":20}]},"status":"ok","transaction":"scan"})
    );
    let identify = bridge
        .call(
            "touchlink/identify",
            json!({"ieee_address":"0x0017880100ABCDEF","channel":20,"transaction":"identify"}),
        )
        .await;
    assert_eq!(
        identify,
        json!({"data":{"ieee_address":"0x0017880100abcdef","channel":20},"status":"ok","transaction":"identify"})
    );
    let reset = bridge
        .call(
            "touchlink/factory_reset",
            json!({"ieee_address":"0x0017880100abcdef","channel":20,"transaction":"reset"}),
        )
        .await;
    assert_eq!(reset["status"], "ok", "{reset}");
    assert_eq!(
        reset["data"],
        json!({"ieee_address":"0x0017880100abcdef","channel":20})
    );
    let hue = bridge
        .call(
            "action",
            json!({"action":"philips_hue_factory_reset","params":{"serial_numbers":["a1b2c3"]},"transaction":"hue"}),
        )
        .await;
    assert_eq!(hue, json!({"data":{},"status":"ok","transaction":"hue"}));
    let raw = bridge
        .call(
            "action",
            json!({"action":"raw","params":{},"transaction":"raw"}),
        )
        .await;
    assert_eq!(raw["status"], "error", "{raw}");
    assert!(
        raw["error"]
            .as_str()
            .unwrap()
            .contains("philips_hue_factory_reset")
    );
    let invalid = bridge
        .call(
            "touchlink/identify",
            json!({"ieee_address":"0x0017880100abcdef","channel":27,"transaction":"invalid"}),
        )
        .await;
    assert_eq!(invalid["status"], "error", "{invalid}");
    // Both resets ran as the shared operations.
    let operations = w.get("/api/v1/operations?limit=250").await;
    for action in ["network.touchlink.reset", "network.touchlink.hue_reset"] {
        let op = operations["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|o| o["action"] == action)
            .unwrap_or_else(|| panic!("{action}"));
        assert_eq!(op["status"], "succeeded", "{op}");
    }
    // One reset request to the light, and the Hue reset broadcast once on each channel.
    let resets = |log: &std::path::Path| {
        let text = std::fs::read_to_string(log).unwrap();
        (
            text.lines().filter(|l| l.starts_with("reset ")).count(),
            text.lines().filter(|l| l.starts_with("hue_reset ")).count(),
        )
    };
    assert_eq!(resets(&log), (1, 16));
    drop(bridge);

    // Switched off, resets are refused before anything is sent; scans still run.
    with_mqtt(&w, port, false);
    let mut bridge = Bridge::connect(port).await;
    w.restart().await;
    bridge.info().await;
    for (operation, payload) in [
        (
            "touchlink/factory_reset",
            json!({"ieee_address":"0x0017880100abcdef","channel":20,"transaction":"off"}),
        ),
        ("touchlink/factory_reset", json!({"transaction":"first"})),
        (
            "action",
            json!({"action":"philips_hue_factory_reset","params":{"serial_numbers":["a1b2c3"]},"transaction":"hue-off"}),
        ),
    ] {
        let refused = bridge.call(operation, payload).await;
        assert_eq!(refused["status"], "error", "{refused}");
        assert!(
            refused["error"]
                .as_str()
                .unwrap()
                .contains("[mqtt].destructive_requests"),
            "{refused}"
        );
    }
    assert_eq!(resets(&log), (1, 16));
    let scan = bridge
        .call("touchlink/scan", json!({"transaction":"scan-off"}))
        .await;
    assert_eq!(scan["status"], "ok", "{scan}");
}
