//! The documented subscription guarantees, end to end: snapshot then live, resume after a
//! cursor, gaps, live subscriptions without a snapshot, unsubscribe, limits, overload and
//! authorization filtering. Every frame is also validated against the published contract.
use super::api_contract_tests::{Client, Contract, at};
use super::*;
use std::collections::BTreeSet;

fn seq(cursor: &Value) -> u64 {
    cursor["seq"].as_str().unwrap().parse().unwrap()
}
fn cursor(frame: &Value) -> Value {
    frame["params"]["change"]["cursor"].clone()
}
/// The (epoch, seq) pair clients deduplicate changes by.
fn key(frame: &Value) -> (String, u64) {
    let at = cursor(frame);
    (at["epoch"].as_str().unwrap().to_owned(), seq(&at))
}
/// A change frame that reports `operation` finished.
fn finished(frame: &Value, operation: &Value) -> bool {
    let change = &frame["params"]["change"];
    change["kind"] == "operation"
        && change["data"]["operation_id"] == *operation
        && !matches!(
            change["data"]["status"].as_str(),
            Some("queued" | "running")
        )
}
/// Changes delivered for one subscription are in increasing cursor order within one epoch,
/// after `after`.
fn ordered(frames: &[Value], sid: &Value, after: &Value) {
    let mut last = seq(after);
    for frame in frames.iter().filter(|f| f["method"] == "stream.change") {
        assert_eq!(&frame["params"]["subscription_id"], sid, "{frame}");
        let at = cursor(frame);
        assert_eq!(at["epoch"], after["epoch"], "{frame}");
        assert!(seq(&at) > last, "{frame} is not after {last}");
        last = seq(&at);
    }
}
async fn submit(w: &World, component: &str, on: bool) -> Value {
    let response = w
        .submit_settled(&request(
            "component",
            component,
            "switch.set",
            json!({"on":on}),
        ))
        .await;
    assert_eq!(response.status(), 202);
    response.json::<Value>().await.unwrap()["operation_id"].clone()
}
async fn issue(w: &World, principal: &str, scopes: &[&str], resources: &[&str]) -> String {
    let response = w
        .client
        .post(format!("{}/api/v1/credentials", w.url))
        .bearer_auth(&w.token)
        .json(&json!({"request_id":Uuid::new_v4(),"admit_before":at(1),"principal":principal,"scopes":scopes,"resources":resources}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    response.json::<Value>().await.unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[tokio::test]
async fn snapshot_then_live_and_resume_after_a_cursor_deliver_every_change_in_order() {
    let w = World::start(false).await;
    let c = Contract::load(&w).await;
    let (resource, component) = w.component().await;
    let filter = json!({"resources":[resource],"kinds":["state","operation"]});
    let mut ws = Client::open(&c, &w, &w.token).await;
    let receipt = ws.call("stream.subscribe", json!({"filter":filter})).await;
    assert_eq!(receipt["mode"], "snapshot");
    let sid = receipt["subscription_id"].clone();
    let snapshot = ws.until(|f| f["method"] == "stream.snapshot.end").await;
    assert_eq!(snapshot[0]["method"], "stream.snapshot.begin");
    let start = snapshot[0]["params"]["at"].clone();
    assert_eq!(snapshot.last().unwrap()["params"]["at"], start);
    let components = w.get(&format!("/api/v1/resources/{resource}")).await["components"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap().to_owned())
        .collect::<BTreeSet<_>>();
    let mut readings = 0;
    for page in snapshot
        .iter()
        .filter(|f| f["method"] == "stream.snapshot.page")
    {
        let data = &page["params"]["data"];
        assert_eq!(data["at"], start);
        assert!(
            data["resources"]
                .as_array()
                .unwrap()
                .iter()
                .all(|r| r["id"] == json!(resource))
        );
        for path in data["state"].as_object().unwrap().keys() {
            let component = path.split('/').next().unwrap();
            assert!(
                components.contains(component),
                "{path} is outside the filter"
            );
            readings += 1;
        }
    }
    assert!(readings > 0, "the snapshot carries the device's readings");
    // Live changes follow the snapshot cursor in order.
    let first = submit(&w, &component, true).await;
    let live = ws.until(|f| finished(f, &first)).await;
    ordered(&live, &sid, &start);
    assert!(live.iter().any(|f| {
        let change = &f["params"]["change"];
        change["kind"] == "state"
            && change["data"]["changes"][0]["path"] == format!("{component}/on")
            && change["data"]["changes"][0]["observation"]["value"] == true
    }));
    let delivered = live.iter().map(key).collect::<BTreeSet<_>>();
    let last = cursor(live.last().unwrap());
    ws.socket.close(None).await.unwrap();
    // A change made while disconnected is replayed on resume.
    let missed = submit(&w, &component, false).await;
    w.complete(missed.as_str().unwrap()).await;
    let mut resumed = Client::open(&c, &w, &w.token).await;
    let receipt = resumed
        .call("stream.subscribe", json!({"filter":filter,"after":start}))
        .await;
    assert_eq!(receipt["mode"], "replay");
    let replayed = resumed.until(|f| finished(f, &missed)).await;
    assert!(
        replayed.iter().all(|f| f["method"] == "stream.change"),
        "a replay holds no snapshot"
    );
    ordered(&replayed, &receipt["subscription_id"], &start);
    // Resuming from an earlier cursor repeats what was delivered; clients deduplicate by
    // (epoch, seq).
    let again = replayed.iter().map(key).collect::<BTreeSet<_>>();
    assert!(delivered.is_subset(&again));
    // Resuming after the last delivered change replays only the later ones.
    let mut later = Client::open(&c, &w, &w.token).await;
    let receipt = later
        .call("stream.subscribe", json!({"filter":filter,"after":last}))
        .await;
    assert_eq!(receipt["mode"], "replay");
    let tail = later.until(|f| finished(f, &missed)).await;
    ordered(&tail, &receipt["subscription_id"], &last);
    assert!(tail.iter().all(|f| !delivered.contains(&key(f))));
    c.finish();
}

#[tokio::test]
async fn foreign_future_and_pre_restart_cursors_restart_with_a_gap() {
    let mut w = World::start(false).await;
    let c = Contract::load(&w).await;
    let (resource, component) = w.component().await;
    let filter = json!({"resources":[resource],"kinds":["state","operation"]});
    let current = w.get("/api/v1/resources").await["at"].clone();
    let foreign = json!({"epoch":Uuid::new_v4(),"seq":"1"});
    let future = json!({"epoch":current["epoch"],"seq":(seq(&current) + 1_000_000).to_string()});
    for after in [&foreign, &future] {
        let mut ws = Client::open(&c, &w, &w.token).await;
        let receipt = ws
            .call("stream.subscribe", json!({"filter":filter,"after":after}))
            .await;
        assert_eq!(receipt["mode"], "snapshot");
        let frames = ws.until(|f| f["method"] == "stream.snapshot.end").await;
        let methods = frames
            .iter()
            .map(|f| f["method"].as_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(methods[0], "stream.gap", "the gap precedes the snapshot");
        assert_eq!(frames[0]["params"]["reason"], "history_unavailable");
        assert_eq!(methods[1], "stream.snapshot.begin");
        assert_eq!(frames[1]["params"]["at"]["epoch"], current["epoch"]);
    }
    // Without a snapshot the subscription goes live at the current cursor after the gap.
    let mut ws = Client::open(&c, &w, &w.token).await;
    let receipt = ws
        .call(
            "stream.subscribe",
            json!({"filter":filter,"after":foreign,"snapshot":false}),
        )
        .await;
    assert_eq!(receipt["mode"], "live");
    let gap = ws.notice().await.unwrap();
    assert_eq!(
        (gap["method"].as_str(), gap["params"]["reason"].as_str()),
        (Some("stream.gap"), Some("history_unavailable"))
    );
    let operation = submit(&w, &component, true).await;
    let live = ws.until(|f| finished(f, &operation)).await;
    ordered(&live, &receipt["subscription_id"], &receipt["at"]);
    ws.socket.close(None).await.unwrap();
    // There is no replay across a restart: the old epoch's cursor needs a snapshot.
    let before = cursor(live.last().unwrap());
    w.restart().await;
    let mut ws = Client::open(&c, &w, &w.token).await;
    ws.call("stream.subscribe", json!({"filter":filter,"after":before}))
        .await;
    let frames = ws.until(|f| f["method"] == "stream.snapshot.end").await;
    assert_eq!(frames[0]["method"], "stream.gap");
    assert_ne!(frames[1]["params"]["at"]["epoch"], before["epoch"]);
    c.finish();
}

#[tokio::test]
async fn live_subscriptions_start_at_their_cursor_and_unsubscribe_stops_delivery() {
    let w = World::start(false).await;
    let c = Contract::load(&w).await;
    let (resource, component) = w.component().await;
    let filter = json!({"resources":[resource],"kinds":["state","operation"]});
    let mut ws = Client::open(&c, &w, &w.token).await;
    let first = ws
        .call(
            "stream.subscribe",
            json!({"filter":filter,"snapshot":false}),
        )
        .await;
    assert_eq!(first["mode"], "live");
    let second = ws
        .call(
            "stream.subscribe",
            json!({"filter":filter,"snapshot":false}),
        )
        .await;
    let operation = submit(&w, &component, true).await;
    let frames = ws.until(|f| finished(f, &operation)).await;
    assert!(
        frames.iter().all(|f| f["method"] == "stream.change"),
        "a live subscription takes no snapshot"
    );
    for receipt in [&first, &second] {
        let own = frames
            .iter()
            .filter(|f| f["params"]["subscription_id"] == receipt["subscription_id"])
            .cloned()
            .collect::<Vec<_>>();
        assert!(!own.is_empty());
        ordered(&own, &receipt["subscription_id"], &receipt["at"]);
    }
    assert_eq!(
        ws.call(
            "stream.unsubscribe",
            json!({"subscription_id":first["subscription_id"]})
        )
        .await,
        json!({})
    );
    // Changes sent before the response belong to the time both were active.
    ws.notices.clear();
    // The second subscription still delivers; the first delivers nothing more.
    let operation = submit(&w, &component, false).await;
    let after = ws
        .until(|f| {
            f["params"]["subscription_id"] == second["subscription_id"] && finished(f, &operation)
        })
        .await;
    assert!(
        after
            .iter()
            .all(|f| f["params"]["subscription_id"] != first["subscription_id"]),
        "an ended subscription delivered a change"
    );
    // Ending a subscription that no longer exists is not an error.
    assert_eq!(
        ws.call(
            "stream.unsubscribe",
            json!({"subscription_id":first["subscription_id"]})
        )
        .await,
        json!({})
    );
    let refused = ws
        .request(
            "stream.unsubscribe",
            json!({"subscription_id":"not-a-uuid"}),
        )
        .await;
    assert_eq!(refused["error"]["code"], -32602);
    c.finish();
}

#[tokio::test]
async fn subscription_limits_and_malformed_requests_are_refused() {
    let w = World::start(false).await;
    let c = Contract::load(&w).await;
    let (resource, _) = w.component().await;
    let mut ws = Client::open(&c, &w, &w.token).await;
    // Eight per connection, the log follower included.
    let follower = ws.call("logs.follow", json!({})).await;
    for _ in 0..7 {
        ws.call(
            "stream.subscribe",
            json!({"filter":{"kinds":["network"]},"snapshot":false}),
        )
        .await;
    }
    let refused = ws
        .request(
            "stream.subscribe",
            json!({"filter":{"kinds":["network"]},"snapshot":false}),
        )
        .await;
    assert_eq!(refused["error"]["code"], -32000);
    assert_eq!(refused["error"]["data"]["code"], "resource_limit");
    ws.call(
        "logs.unfollow",
        json!({"subscription_id":follower["subscription_id"]}),
    )
    .await;
    ws.call(
        "stream.subscribe",
        json!({"filter":{"kinds":["network"]},"snapshot":false}),
    )
    .await;
    let mut ws = Client::open(&c, &w, &w.token).await;
    let ids = (0..257).map(|_| Uuid::new_v4()).collect::<Vec<_>>();
    let kinds = (0..18).map(|n| format!("kind{n}")).collect::<Vec<_>>();
    for (params, code, application) in [
        (
            json!({"filter":{"resources":ids}}),
            -32602,
            "invalid_arguments",
        ),
        (
            json!({"filter":{"kinds":kinds}}),
            -32602,
            "invalid_arguments",
        ),
        (
            json!({"filter":{"kinds":["states"]}}),
            -32602,
            "invalid_arguments",
        ),
        (
            json!({"filter":{"devices":[resource]}}),
            -32602,
            "invalid_arguments",
        ),
        (
            json!({"filter":{},"since":"1"}),
            -32602,
            "invalid_arguments",
        ),
        (
            json!({"filter":{},"snapshot":"no"}),
            -32602,
            "invalid_arguments",
        ),
        (
            json!({"filter":{},"after":{"epoch":"x","seq":"1"}}),
            -32602,
            "invalid_arguments",
        ),
        (
            json!({"filter":{"resources":[Uuid::new_v4()]}}),
            -32000,
            "permission_denied",
        ),
    ] {
        let response = ws.request("stream.subscribe", params.clone()).await;
        assert_eq!(response["error"]["code"], code, "{params}: {response}");
        assert_eq!(
            response["error"]["data"]["code"], application,
            "{params}: {response}"
        );
    }
    // Every documented change kind is accepted.
    let documented = c.document_kinds();
    ws.call(
        "stream.subscribe",
        json!({"filter":{"kinds":documented},"snapshot":false}),
    )
    .await;
    c.finish();
}

#[tokio::test]
async fn subscriptions_deliver_only_what_their_principal_may_read() {
    // Odd emulated devices are switches: two of the three.
    let w = World::start_fixture(false, 0, 3).await;
    let c = Contract::load(&w).await;
    let resources = w.get("/api/v1/resources").await["items"]
        .as_array()
        .unwrap()
        .clone();
    let switch = |r: &Value| {
        r["components"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["key"] == "output")
            .map(|c| c["id"].as_str().unwrap().to_owned())
    };
    let switches = resources
        .iter()
        .filter_map(|r| switch(r).map(|id| (r, id)))
        .collect::<Vec<_>>();
    let [(own, own_switch), (other, other_switch)] = &switches[..] else {
        panic!("two switches expected: {switches:?}");
    };
    let (own_switch, other_switch) = (own_switch.clone(), other_switch.clone());
    let scoped = issue(
        &w,
        "scoped-reader",
        &["read"],
        &[own["id"].as_str().unwrap()],
    )
    .await;
    let global = issue(&w, "global-reader", &["read"], &[]).await;
    let mut device = Client::open(&c, &w, &scoped).await;
    let refused = device
        .request(
            "stream.subscribe",
            json!({"filter":{"resources":[other["id"]]}}),
        )
        .await;
    assert_eq!(refused["error"]["data"]["code"], "permission_denied");
    let receipt = device.call("stream.subscribe", json!({})).await;
    let snapshot = device.until(|f| f["method"] == "stream.snapshot.end").await;
    for page in snapshot
        .iter()
        .filter(|f| f["method"] == "stream.snapshot.page")
    {
        for r in page["params"]["data"]["resources"].as_array().unwrap() {
            assert_eq!(
                r["id"], own["id"],
                "a snapshot listed an unauthorized device"
            );
        }
    }
    let mut reader = Client::open(&c, &w, &global).await;
    reader
        .call(
            "stream.subscribe",
            json!({"filter":{"kinds":["state","operation","configuration","catalog","radio_check"]},"snapshot":false}),
        )
        .await;
    let mut admin = Client::open(&c, &w, &w.token).await;
    admin
        .call(
            "stream.subscribe",
            json!({"filter":{"kinds":["configuration","operation"]},"snapshot":false}),
        )
        .await;
    // A settings change reaches configuration authority only.
    let current = w.get("/api/v1/configuration").await;
    let document = current["document"]
        .as_str()
        .unwrap()
        .replace("Test network", "Renamed for streams");
    let mut apply = request(
        "service",
        "daemon",
        "configuration.apply",
        json!({"document":document}),
    );
    apply["expected_revision"] = current["revision"].clone();
    apply["timeout_ms"] = json!(120000);
    let response = w.submit_settled(&apply).await;
    assert_eq!(response.status(), 202);
    let applied = response.json::<Value>().await.unwrap()["operation_id"].clone();
    let outcome = w.complete(applied.as_str().unwrap()).await;
    assert_eq!(outcome["status"], "succeeded", "{outcome}");
    // The settings change follows the operation's outcome.
    let changes = admin
        .until(|f| f["params"]["change"]["kind"] == "configuration")
        .await;
    assert!(changes.iter().any(|f| finished(f, &applied)));
    let current = w.get("/api/v1/configuration").await;
    assert_eq!(
        changes.last().unwrap()["params"]["change"]["data"],
        json!({"revision":current["revision"],"fingerprint":current["fingerprint"]})
    );
    // Another principal's command: its device state reaches readers of the device, its
    // operation record only the submitter and administrators.
    let other_command = submit(&w, &other_switch, true).await;
    let own_command = submit(&w, &own_switch, true).await;
    let seen = reader
        .until(|f| {
            let change = &f["params"]["change"];
            change["kind"] == "state" && change["target"]["id"] == json!(own_switch)
        })
        .await;
    for frame in &seen {
        let kind = frame["params"]["change"]["kind"].as_str().unwrap();
        assert!(
            !matches!(
                kind,
                "configuration" | "catalog" | "operation" | "radio_check"
            ),
            "a reader received a {kind} change: {frame}"
        );
    }
    let seen = device
        .until(|f| {
            let change = &f["params"]["change"];
            change["kind"] == "state" && change["target"]["id"] == json!(own_switch)
        })
        .await;
    for frame in &seen {
        assert_eq!(
            frame["params"]["subscription_id"],
            receipt["subscription_id"]
        );
        let change = &frame["params"]["change"];
        assert_ne!(change["target"]["id"], json!(other_switch), "{frame}");
        assert_ne!(change["kind"], "operation", "{frame}");
        assert_ne!(change["kind"], "configuration", "{frame}");
    }
    w.complete(other_command.as_str().unwrap()).await;
    w.complete(own_command.as_str().unwrap()).await;
    // A revoked principal's subscription ends with an access gap and the connection closes.
    let response = w
        .client
        .post(format!("{}/api/v1/credentials/scoped-reader/revoke", w.url))
        .bearer_auth(&w.token)
        .json(&json!({"request_id":Uuid::new_v4(),"admit_before":at(1)}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 202);
    submit(&w, &own_switch, false).await;
    let mut gap = None;
    while let Some(frame) = device.notice().await {
        assert_ne!(
            frame["method"], "stream.change",
            "a revoked principal received {frame}"
        );
        if frame["method"] == "stream.gap" {
            gap = Some(frame["params"]["reason"].clone());
        }
    }
    assert_eq!(gap, Some(json!("access_revoked")));
    c.finish();
}

#[tokio::test]
async fn a_stalled_live_reader_is_disconnected_and_resumes_after_a_gap() {
    let w = World::start_reporting(false, 0, 2, 1000).await;
    let c = Contract::load(&w).await;
    // A small receive window makes the daemon's writes stall once this reader stops.
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.set_recv_buffer_size(4096).unwrap();
    let address = w.url.trim_start_matches("http://").parse().unwrap();
    let stream = socket.connect(address).await.unwrap();
    let mut handshake = (w.url.replace("http:", "ws:") + "/api/v1/ws")
        .into_client_request()
        .unwrap();
    handshake.headers_mut().insert(
        "Authorization",
        format!("Bearer {}", w.token).parse().unwrap(),
    );
    handshake
        .headers_mut()
        .insert("Sec-WebSocket-Protocol", "zeesm.v1".parse().unwrap());
    let (mut socket, _) = tokio_tungstenite::client_async(
        handshake,
        tokio_tungstenite::MaybeTlsStream::Plain(stream),
    )
    .await
    .unwrap();
    socket
        .send(Message::Text(
            json!({"jsonrpc":"2.0","id":"live","method":"stream.subscribe","params":{"filter":{"kinds":["state"]},"snapshot":false}})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
    let mut last = Value::Null;
    while last.is_null() {
        let frame = super::api_contract_tests::next_frame(&mut socket)
            .await
            .unwrap();
        if frame["method"] == "stream.change" {
            c.frame(None, &frame);
            last = cursor(&frame);
        }
    }
    // Stop reading. The daemon's write stalls and is bounded to ten seconds; then it closes
    // the connection, which leaves the API's stream count.
    let stopped = std::time::Instant::now();
    loop {
        let runtime = w.get("/api/v1/runtime").await;
        if runtime["connector_status"]["api"]["clients"] == 0 {
            break;
        }
        assert!(
            stopped.elapsed() < Wait::from_secs(90),
            "a stalled reader stayed connected"
        );
        tokio::time::sleep(Wait::from_millis(500)).await;
    }
    // What was already buffered can still be read; then the stream ends (a stream that
    // stayed open would leave `next_frame` waiting and fail it).
    while let Some(frame) = super::api_contract_tests::next_frame(&mut socket).await {
        c.frame(None, &frame);
        if frame["method"] == "stream.gap" {
            assert_eq!(frame["params"]["reason"], "history_unavailable");
        }
        if frame["method"] == "stream.change" {
            last = cursor(&frame);
        }
    }
    // Once the replay ring's 8,192 changes have moved past the reader's cursor, resuming from
    // it says so before continuing live.
    loop {
        let current = w.get("/api/v1/resources").await["at"].clone();
        if seq(&current) > seq(&last) + 8192 {
            break;
        }
        assert!(stopped.elapsed() < Wait::from_secs(120), "reports stopped");
        tokio::time::sleep(Wait::from_millis(500)).await;
    }
    let mut ws = Client::open(&c, &w, &w.token).await;
    let receipt = ws
        .call(
            "stream.subscribe",
            json!({"filter":{"kinds":["state"]},"after":last,"snapshot":false}),
        )
        .await;
    assert_eq!(receipt["mode"], "live");
    let gap = ws.notice().await.unwrap();
    assert_eq!(gap["method"], "stream.gap");
    assert_eq!(gap["params"]["reason"], "history_unavailable");
    let next = ws.until(|f| f["method"] == "stream.change").await;
    assert!(seq(&cursor(next.last().unwrap())) > seq(&receipt["at"]));
    c.finish();
}

#[tokio::test]
async fn equivalent_snapshots_share_one_of_the_two_process_wide_slots() {
    let mut w = World::start(false).await;
    // Each snapshot's delivery is held open after its first notification.
    w.env
        .push(("ZEESM_TEST_SNAPSHOT_HOLD_MS".into(), "4000".into()));
    w.restart().await;
    let c = Contract::load(&w).await;
    let mut first = Client::open(&c, &w, &w.token).await;
    let mut second = Client::open(&c, &w, &w.token).await;
    let mut third = Client::open(&c, &w, &w.token).await;
    let mut fourth = Client::open(&c, &w, &w.token).await;
    let state = json!({"filter":{"kinds":["state"]}});
    assert_eq!(
        first.call("stream.subscribe", state.clone()).await["mode"],
        "snapshot"
    );
    second
        .call("stream.subscribe", json!({"filter":{"kinds":["network"]}}))
        .await;
    // Both slots are held: a different snapshot is refused ...
    let refused = third
        .request(
            "stream.subscribe",
            json!({"filter":{"kinds":["resource.upsert"]}}),
        )
        .await;
    assert_eq!(
        refused["error"]["data"]["code"], "resource_limit",
        "{refused}"
    );
    // ... and an equivalent one shares the first one's frozen pages.
    assert_eq!(
        fourth.call("stream.subscribe", state).await["mode"],
        "snapshot"
    );
    let mut cursors = vec![];
    for client in [&mut first, &mut second, &mut fourth] {
        let frames = client.until(|f| f["method"] == "stream.snapshot.end").await;
        assert_eq!(frames[0]["method"], "stream.snapshot.begin");
        cursors.push(frames[0]["params"]["at"].clone());
    }
    assert_eq!(cursors[0], cursors[2], "the shared snapshot has one cursor");
    // Delivered snapshots release their slots once each delivery task has ended.
    let mut released = false;
    for _ in 0..20 {
        let after = third
            .request(
                "stream.subscribe",
                json!({"filter":{"kinds":["resource.upsert"]}}),
            )
            .await;
        if after.get("error").is_none() {
            released = true;
            break;
        }
        assert_eq!(after["error"]["data"]["code"], "resource_limit", "{after}");
        tokio::time::sleep(Wait::from_millis(50)).await;
    }
    assert!(released, "the delivered snapshots kept their slots");
    c.finish();
}
