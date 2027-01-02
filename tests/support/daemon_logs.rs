use super::*;
type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// Add a credential limited to `networks` and `resources`; the caller restarts the daemon.
fn credential(
    w: &World,
    principal: &str,
    scopes: &[&str],
    networks: &[&str],
    resources: &[&str],
) -> String {
    let token = hex::encode(rand::random::<[u8; 32]>());
    let path = w.dir.path().join(format!("{principal}.token"));
    std::fs::write(&path, &token).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let mut config = std::fs::read_to_string(&w.config).unwrap();
    config.push_str(&format!(
        "\n[[api.credentials]]\nprincipal={principal:?}\ntoken_file={:?}\nscopes={scopes:?}\nnetworks={networks:?}\nresources={resources:?}\n",
        path.to_string_lossy()
    ));
    std::fs::write(&w.config, config).unwrap();
    token
}
async fn logs(w: &World, token: &str, query: &str) -> (StatusCode, Value) {
    for _ in 0..50 {
        let response = w
            .client
            .get(format!("{}/api/v1/logs{query}", w.url))
            .bearer_auth(token)
            .send()
            .await
            .unwrap();
        if response.status() == StatusCode::TOO_MANY_REQUESTS {
            tokio::time::sleep(Wait::from_millis(100)).await;
            continue;
        }
        return (response.status(), response.json().await.unwrap());
    }
    panic!("{query}: the request budget did not refill");
}
/// Every retained line visible to `token` under `query`, oldest first, page by page.
async fn retained(w: &World, token: &str, query: &str) -> Vec<Value> {
    let (mut lines, mut after) = (vec![], 0);
    for _ in 0..8 {
        let (status, page) = logs(w, token, &format!("?after={after}&limit=250{query}")).await;
        assert_eq!(status, 200, "{page}");
        // The first page starts at the oldest retained line; later pages continue it.
        assert!(after == 0 || page["gap"] == false, "{page}");
        assert!(items(&page).len() <= 250);
        lines.extend(items(&page).iter().cloned());
        after = seq(&page["next_after"]);
        if page["more"] != true {
            return lines;
        }
    }
    panic!("more pages than the ring holds");
}
fn items(page: &Value) -> &Vec<Value> {
    page["items"].as_array().unwrap()
}
fn seq(value: &Value) -> u64 {
    value.as_str().unwrap().parse().unwrap()
}
async fn connect(w: &World, token: &str) -> Socket {
    let mut request = (w.url.replace("http:", "ws:") + "/api/v1/ws")
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("Authorization", format!("Bearer {token}").parse().unwrap());
    request
        .headers_mut()
        .insert("Sec-WebSocket-Protocol", "zeesm.v1".parse().unwrap());
    connect_async(request).await.unwrap().0
}
async fn next(socket: &mut Socket) -> Value {
    loop {
        match tokio::time::timeout(Wait::from_secs(10), socket.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
        {
            Message::Text(text) => return serde_json::from_str(&text).unwrap(),
            Message::Ping(payload) => socket.send(Message::Pong(payload)).await.unwrap(),
            other => panic!("unexpected message {other:?}"),
        }
    }
}
async fn call(socket: &mut Socket, id: &str, method: &str, params: Value) {
    socket
        .send(Message::Text(
            json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
}
/// The reply to request `id`, with every notification received before it.
async fn reply(socket: &mut Socket, id: &str) -> (Value, Vec<Value>) {
    let mut notifications = vec![];
    loop {
        let message = next(socket).await;
        if message["id"] == id {
            return (message, notifications);
        }
        notifications.push(message);
    }
}

#[cfg(feature = "ui")]
#[tokio::test]
async fn the_setup_code_reaches_standard_error_but_never_the_logs_api() {
    let mut w = World::start(false).await;
    let log = w.dir.path().join("daemon.log");
    w.log = Some(log.clone());
    let mut config: zeesm::config::Config =
        toml::from_str(&std::fs::read_to_string(&w.config).unwrap()).unwrap();
    config.ui.enabled = true;
    config.ui.assets_dir = super::ui_package_tests::package(&w);
    std::fs::write(&w.config, toml::to_string(&config).unwrap()).unwrap();
    w.restart().await;
    let code = std::fs::read_to_string(w.dir.path().join("data").join("setup-code"))
        .unwrap()
        .trim()
        .to_owned();
    assert_eq!(code.len(), 14, "{code}");
    // The person starting the gateway still reads the code on standard error.
    let stderr = std::fs::read_to_string(&log).unwrap();
    assert!(stderr.contains(&code), "{stderr}");

    let (status, page) = logs(&w, &w.token, "?limit=250").await;
    assert_eq!(status, 200, "{page}");
    assert!(
        items(&page).iter().any(|i| i["message"]
            .as_str()
            .unwrap()
            .starts_with("zeesm API ready")),
        "{page}"
    );
    assert!(!page.to_string().contains(&code));
    let response = w
        .client
        .get(format!("{}/api/v1/logs?format=text", w.url))
        .bearer_auth(&w.token)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(
        response.headers()["content-type"],
        "text/plain; charset=utf-8"
    );
    let disposition = response.headers()["content-disposition"].to_str().unwrap();
    assert!(
        disposition.starts_with("attachment; filename=\"zeesm-log-"),
        "{disposition}"
    );
    assert_eq!(response.headers()["cache-control"], "no-store");
    let text = response.text().await.unwrap();
    assert!(text.contains(" INFO zeesm: zeesm API ready"), "{text}");
    assert!(!text.contains(&code));
    // A follower replaying from the first line does not receive it either.
    let mut socket = connect(&w, &w.token).await;
    call(&mut socket, "follow", "logs.follow", json!({"after":"0"})).await;
    let (started, _) = reply(&mut socket, "follow").await;
    assert!(
        started["result"]["subscription_id"].is_string(),
        "{started}"
    );
    let first = next(&mut socket).await;
    assert_eq!(first["method"], "logs.lines", "{first}");
    assert_eq!(seq(&first["params"]["items"][0]["seq"]), 1, "{first}");
    assert!(!first.to_string().contains(&code));
}

#[tokio::test]
async fn logs_need_diagnostics_follow_network_grants_and_filter_by_level_and_network() {
    let mut w = World::start(false).await;
    // Debug output: each command logs its dequeue inside the network's task.
    w.env.push(("RUST_LOG".into(), "zeesm=debug".into()));
    let reader = credential(&w, "reader", &["read"], &[], &[]);
    let scoped = credential(
        &w,
        "network-diagnostics",
        &["read", "diagnostics"],
        &[NETWORK],
        &[],
    );
    let (resource, component) = w.component().await;
    let device = credential(
        &w,
        "device-diagnostics",
        &["read", "diagnostics"],
        &[],
        &[&resource],
    );
    w.restart().await;
    let op = execute(
        &w,
        "component",
        &component,
        "switch.set",
        json!({"on":true}),
    )
    .await;
    assert_eq!(op["status"], "succeeded", "{op}");
    let operation = op["operation_id"].as_str().unwrap();

    // Logs need diagnostics and whole-network access.
    for token in [&reader, &device] {
        let (status, error) = logs(&w, token, "").await;
        assert_eq!(status, 403, "{error}");
        assert_eq!(error["code"], "permission_denied");
    }
    let all = retained(&w, &w.token, "").await;
    assert!(all.iter().any(|i| i["network"].is_null()));
    let dequeued = all
        .iter()
        .find(|i| {
            let message = i["message"].as_str().unwrap();
            message.starts_with("coordinator command dequeued") && message.contains(operation)
        })
        .unwrap_or_else(|| panic!("missing dequeue line: {all:?}"))
        .clone();
    assert_eq!(dequeued["network"], NETWORK);
    assert_eq!(dequeued["level"], "debug");
    assert_eq!(dequeued["truncated"], false);
    let ordered = all.iter().map(|i| seq(&i["seq"])).collect::<Vec<_>>();
    assert!(ordered.windows(2).all(|p| p[0] < p[1]), "{ordered:?}");
    // Without a cursor a page holds the newest lines.
    let (_, tail) = logs(&w, &w.token, "?limit=2").await;
    assert_eq!(items(&tail).len(), 2);
    assert_eq!(
        seq(&items(&tail)[1]["seq"]),
        seq(&tail["newest_seq"]),
        "{tail}"
    );
    assert_eq!(tail["more"], true);

    // A network grant shows that network's lines only.
    let granted = retained(&w, &scoped, "").await;
    assert!(
        granted.iter().all(|i| i["network"] == NETWORK),
        "{granted:?}"
    );
    assert!(granted.iter().any(|i| i["seq"] == dequeued["seq"]));
    let other = Uuid::new_v4();
    let (status, error) = logs(&w, &scoped, &format!("?network={other}")).await;
    assert_eq!(status, 403, "{error}");

    // Level and network filters.
    let informative = retained(&w, &w.token, "&level=info").await;
    assert!(!informative.is_empty());
    assert!(
        informative
            .iter()
            .all(|i| matches!(i["level"].as_str(), Some("error" | "warn" | "info"))),
        "{informative:?}"
    );
    let network = retained(&w, &w.token, &format!("&network={NETWORK}")).await;
    assert!(network.iter().any(|i| i["seq"] == dequeued["seq"]));
    assert!(network.iter().all(|i| i["network"] == NETWORK));
    // Forward from a cursor: only later lines, no gap while they are retained.
    let after = seq(&dequeued["seq"]);
    let (_, later) = logs(&w, &w.token, &format!("?after={after}&limit=250")).await;
    assert_eq!(later["gap"], false, "{later}");
    assert!(items(&later).iter().all(|i| seq(&i["seq"]) > after));
    for query in [
        "?limit=0",
        "?limit=251",
        "?level=verbose",
        "?after=x",
        "?format=csv",
        "?format=text&limit=5",
    ] {
        let (status, error) = logs(&w, &w.token, query).await;
        assert_eq!(status, 422, "{query}: {error}");
    }
    let (status, _) = logs(&w, &w.token, "?unknown=1").await;
    assert_eq!(status, 400);

    // Following over the WebSocket delivers new lines of the network once, in order.
    let mut socket = connect(&w, &scoped).await;
    call(
        &mut socket,
        "follow",
        "logs.follow",
        json!({"level":"debug","network":NETWORK}),
    )
    .await;
    let (started, _) = reply(&mut socket, "follow").await;
    let sid = started["result"]["subscription_id"].clone();
    let start = seq(&started["result"]["after"]);
    call(&mut socket, "again", "logs.follow", json!({})).await;
    let (again, _) = reply(&mut socket, "again").await;
    assert_eq!(
        again["error"]["data"]["code"], "log_follow_active",
        "{again}"
    );
    let op = execute(
        &w,
        "component",
        &component,
        "switch.set",
        json!({"on":false}),
    )
    .await;
    let operation = op["operation_id"].as_str().unwrap().to_owned();
    let mut last = start;
    let mut found = false;
    let deadline = std::time::Instant::now() + Wait::from_secs(10);
    while !found {
        assert!(std::time::Instant::now() < deadline, "no follow line");
        let message = next(&mut socket).await;
        assert_eq!(message["method"], "logs.lines", "{message}");
        assert_eq!(message["params"]["subscription_id"], sid);
        assert_eq!(message["params"]["gap"], false);
        let lines = message["params"]["items"].as_array().unwrap();
        assert!(lines.len() <= 128);
        for line in lines {
            assert_eq!(line["network"], NETWORK, "{line}");
            assert!(seq(&line["seq"]) > last, "{message}");
            last = seq(&line["seq"]);
            found |= line["message"].as_str().unwrap().contains(&operation);
        }
    }
    call(
        &mut socket,
        "stop",
        "logs.unfollow",
        json!({"subscription_id":sid}),
    )
    .await;
    let (stopped, _) = reply(&mut socket, "stop").await;
    assert_eq!(stopped["result"], json!({}), "{stopped}");
    execute(
        &w,
        "component",
        &component,
        "switch.set",
        json!({"on":true}),
    )
    .await;
    call(&mut socket, "barrier", "server.info", json!({})).await;
    let (_, after_stop) = reply(&mut socket, "barrier").await;
    assert!(
        after_stop.iter().all(|m| m["method"] != "logs.lines"),
        "{after_stop:?}"
    );
}

#[tokio::test]
async fn the_ring_evicts_old_lines_reports_the_gap_and_counts_dropped_verbose_events() {
    let mut w = World::start_reporting(false, 0, 2, 1000).await;
    // Trace output for the network: each report is a verbose event, beyond the 200 a second
    // the network may log, so the ring cycles within seconds and the excess is counted.
    let expires = (Utc::now() + Duration::hours(1)).to_rfc3339();
    let config = std::fs::read_to_string(&w.config).unwrap().replace(
        "mode=\"attach\"\n",
        &format!("mode=\"attach\"\nlogging={{level=\"trace\",expires_at=\"{expires}\"}}\n"),
    );
    std::fs::write(&w.config, config).unwrap();
    w.restart().await;
    let (_, first) = logs(&w, &w.token, "?limit=1").await;
    let start = seq(&first["next_after"]);
    let began = std::time::Instant::now();
    let page = loop {
        let (_, page) = logs(&w, &w.token, &format!("?after={start}&limit=250")).await;
        if page["gap"] == true && seq(&page["dropped"]) > 0 {
            break page;
        }
        assert!(
            began.elapsed() < Wait::from_secs(30),
            "no eviction or dropped events: {page}"
        );
        tokio::time::sleep(Wait::from_millis(200)).await;
    };
    let (oldest, newest) = (seq(&page["oldest_seq"]), seq(&page["newest_seq"]));
    assert!(oldest > start + 1, "{page}");
    assert!(newest - oldest < 1024, "at most 1,024 lines: {page}");
    assert_eq!(seq(&items(&page)[0]["seq"]), oldest, "{page}");
    assert_eq!(page["more"], true);
    assert_eq!(items(&page).len(), 250);
    assert!(seq(&page["dropped"]) > 0, "{page}");
    // Without a network filter the page names no network's count.
    assert_eq!(page["network_dropped"], Value::Null, "{page}");
    // Filtered by the network, the page also carries that network's own count.
    let (_, own) = logs(&w, &w.token, &format!("?network={NETWORK}&limit=1")).await;
    assert!(seq(&own["network_dropped"]) > 0, "{own}");
    assert!(
        seq(&own["network_dropped"]) <= seq(&own["dropped"]),
        "{own}"
    );
    // The cursor continues without a gap.
    let (_, rest) = logs(
        &w,
        &w.token,
        &format!("?after={}&limit=250", seq(&page["next_after"])),
    )
    .await;
    assert_eq!(rest["gap"], false, "{rest}");
    assert_eq!(seq(&items(&rest)[0]["seq"]), seq(&page["next_after"]) + 1);
    // A cursor of another epoch reads from the oldest line with a gap.
    let (_, stale) = logs(
        &w,
        &w.token,
        &format!("?after={newest}&epoch={}&limit=1", Uuid::new_v4()),
    )
    .await;
    assert_eq!(stale["gap"], true, "{stale}");
    assert!(seq(&items(&stale)[0]["seq"]) < newest);
    let runtime = w.get("/api/v1/runtime").await;
    let retained = &runtime["logs"];
    assert!(retained["lines"].as_u64().unwrap() <= 1024, "{retained}");
    assert!(retained["bytes"].as_u64().unwrap() <= 262144, "{retained}");
    assert_eq!(retained["line_limit"], 1024);
    assert_eq!(retained["byte_limit"], 262144);
    assert!(seq(&retained["verbose_dropped"]) > 0, "{retained}");
    // The network's diagnostics: its level, the limit and what it dropped, with the time.
    let logging = &runtime["networks"]["items"][0]["logging"];
    assert_eq!(logging["level"], "trace", "{logging}");
    assert_eq!(logging["expired"], false, "{logging}");
    assert_eq!(logging["verbose_limit_per_second"], 200, "{logging}");
    assert!(seq(&logging["verbose_dropped"]) > 0, "{logging}");
    assert!(
        seq(&logging["verbose_dropped"]) <= seq(&retained["verbose_dropped"]),
        "{logging} {retained}"
    );
    let last =
        chrono::DateTime::parse_from_rfc3339(logging["last_dropped_at"].as_str().unwrap()).unwrap();
    assert!(
        Utc::now() - last.with_timezone(&Utc) < Duration::minutes(5),
        "{logging}"
    );
}

#[tokio::test]
async fn live_subscriptions_take_no_snapshot_replay_their_cursor_and_mark_lost_history() {
    let mut w = World::start(false).await;
    let watcher = credential(&w, "watcher", &["read"], &[], &[]);
    let following = credential(&w, "following", &["read", "diagnostics"], &[], &[]);
    w.restart().await;
    let (resource, component) = w.component().await;
    let kinds = json!(["state", "event", "operation", "network"]);
    // The device filter, as the activity view sends it.
    let mut admin = connect(&w, &w.token).await;
    call(
        &mut admin,
        "live",
        "stream.subscribe",
        json!({"filter":{"kinds":kinds,"resources":[resource]},"snapshot":false}),
    )
    .await;
    let (live, before) = reply(&mut admin, "live").await;
    assert!(before.is_empty(), "{before:?}");
    assert_eq!(live["result"]["mode"], "live", "{live}");
    let at = live["result"]["at"].clone();
    assert!(at["seq"].is_string(), "{live}");
    let mut other = connect(&w, &watcher).await;
    call(
        &mut other,
        "live",
        "stream.subscribe",
        json!({"filter":{"kinds":kinds},"snapshot":false}),
    )
    .await;
    let (watching, _) = reply(&mut other, "live").await;
    assert_eq!(watching["result"]["mode"], "live", "{watching}");

    let op = execute(
        &w,
        "component",
        &component,
        "switch.set",
        json!({"on":false}),
    )
    .await;
    assert_eq!(op["status"], "succeeded", "{op}");
    call(&mut admin, "barrier", "server.info", json!({})).await;
    let (_, seen) = reply(&mut admin, "barrier").await;
    let changes = seen
        .iter()
        .filter(|m| m["method"] == "stream.change")
        .map(|m| &m["params"]["change"])
        .collect::<Vec<_>>();
    assert!(
        seen.iter()
            .all(|m| !m["method"].as_str().unwrap().starts_with("stream.snapshot"))
    );
    assert!(changes.iter().any(|c| c["kind"] == "state"), "{seen:?}");
    assert!(
        changes
            .iter()
            .any(|c| c["kind"] == "operation" && c["data"]["operation_id"] == op["operation_id"]),
        "{seen:?}"
    );
    // Network changes target the network, outside a device filter.
    assert!(changes.iter().all(|c| c["kind"] != "network"));
    // Commands are visible to administrators and to the credential that submitted them.
    call(&mut other, "barrier", "server.info", json!({})).await;
    let (_, watched) = reply(&mut other, "barrier").await;
    let changes = watched
        .iter()
        .filter(|m| m["method"] == "stream.change")
        .map(|m| &m["params"]["change"])
        .collect::<Vec<_>>();
    assert!(changes.iter().any(|c| c["kind"] == "state"), "{watched:?}");
    assert!(
        changes.iter().all(|c| c["kind"] != "operation"),
        "{watched:?}"
    );

    // Resuming from a cursor replays what happened in between, without a snapshot.
    let last = changes.last().unwrap()["cursor"].clone();
    drop(other);
    execute(
        &w,
        "component",
        &component,
        "switch.set",
        json!({"on":true}),
    )
    .await;
    let mut resumed = connect(&w, &watcher).await;
    call(
        &mut resumed,
        "resume",
        "stream.subscribe",
        json!({"filter":{"kinds":["state"]},"after":last,"snapshot":false}),
    )
    .await;
    let (replay, _) = reply(&mut resumed, "resume").await;
    assert_eq!(replay["result"]["mode"], "replay", "{replay}");
    let change = next(&mut resumed).await;
    assert_eq!(change["method"], "stream.change", "{change}");
    assert_eq!(change["params"]["change"]["kind"], "state");
    // A cursor of an earlier process cannot be replayed: a gap, then live changes.
    let stale = json!({"epoch":Uuid::new_v4(),"seq":"1"});
    call(
        &mut resumed,
        "stale",
        "stream.subscribe",
        json!({"filter":{"kinds":["state"]},"after":stale,"snapshot":false}),
    )
    .await;
    let (restarted, _) = reply(&mut resumed, "stale").await;
    assert_eq!(restarted["result"]["mode"], "live", "{restarted}");
    let gap = next(&mut resumed).await;
    assert_eq!(gap["method"], "stream.gap", "{gap}");
    assert_eq!(gap["params"]["reason"], "history_unavailable");
    assert_eq!(
        gap["params"]["subscription_id"],
        restarted["result"]["subscription_id"]
    );
    execute(
        &w,
        "component",
        &component,
        "switch.set",
        json!({"on":false}),
    )
    .await;
    let mut delivered = false;
    while !delivered {
        let message = next(&mut resumed).await;
        delivered = message["params"]["subscription_id"] == restarted["result"]["subscription_id"]
            && message["method"] == "stream.change";
    }
    for bad in [json!("no"), json!(1)] {
        call(
            &mut resumed,
            "bad",
            "stream.subscribe",
            json!({"filter":{"kinds":["state"]},"snapshot":bad}),
        )
        .await;
        let (refused, _) = reply(&mut resumed, "bad").await;
        assert_eq!(
            refused["error"]["data"]["code"], "invalid_arguments",
            "{refused}"
        );
    }

    // Live subscriptions need no snapshot slot: many start at once. A log follower counts
    // toward the eight subscriptions of one connection.
    let mut busy = connect(&w, &following).await;
    for index in 0..7 {
        let id = format!("live-{index}");
        call(
            &mut busy,
            &id,
            "stream.subscribe",
            json!({"filter":{"kinds":["state"]},"snapshot":false}),
        )
        .await;
        let (started, _) = reply(&mut busy, &id).await;
        assert_eq!(started["result"]["mode"], "live", "{started}");
    }
    call(&mut busy, "follow", "logs.follow", json!({})).await;
    let (follow, _) = reply(&mut busy, "follow").await;
    assert!(follow["result"]["subscription_id"].is_string(), "{follow}");
    call(
        &mut busy,
        "ninth",
        "stream.subscribe",
        json!({"filter":{"kinds":["state"]},"snapshot":false}),
    )
    .await;
    let (ninth, _) = reply(&mut busy, "ninth").await;
    assert_eq!(ninth["error"]["data"]["code"], "resource_limit", "{ninth}");
}
