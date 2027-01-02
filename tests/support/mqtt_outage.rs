// Broker outages, duplicate deliveries, stale sessions and inbound overload against real
// Mosquitto, under MQTT 3.1.1 and MQTT 5.

/// A TCP path from the gateway to the broker that the test cuts and restores: the gateway
/// loses its broker while the test's own client stays connected to it.
struct BrokerLink {
    port: u16,
    up: tokio::sync::watch::Sender<bool>,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for BrokerLink {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl BrokerLink {
    async fn start(broker: u16) -> Self {
        let port = port();
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await.unwrap();
        let (up, state) = tokio::sync::watch::channel(true);
        let task = tokio::spawn(async move {
            let mut peers = tokio::task::JoinSet::new();
            loop {
                tokio::select! {
                    accepted = listener.accept() => {
                        let (mut client, _) = accepted.unwrap();
                        // While cut, a connection closes at once, as to a broker that is down.
                        if !*state.borrow() {
                            continue;
                        }
                        let mut cut = state.clone();
                        peers.spawn(async move {
                            let Ok(mut upstream) = tokio::net::TcpStream::connect(("127.0.0.1", broker)).await else {
                                return;
                            };
                            tokio::select! {
                                _ = tokio::io::copy_bidirectional(&mut client, &mut upstream) => {}
                                _ = cut.wait_for(|up| !*up) => {}
                            }
                        });
                    }
                    _ = peers.join_next(), if !peers.is_empty() => {}
                }
            }
        });
        Self { port, up, task }
    }
    fn cut(&self) {
        self.up.send_replace(false);
    }
    fn restore(&self) {
        self.up.send_replace(true);
    }
}

impl BrokerClient {
    /// Every message received until the first on `topic` whose `field` is `value`, that one
    /// included.
    async fn collect_until(
        &mut self,
        topic: &str,
        field: &str,
        value: Value,
        seconds: u64,
    ) -> Vec<rumqttc::Publish> {
        let mut seen = vec![];
        tokio::time::timeout(Wait::from_secs(seconds), async {
            loop {
                let p = self.rx.recv().await.unwrap();
                let matched = p.topic == topic
                    && serde_json::from_slice::<Value>(&p.payload).is_ok_and(|b| b[field] == value);
                seen.push(p);
                if matched {
                    return;
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("MQTT message missing: topic={topic}, {field}={value}"));
        seen
    }
    /// Retained messages the broker holds for this new subscriber, ended by a barrier message
    /// this client publishes after its subscription.
    async fn retained(&mut self) -> Vec<rumqttc::Publish> {
        let barrier = format!("test/barrier/{}", Uuid::new_v4());
        self.publish(&barrier, json!({"barrier":true}), false).await;
        let mut seen = self.collect_until(&barrier, "barrier", json!(true), 20).await;
        seen.pop();
        seen
    }
}
/// Device `ieee` in the first `bridge/devices` publication where it satisfies `matches`.
async fn devices_entry(
    client: &mut BrokerClient,
    base: &str,
    ieee: &str,
    matches: impl Fn(&Value) -> bool,
) -> Value {
    let topic = format!("{base}/bridge/devices");
    tokio::time::timeout(Wait::from_secs(20), async {
        loop {
            let p = client.rx.recv().await.unwrap();
            if p.topic != topic {
                continue;
            }
            let devices: Value = serde_json::from_slice(&p.payload).unwrap();
            if let Some(found) = devices
                .as_array()
                .unwrap()
                .iter()
                .find(|d| d["ieee_address"] == ieee)
                && matches(found)
            {
                return found.clone();
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no bridge/devices with the expected entry of {ieee}"))
}
/// Endpoint `endpoint` of device `ieee` in the first `bridge/devices` publication where it
/// satisfies `matches`.
async fn devices_endpoint(
    client: &mut BrokerClient,
    base: &str,
    ieee: &str,
    endpoint: &str,
    matches: impl Fn(&Value) -> bool,
) -> Value {
    devices_entry(client, base, ieee, |d| matches(&d["endpoints"][endpoint])).await["endpoints"]
        [endpoint]
        .clone()
}
/// The JSON bodies of the messages on `topic`.
fn bodies<'a>(seen: impl IntoIterator<Item = &'a rumqttc::Publish>, topic: &str) -> Vec<Value> {
    seen.into_iter()
        .filter(|p| p.topic == topic)
        .map(|p| serde_json::from_slice(&p.payload).unwrap())
        .collect()
}
/// The gateway with MQTT through `broker` (a port), the given protocol and settings.
async fn outage_world(w: &mut World, protocol: &str, broker: u16, discovery: bool) {
    let mut config = zeesm::config::Config::load(&w.config).unwrap();
    config.mqtt.enabled = true;
    config.mqtt.protocol = protocol.into();
    config.mqtt.discovery = discovery;
    config.mqtt.retain_state = true;
    config.mqtt.broker = format!("127.0.0.1:{broker}");
    std::fs::write(&w.config, toml::to_string(&config).unwrap()).unwrap();
    w.restart().await;
}
fn mosquitto(port: u16) -> Process {
    Process(
        Command::new("mosquitto")
            .args(["-p", &port.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    )
}
/// Switch the component with a command budget that covers the emulator's delay.
async fn switch(w: &World, component: &str, on: bool) -> Value {
    let mut body = request("component", component, "switch.set", json!({"on":on}));
    body["timeout_ms"] = json!(10_000);
    let response = w.submit_settled(&body).await;
    assert_eq!(response.status(), 202, "{}", response.text().await.unwrap());
    let accepted: Value = response.json().await.unwrap();
    w.complete(accepted["operation_id"].as_str().unwrap()).await
}
/// The interview operations of the test network that have not finished.
async fn running_interviews(w: &World) -> Vec<Value> {
    w.get("/api/v1/operations").await["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|o| o["action"] == "device.interview")
        .filter(|o| ["queued", "running"].contains(&o["status"].as_str().unwrap()))
        .cloned()
        .collect()
}

#[tokio::test]
async fn mqtt_outage_merges_state_answers_the_pending_request_once_and_republishes_retained_topics() {
    for protocol in ["3.1.1", "5"] {
        let broker = port();
        let _broker = mosquitto(broker);
        let mut client = BrokerClient::connect(broker).await;
        let link = BrokerLink::start(broker).await;
        // Each coordinator command takes two seconds, so an interview outlasts the broker's
        // loss.
        let mut w = World::start_options(false, 2000).await;
        outage_world(&mut w, protocol, link.port, true).await;
        let base = format!("zeesm/{NETWORK}");
        let ieee = "0x00124b0000000001";
        let device = format!("{base}/{ieee}");
        client.wait(&format!("{device}/availability"), "state", json!("online")).await;
        let (_, component) = w.component().await;
        let off = switch(&w, &component, false).await;
        assert_eq!(off["status"], "succeeded", "{off}");
        client.wait(&device, "state", json!("OFF")).await;
        // A request admitted just before the broker goes away.
        client
            .publish(
                &format!("{base}/bridge/request/device/interview"),
                json!({"id":ieee,"transaction":"outage"}),
                false,
            )
            .await;
        let started = client.wait(&format!("{base}/bridge/event"), "type", json!("device_interview")).await;
        assert_eq!(started["data"]["status"], "started", "{started}");
        link.cut();
        // The broker publishes the gateway's last will.
        client.wait(&format!("{base}/bridge/state"), "state", json!("offline")).await;
        // Work goes on without the broker: the interview finishes and the switch changes
        // three times.
        let interviews = running_interviews(&w).await;
        assert_eq!(interviews.len(), 1, "{interviews:?}");
        let finished = w.complete(interviews[0]["operation_id"].as_str().unwrap()).await;
        assert_eq!(finished["status"], "succeeded", "{finished}");
        for on in [true, false, true] {
            let op = switch(&w, &component, on).await;
            assert_eq!(op["status"], "succeeded", "{op}");
        }
        link.restore();
        // Reconnection waits for the growing retry interval (at most a minute).
        let response = format!("{base}/bridge/response/device/interview");
        let mut seen = client.collect_until(&response, "transaction", json!("outage"), 90).await;
        client
            .publish(&format!("{base}/bridge/request/runtime"), json!({"transaction":"barrier"}), false)
            .await;
        seen.extend(
            client
                .collect_until(&format!("{base}/bridge/response/runtime"), "transaction", json!("barrier"), 10)
                .await,
        );
        // The request is answered once, after the connection returns.
        assert_eq!(
            bodies(&seen, &response),
            vec![json!({"data":{"id":ieee},"status":"ok","transaction":"outage"})]
        );
        // Only the latest state goes out: one publication with the final value.
        let states = bodies(&seen, &device);
        assert_eq!(states.len(), 1, "{states:?}");
        assert_eq!(states[0]["state"], "ON");
        // The connector announces where events may be missing and replays none.
        let events = bodies(&seen, &format!("{base}/bridge/event"));
        assert!(
            events.iter().any(|e| e["type"] == "device_event_gap"
                && e["data"]["reason"] == "connector_synchronizing"),
            "{events:?}"
        );
        assert!(!events.iter().any(|e| e["type"] == "device_interview"), "{events:?}");
        assert!(bodies(&seen, &format!("{base}/bridge/state")).contains(&json!({"state":"online"})));
        // The gateway subscribed again: commands reach it.
        client.publish(&format!("{device}/set"), json!({"state":"OFF"}), false).await;
        client.wait(&device, "state", json!("OFF")).await;
        // A new subscriber receives the retained topics the gateway published again.
        let mut late = BrokerClient::connect(broker).await;
        let retained = late.retained().await;
        for (topic, expected) in [
            (device.clone(), json!("OFF")),
            (format!("{device}/availability"), json!("online")),
            (format!("{base}/bridge/state"), json!("online")),
        ] {
            let found = retained
                .iter()
                .filter(|p| p.topic == topic)
                .map(|p| (p.retain, serde_json::from_slice::<Value>(&p.payload).unwrap()))
                .collect::<Vec<_>>();
            assert_eq!(found.len(), 1, "{topic}: {found:?}");
            assert!(found[0].0, "{topic} is retained");
            assert_eq!(found[0].1["state"], expected, "{topic}");
        }
        assert!(
            retained.iter().any(|p| p.topic.starts_with("homeassistant/") && p.retain),
            "discovery is retained"
        );
    }
}

/// Waits until the daemon's log at `path` contains `line`, for at most `seconds`.
async fn logged(path: &std::path::Path, line: &str, seconds: u64) {
    let deadline = std::time::Instant::now() + Wait::from_secs(seconds);
    loop {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        if text.contains(line) {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the daemon did not log {line:?} within {seconds} s"
        );
        tokio::time::sleep(Wait::from_millis(100)).await;
    }
}

#[tokio::test]
async fn mqtt_reply_published_as_the_connection_drops_is_kept_and_published_once_after_reconnection() {
    for protocol in ["3.1.1", "5"] {
        let broker = port();
        let _broker = mosquitto(broker);
        let mut client = BrokerClient::connect(broker).await;
        let link = BrokerLink::start(broker).await;
        let mut w = World::start(false).await;
        let log = w.dir.path().join(format!("kept-reply-{}.log", protocol.replace('.', "")));
        w.log = Some(log.clone());
        // The first final reply of a request waits until the broker connection is lost, so
        // the connection drops exactly as the reply is published.
        w.env
            .push(("ZEESM_TEST_FAULT".into(), "mqtt.reply_connection_lost".into()));
        outage_world(&mut w, protocol, link.port, false).await;
        let base = format!("zeesm/{NETWORK}");
        let ieee = "0x00124b0000000001";
        client.wait(&format!("{base}/{ieee}/availability"), "state", json!("online")).await;
        client
            .publish(
                &format!("{base}/bridge/request/device/interview"),
                json!({"id":ieee,"transaction":"kept"}),
                false,
            )
            .await;
        // The interview finished and its reply is about to be published.
        logged(&log, "a management reply waits until the broker connection is lost", 30).await;
        let finished = w.get("/api/v1/operations").await["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|o| o["action"] == "device.interview")
            .map(|o| o["status"].clone())
            .collect::<Vec<_>>();
        assert_eq!(finished, vec![json!("succeeded")]);
        link.cut();
        client.wait(&format!("{base}/bridge/state"), "state", json!("offline")).await;
        link.restore();
        // Reconnection waits for the growing retry interval (at most a minute).
        let response = format!("{base}/bridge/response/device/interview");
        let mut seen = client.collect_until(&response, "transaction", json!("kept"), 90).await;
        client
            .publish(&format!("{base}/bridge/request/runtime"), json!({"transaction":"barrier"}), false)
            .await;
        seen.extend(
            client
                .collect_until(&format!("{base}/bridge/response/runtime"), "transaction", json!("barrier"), 10)
                .await,
        );
        // The kept reply goes out once, on the new connection.
        assert_eq!(
            bodies(&seen, &response),
            vec![json!({"data":{"id":ieee},"status":"ok","transaction":"kept"})]
        );
        let online = seen
            .iter()
            .position(|p| {
                p.topic == format!("{base}/bridge/state")
                    && serde_json::from_slice::<Value>(&p.payload).is_ok_and(|b| b["state"] == "online")
            })
            .expect("the gateway announced itself online again");
        let answered = seen.iter().position(|p| p.topic == response).unwrap();
        assert!(online < answered, "the reply followed the reconnection");
        let text = std::fs::read_to_string(&log).unwrap();
        assert!(
            !text.contains("the broker connection stayed up"),
            "the reply was held until the connection was lost"
        );
        // The request ran once.
        let interviews = w.get("/api/v1/operations").await["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|o| o["action"] == "device.interview")
            .count();
        assert_eq!(interviews, 1);
    }
}

#[tokio::test]
async fn mqtt_outage_during_a_large_publication_and_removals_recovers_every_retained_topic() {
    for protocol in ["3.1.1", "5"] {
        let broker = port();
        let _broker = mosquitto(broker);
        let mut client = BrokerClient::connect_with_limit(broker, 4 * 1024 * 1024).await;
        let link = BrokerLink::start(broker).await;
        let mut w =
            World::start_extra(false, 0, 200, 0, false, &["--workload", "twelve-properties"]).await;
        outage_world(&mut w, protocol, link.port, true).await;
        let base = format!("zeesm/{NETWORK}");
        // The broker goes away while the first publication is under way.
        let mut published = std::collections::BTreeSet::new();
        tokio::time::timeout(Wait::from_secs(30), async {
            while published.len() < 20 {
                let p = client.rx.recv().await.unwrap();
                if p.topic.starts_with(&format!("{base}/")) && p.topic.ends_with("/availability") {
                    published.insert(p.topic);
                }
            }
        })
        .await
        .unwrap();
        link.cut();
        client.wait(&format!("{base}/bridge/state"), "state", json!("offline")).await;
        // Ten devices are removed meanwhile; their retained topics have to go.
        let resources = mixed_workload_tests::all(&w, "resources").await;
        let removed = resources
            .iter()
            .filter(|r| r["network_id"] == NETWORK)
            .skip(5)
            .take(10)
            .cloned()
            .collect::<Vec<_>>();
        for resource in &removed {
            let id = resource["id"].as_str().unwrap();
            let body = lifecycle_tests::forget_request(&w, id, true).await;
            let receipt: Value = w.submit(&body).await.json().await.unwrap();
            let done = w.complete(receipt["operation_id"].as_str().unwrap()).await;
            assert_eq!(done["status"], "succeeded", "{done}");
        }
        link.restore();
        client.wait_within(&format!("{base}/bridge/state"), "state", json!("online"), 90).await;
        cleanup_drained(&w).await;
        // A new subscriber sees every remaining device's retained topics and none of the removed.
        let mut late = BrokerClient::connect_with_limit(broker, 4 * 1024 * 1024).await;
        let retained = late.retained().await;
        let removed_ieee = removed
            .iter()
            .map(|r| r["external_ids"]["ieee"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>();
        // Discovery object IDs name the component, or the resource for device-wide entities.
        let removed_components = removed
            .iter()
            .flat_map(|r| r["components"].as_array().unwrap().iter())
            .map(|c| c["id"].as_str().unwrap().to_owned())
            .chain(removed.iter().map(|r| r["id"].as_str().unwrap().to_owned()))
            .collect::<Vec<_>>();
        for p in &retained {
            assert!(
                !removed_ieee.iter().any(|ieee| p.topic.contains(ieee.as_str()))
                    && !removed_components.iter().any(|c| p.topic.contains(c.as_str())),
                "retained topic of a removed device: {}",
                p.topic
            );
        }
        let remaining = resources.iter().filter(|r| r["network_id"] == NETWORK).count() - 10;
        let availability = retained
            .iter()
            .filter(|p| p.topic.starts_with(&format!("{base}/")) && p.topic.ends_with("/availability"))
            .count();
        assert_eq!(availability, remaining);
        let states = retained
            .iter()
            .filter(|p| {
                p.topic.starts_with(&format!("{base}/0x")) && p.topic.matches('/').count() == 2
            })
            .count();
        assert_eq!(states, remaining);
        assert!(bodies(&retained, &format!("{base}/bridge/state")) == vec![json!({"state":"online"})]);
    }
}

/// Send one QoS 1 message twice, as a publisher that lost the first acknowledgement does: the
/// second copy carries the same packet identifier and the DUP flag (MQTT 3.1.1 wire format).
async fn publish_with_duplicate(port: u16, topic: &str, payload: &Value) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    fn packet(header: u8, body: &[u8]) -> Vec<u8> {
        let mut out = vec![header];
        let mut length = body.len();
        loop {
            let mut byte = (length % 128) as u8;
            length /= 128;
            if length > 0 {
                byte |= 128;
            }
            out.push(byte);
            if length == 0 {
                break;
            }
        }
        out.extend_from_slice(body);
        out
    }
    let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let id = format!("duplicate-{}", Uuid::new_v4().simple());
    let mut connect = vec![0, 4, b'M', b'Q', b'T', b'T', 4, 0x02, 0, 30];
    connect.extend((id.len() as u16).to_be_bytes());
    connect.extend(id.as_bytes());
    stream.write_all(&packet(0x10, &connect)).await.unwrap();
    let mut connack = [0u8; 4];
    stream.read_exact(&mut connack).await.unwrap();
    assert_eq!(connack, [0x20, 2, 0, 0]);
    let mut publish = (topic.len() as u16).to_be_bytes().to_vec();
    publish.extend(topic.as_bytes());
    publish.extend([0, 7]);
    publish.extend(payload.to_string().as_bytes());
    for header in [0x32, 0x3a] {
        stream.write_all(&packet(header, &publish)).await.unwrap();
    }
    for _ in 0..2 {
        let mut ack = [0u8; 4];
        stream.read_exact(&mut ack).await.unwrap();
        assert_eq!(ack, [0x40, 2, 0, 7]);
    }
    stream.write_all(&[0xe0, 0]).await.unwrap();
}

#[tokio::test]
async fn mqtt_duplicate_request_deliveries_are_answered_once_and_retries_idempotently() {
    for protocol in ["3.1.1", "5"] {
        let broker = port();
        let _broker = mosquitto(broker);
        let mut client = BrokerClient::connect_with_limit(broker, 4 * 1024 * 1024).await;
        // The interview takes two seconds, so the second copy arrives while it runs.
        let mut w = World::start_options(false, 2000).await;
        outage_world(&mut w, protocol, broker, false).await;
        let base = format!("zeesm/{NETWORK}");
        let ieee = "0x00124b0000000001";
        client.wait(&format!("{base}/{ieee}/availability"), "state", json!("online")).await;
        let topic = format!("{base}/bridge/request/device/interview");
        let response = format!("{base}/bridge/response/device/interview");
        let request = json!({"id":ieee,"transaction":"duplicate"});
        publish_with_duplicate(broker, &topic, &request).await;
        let mut seen = client.collect_until(&response, "transaction", json!("duplicate"), 30).await;
        assert_eq!(
            seen.iter().filter(|p| p.topic == topic).count(),
            2,
            "the broker delivered both copies"
        );
        client
            .publish(&format!("{base}/bridge/request/runtime"), json!({"transaction":"barrier"}), false)
            .await;
        seen.extend(
            client
                .collect_until(&format!("{base}/bridge/response/runtime"), "transaction", json!("barrier"), 10)
                .await,
        );
        let expected = json!({"data":{"id":ieee},"status":"ok","transaction":"duplicate"});
        // The copy that arrived while the interview ran joined it: one answer, one interview.
        assert_eq!(bodies(&seen, &response), vec![expected.clone()]);
        // The inventory said the interview was in progress, then that it succeeded.
        let states = bodies(&seen, &format!("{base}/bridge/devices"))
            .into_iter()
            .filter_map(|devices| {
                devices
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|d| d["ieee_address"] == ieee)
                    .map(|d| (d["interview_state"].clone(), d["interviewing"].clone()))
            })
            .collect::<Vec<_>>();
        assert!(states.contains(&(json!("IN_PROGRESS"), json!(true))), "{states:?}");
        assert_eq!(states.last(), Some(&(json!("SUCCESSFUL"), json!(false))), "{states:?}");
        let interviews = || async {
            w.get("/api/v1/operations").await["items"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|o| o["action"] == "device.interview")
                .count()
        };
        assert_eq!(interviews().await, 1);
        // Copies delivered after the answer are each answered the same, without another
        // interview.
        publish_with_duplicate(broker, &topic, &request).await;
        let mut again = client.collect_until(&response, "transaction", json!("duplicate"), 10).await;
        client
            .publish(&format!("{base}/bridge/request/runtime"), json!({"transaction":"barrier-2"}), false)
            .await;
        again.extend(
            client
                .collect_until(&format!("{base}/bridge/response/runtime"), "transaction", json!("barrier-2"), 10)
                .await,
        );
        assert_eq!(bodies(&again, &response), vec![expected.clone(), expected]);
        assert_eq!(interviews().await, 1);
        // The same transaction with other input is a conflict, not a retry.
        let conflict = management_call(
            &mut client,
            &base,
            "device/interview",
            json!({"id":"0x00124b0000000002","transaction":"duplicate"}),
        )
        .await;
        assert_eq!(conflict["status"], "error", "{conflict}");
        assert_eq!(interviews().await, 1);
    }
}

#[tokio::test]
async fn mqtt_clean_session_drops_commands_queued_for_an_earlier_persistent_session() {
    use rumqttc::{AsyncClient, Event, Incoming, MqttOptions};
    for protocol in ["3.1.1", "5"] {
        let broker = port();
        let _broker = mosquitto(broker);
        let mut client = BrokerClient::connect(broker).await;
        let mut w = World::start(false).await;
        let config = zeesm::config::Config::load(&w.config).unwrap();
        let base = format!("zeesm/{NETWORK}");
        let device = format!("{base}/0x00124b0000000001");
        // An earlier persistent session under the gateway's client ID for this network,
        // subscribed to the command topics, then gone.
        let mut options =
            MqttOptions::new(format!("{}-{NETWORK}", config.mqtt.client_id), "127.0.0.1", broker);
        options.set_clean_session(false);
        let (stale, mut events) = AsyncClient::new(options, 8);
        stale.subscribe(format!("{base}/+/set"), QoS::AtLeastOnce).await.unwrap();
        tokio::time::timeout(Wait::from_secs(5), async {
            loop {
                if let Event::Incoming(Incoming::SubAck(_)) = events.poll().await.unwrap() {
                    break;
                }
            }
        })
        .await
        .unwrap();
        // A clean DISCONNECT keeps the persistent session on the broker.
        stale.disconnect().await.unwrap();
        tokio::time::timeout(Wait::from_secs(5), async {
            loop {
                if let Event::Outgoing(rumqttc::Outgoing::Disconnect) = events.poll().await.unwrap() {
                    break;
                }
            }
        })
        .await
        .unwrap();
        drop(events);
        // A command the broker keeps for that session.
        client.publish(&format!("{device}/set"), json!({"state":"ON"}), false).await;
        client.wait(&format!("{device}/set"), "state", json!("ON")).await;
        outage_world(&mut w, protocol, broker, false).await;
        client.wait(&format!("{device}/availability"), "state", json!("online")).await;
        let barrier =
            management_call(&mut client, &base, "runtime", json!({"transaction":"session"})).await;
        assert_eq!(barrier["status"], "ok", "{barrier}");
        // The clean session discarded it: no switch command ran.
        let switched = || async {
            w.get("/api/v1/operations").await["items"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|o| o["action"].as_str().is_some_and(|a| a.starts_with("switch.")))
                .count()
        };
        assert_eq!(switched().await, 0);
        // A live command runs before the next request is read.
        client.publish(&format!("{device}/set"), json!({"state":"ON"}), false).await;
        let barrier =
            management_call(&mut client, &base, "runtime", json!({"transaction":"live"})).await;
        assert_eq!(barrier["status"], "ok", "{barrier}");
        assert_eq!(switched().await, 1);
    }
}

#[tokio::test]
async fn mqtt_inbound_overload_rejects_messages_beyond_the_bounded_queue_and_stays_responsive() {
    for protocol in ["3.1.1", "5"] {
        let broker = port();
        let _broker = mosquitto(broker);
        let mut client = BrokerClient::connect(broker).await;
        let mut w = World::start(false).await;
        let log = w.dir.path().join(format!("overload-{}.log", protocol.replace('.', "")));
        w.log = Some(log.clone());
        // Each commit admitting an operation takes three seconds, so the connector waits while
        // the broker delivers the flood.
        w.env
            .push(("ZEESM_TEST_ADMISSION_COMMIT_MS".into(), "3000".into()));
        outage_world(&mut w, protocol, broker, false).await;
        let base = format!("zeesm/{NETWORK}");
        let device = format!("{base}/0x00124b0000000001");
        client.wait(&format!("{device}/availability"), "state", json!("online")).await;
        let (_, component) = w.component().await;
        let off = execute(&w, "component", &component, "switch.set", json!({"on":false})).await;
        assert_eq!(off["status"], "succeeded", "{off}");
        // One publisher, so the broker delivers in this order: a command the connector admits,
        // then a thousand refused ones while it waits; at most 128 messages wait per network.
        let mut options = rumqttc::MqttOptions::new(format!("flood-{}", Uuid::new_v4()), "127.0.0.1", broker);
        options.set_keep_alive(Wait::from_secs(10));
        let (flood, mut events) = rumqttc::AsyncClient::new(options, 64);
        let poller = tokio::spawn(async move { while events.poll().await.is_ok() {} });
        flood
            .publish(format!("{device}/set"), QoS::AtMostOnce, false, r#"{"state":"ON"}"#)
            .await
            .unwrap();
        for _ in 0..1000 {
            flood
                .publish(format!("{device}/set"), QoS::AtMostOnce, false, r#"{"state":"BOGUS"}"#)
                .await
                .unwrap();
        }
        let mut seen = client.collect_until(&device, "state", json!("ON"), 60).await;
        client
            .publish(&format!("{base}/bridge/request/runtime"), json!({"transaction":"overload"}), false)
            .await;
        seen.extend(
            client
                .collect_until(&format!("{base}/bridge/response/runtime"), "transaction", json!("overload"), 60)
                .await,
        );
        poller.abort();
        let refused = bodies(&seen, &format!("{base}/bridge/event"))
            .into_iter()
            .filter(|e| e["type"] == "command_refused")
            .count();
        assert!((1..=128).contains(&refused), "{refused} refusals");
        let text = std::fs::read_to_string(&log).unwrap();
        assert!(
            text.contains("MQTT inbound capacity exhausted"),
            "the rejected excess is logged"
        );
    }
}
