use super::*;

#[tokio::test]
async fn runtime_summary_reports_build_process_storage_networks_and_devices_on_request() {
    let w = World::start(false).await;
    let first = w.get("/api/v1/runtime").await;
    assert_eq!(first["app"]["name"], "zeesm");
    assert_eq!(first["app"]["version"], env!("CARGO_PKG_VERSION"));
    // The build's features are those it was built with: MQTT is listed exactly when it is in.
    assert_eq!(
        first["app"]["build"]["features"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f == "mqtt"),
        cfg!(feature = "mqtt"),
        "{first}"
    );
    assert!(
        first["process"]["rss_bytes"].as_u64().unwrap() > 1024 * 1024,
        "{first}"
    );
    assert!(
        first["process"]["rss_peak_bytes"].as_u64().unwrap()
            >= first["process"]["rss_bytes"].as_u64().unwrap()
    );
    // The private part leaves out the program's file-backed pages, which are always resident.
    let private = first["process"]["private_resident_bytes"].as_u64().unwrap();
    assert!(
        private > 0 && private < first["process"]["rss_bytes"].as_u64().unwrap(),
        "{first}"
    );
    assert!(first["process"]["executable_bytes"].as_u64().unwrap() > 0);
    // The program file's own resident pages are part of what is shared, not private.
    let program = first["process"]["program_resident_bytes"].as_u64().unwrap();
    let rss = first["process"]["rss_bytes"].as_u64().unwrap();
    assert!(program > 0 && program <= rss - private, "{first}");
    // The program counts what its allocations hold, SQLite's included.
    let data = first["process"]["data_bytes"].as_u64().unwrap();
    let data_peak = first["process"]["data_peak_bytes"].as_u64().unwrap();
    assert!(data > 0 && data_peak >= data, "{first}");
    let memory = &first["memory"];
    let parts = memory["parts"].as_object().unwrap();
    assert_eq!(parts.len(), 8, "{memory}");
    for part in ["devices", "readings", "logs", "database"] {
        assert!(parts[part].as_u64().unwrap() > 0, "{part}: {memory}");
    }
    // SQLite allocates through the counted allocator, so its share is part of the total.
    assert!(parts["database"].as_u64().unwrap() < data, "{memory}");
    // The parts are lower estimates within the response's own data figure, and the rest makes
    // it up exactly.
    let counted: u64 = parts.values().map(|v| v.as_u64().unwrap()).sum();
    let other = memory["other_bytes"].as_u64().unwrap();
    assert!(other > 0, "{memory}");
    assert_eq!(counted + other, data, "{first}");
    assert!(memory["measured_at"].is_string(), "{memory}");
    assert_eq!(first["networks"]["configured"], 1);
    assert_eq!(first["networks"]["states"]["ready"], 1);
    let network = &first["networks"]["items"][0];
    assert_eq!(network["id"], NETWORK);
    assert!(network["ready_seconds"].is_u64(), "{network}");
    let resources = w.get("/api/v1/resources").await["items"]
        .as_array()
        .unwrap()
        .len();
    assert_eq!(first["devices"]["total"], resources);
    assert_eq!(network["devices"], resources);
    assert!(first["devices"]["limit"].as_u64().unwrap() >= resources as u64);
    tokio::time::sleep(Wait::from_millis(600)).await;
    let second = w.get("/api/v1/runtime").await;
    assert!(
        second["process"]["cpu_percent_since_previous_request"].is_number(),
        "{second}"
    );
    assert!(
        second["app"]["uptime_seconds"].as_u64().unwrap()
            >= first["app"]["uptime_seconds"].as_u64().unwrap()
    );
    // Parts measured less than 30 seconds ago are reused, not counted again; the rest follows
    // the new response's data figure.
    assert_eq!(second["memory"]["parts"], first["memory"]["parts"]);
    assert_eq!(
        second["memory"]["measured_at"],
        first["memory"]["measured_at"]
    );
    assert_eq!(
        counted + second["memory"]["other_bytes"].as_u64().unwrap(),
        second["process"]["data_bytes"].as_u64().unwrap(),
        "{second}"
    );
    // The counted total when the parts were measured is within the highest total since start.
    assert!(
        second["process"]["data_peak_bytes"].as_u64().unwrap() >= counted + other,
        "{second}"
    );
    // A grant for one network sees no parts, which cover every network.
    let scoped: Value = w.client.post(format!("{}/api/v1/credentials", w.url)).bearer_auth(&w.token)
        .json(&json!({"request_id":Uuid::new_v4(),"admit_before":(Utc::now()+Duration::seconds(30)).to_rfc3339(),"principal":"runtime-one-network","scopes":["read"],"networks":[NETWORK]}))
        .send().await.unwrap().json().await.unwrap();
    let narrow: Value = w
        .client
        .get(format!("{}/api/v1/runtime", w.url))
        .bearer_auth(scoped["token"].as_str().unwrap())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(narrow["memory"].is_null(), "{narrow}");
    assert!(narrow["process"]["data_bytes"].is_u64(), "{narrow}");
    // Credentials without read access cannot read it.
    let issued: Value = w.client.post(format!("{}/api/v1/credentials", w.url)).bearer_auth(&w.token)
        .json(&json!({"request_id":Uuid::new_v4(),"admit_before":(Utc::now()+Duration::seconds(30)).to_rfc3339(),"principal":"runtime-diagnostics","scopes":["diagnostics"]}))
        .send().await.unwrap().json().await.unwrap();
    let status = w
        .client
        .get(format!("{}/api/v1/runtime", w.url))
        .bearer_auth(issued["token"].as_str().unwrap())
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(status, 403);
}
