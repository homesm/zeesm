use super::*;

async fn review(w: &World, document: &str, base: Option<&str>) -> Value {
    let mut body = json!({"document":document});
    if let Some(base) = base {
        body["base_fingerprint"] = json!(base);
    }
    let response = w
        .client
        .post(format!("{}/api/v1/configuration/validate", w.url))
        .bearer_auth(&w.token)
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200, "{}", response.text().await.unwrap());
    assert_eq!(response.headers()["cache-control"], "no-store");
    response.json().await.unwrap()
}
#[tokio::test]
async fn configuration_review_normalizes_defaults_plans_restart_and_has_no_side_effects() {
    let mut w = World::start(false).await;
    let original = std::fs::read(&w.config).unwrap();
    let current = w.get("/api/v1/configuration").await;
    let source = current["document"].as_str().unwrap();
    let fingerprint = current["fingerprint"].as_str().unwrap();
    assert!(!source.contains(&w.token));
    let same = review(&w, &format!("# comment only\n{source}"), Some(fingerprint)).await;
    assert_eq!(same["valid"], true);
    assert_eq!(same["changes"], json!([]));
    assert_eq!(same["candidate_fingerprint"], fingerprint);
    assert_eq!(same["apply_available"], true);
    assert_eq!(same["external_checks_performed"], false);
    assert_eq!(same["activation_checks_complete"], false);
    let renamed = source.replace("Test network", "Draft network");
    let result = review(&w, &renamed, Some(fingerprint)).await;
    assert_eq!(result["valid"], true);
    assert_eq!(result["restart_required"], false);
    assert_eq!(
        result["changes"],
        json!([{"path":format!("networks.{NETWORK}.name"),"activation":"live"}])
    );
    let mut candidate: zeesm::config::Config = toml::from_str(source).unwrap();
    candidate.api.administrator_uid = 1000;
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    candidate.networks[0].transport = format!("tcp:{}", socket.local_addr().unwrap());
    // Candidate paths are never read by validation, even if they do not exist.
    candidate.api.token_file = Some(w.dir.path().join("never-read-secret"));
    let result = review(&w, &toml::to_string(&candidate).unwrap(), None).await;
    assert_eq!(result["valid"], false);
    assert!(
        result["errors"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["code"] == "network_stop_required"),
        "{result}"
    );
    candidate.networks[0].transport = toml::from_str::<zeesm::config::Config>(source)
        .unwrap()
        .networks[0]
        .transport
        .clone();
    let result = review(&w, &toml::to_string(&candidate).unwrap(), None).await;
    assert_eq!(result["valid"], true);
    assert_eq!(result["restart_required"], true);
    assert_eq!(result["resource_estimate"]["device_limit"], 1000);
    assert!(
        tokio::time::timeout(Wait::from_millis(80), socket.accept())
            .await
            .is_err()
    );
    assert_eq!(std::fs::read(&w.config).unwrap(), original);
    assert_eq!(w.get("/api/v1/configuration").await, current);
    assert_eq!(w.get("/api/v1/operations").await["items"], json!([]));
    w.restart().await;
    assert_eq!(
        w.get("/api/v1/configuration").await["fingerprint"],
        fingerprint
    );
    std::fs::write(&w.config, renamed).unwrap();
    w.restart().await;
    let response = w
        .client
        .post(format!("{}/api/v1/configuration/validate", w.url))
        .bearer_auth(&w.token)
        .json(&json!({"document":source,"base_fingerprint":fingerprint}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 409);
    let (_, component) = w.component().await;
    let accepted = w
        .submit(&request(
            "component",
            &component,
            "switch.set",
            json!({"on":true}),
        ))
        .await
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(
        w.complete(accepted["operation_id"].as_str().unwrap()).await["status"],
        "succeeded"
    );
}

#[tokio::test]
async fn configuration_review_rejects_bad_documents_without_echoing_secrets_or_losing_service() {
    let w = World::start(false).await;
    let source = w.get("/api/v1/configuration").await["document"]
        .as_str()
        .unwrap()
        .to_owned();
    let marker = "DO_NOT_ECHO_UNKNOWN_SECRET";
    for document in [
        format!("{marker}=\"{marker}\"\n{source}"),
        format!("schema_version=1\n{source}"),
        source.replace("backend = \"emulator\"", &format!("backend = \"{marker}\"")),
        format!("x={}0{}", "[".repeat(2048), "]".repeat(2048)),
        source.replace("127.0.0.1:", "0.0.0.0:"),
    ] {
        let result = review(&w, &document, None).await;
        assert_eq!(result["valid"], false, "{result}");
        assert!(!result.to_string().contains(marker));
    }
    let oversized = format!("#{}\n{source}", "é".repeat(32768));
    let response = w
        .client
        .post(format!("{}/api/v1/configuration/validate", w.url))
        .bearer_auth(&w.token)
        .json(&json!({"document":oversized}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 413);
    let invalid_file = w.dir.path().join("invalid.toml");
    std::fs::write(&invalid_file, format!("{marker}=\"{marker}\"\n{source}")).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_zeesm"))
        .args(["validate", "--config"])
        .arg(&invalid_file)
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(!String::from_utf8_lossy(&output.stderr).contains(marker));
    std::fs::write(&invalid_file, "#".repeat(65537)).unwrap();
    assert!(
        !Command::new(env!("CARGO_BIN_EXE_zeesm"))
            .args(["validate", "--config"])
            .arg(&invalid_file)
            .output()
            .unwrap()
            .status
            .success()
    );
    assert_eq!(review(&w, &source, None).await["valid"], true);
}

#[tokio::test]
async fn configuration_review_requires_global_authority_and_detects_topic_collisions() {
    let w = World::start(false).await;
    let source = w.get("/api/v1/configuration").await["document"]
        .as_str()
        .unwrap()
        .to_owned();
    let body = json!({"document":source});
    assert_eq!(
        w.client
            .post(format!("{}/api/v1/configuration/validate", w.url))
            .json(&body)
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    for (principal, scopes, networks) in [
        ("cfg-reader", json!(["read"]), json!([])),
        (
            "cfg-scoped",
            json!(["read", "configuration.manage"]),
            json!([NETWORK]),
        ),
    ] {
        let issued=w.client.post(format!("{}/api/v1/credentials",w.url)).bearer_auth(&w.token).json(&json!({"request_id":Uuid::new_v4(),"admit_before":(Utc::now()+Duration::seconds(30)).to_rfc3339(),"principal":principal,"scopes":scopes,"networks":networks})).send().await.unwrap().json::<Value>().await.unwrap();
        let token = issued["token"].as_str().unwrap();
        assert_eq!(
            w.client
                .get(format!("{}/api/v1/configuration", w.url))
                .bearer_auth(token)
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
        assert_eq!(
            w.client
                .post(format!("{}/api/v1/configuration/validate", w.url))
                .bearer_auth(token)
                .json(&body)
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
        assert_eq!(
            w.client
                .get(format!("{}/api/v1/configuration/form", w.url))
                .bearer_auth(token)
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
    }
    #[cfg(feature = "mqtt")]
    {
        let mut config: zeesm::config::Config = toml::from_str(&source).unwrap();
        config.mqtt.enabled = true;
        let mut other = config.networks[0].clone();
        other.id = Uuid::new_v4();
        other.transport = "tcp:127.0.0.1:9".into();
        config.networks.push(other.clone());
        config
            .mqtt
            .base_topics
            .insert(config.networks[0].id, "house".into());
        config
            .mqtt
            .base_topics
            .insert(other.id, "house/room".into());
        let result = review(&w, &toml::to_string(&config).unwrap(), None).await;
        assert_eq!(result["valid"], false);
        assert!(
            result["errors"][0]["message"]
                .as_str()
                .unwrap()
                .contains("overlap")
        );
        config.mqtt.base_topics.insert(other.id, "annex".into());
        assert_eq!(
            review(&w, &toml::to_string(&config).unwrap(), None).await["valid"],
            true
        );
    }
}

#[tokio::test]
async fn configuration_review_preserves_capacity_dependencies_and_accepted_work() {
    let w = World::start_fixture(false, 2000, 251).await;
    let source = w.get("/api/v1/configuration").await["document"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut candidate: zeesm::config::Config = toml::from_str(&source).unwrap();
    candidate.networks.clear();
    let result = review(&w, &toml::to_string(&candidate).unwrap(), None).await;
    assert_eq!(result["valid"], false);
    assert_eq!(result["errors"][0]["code"], "network_in_use");
    let (_, component) = w.component().await;
    let mut command = request("component", &component, "switch.set", json!({"on":true}));
    command["timeout_ms"] = json!(5000);
    let accepted = w.submit(&command).await.json::<Value>().await.unwrap();
    let label_only = source.replace("Test network", "Draft network");
    assert_eq!(review(&w, &label_only, None).await["valid"], true);
    let mut next: zeesm::config::Config = toml::from_str(&source).unwrap();
    next.api.token_file = Some(w.dir.path().join("candidate-token"));
    let credential_review = review(&w, &toml::to_string(&next).unwrap(), None).await;
    assert_eq!(credential_review["valid"], true);
    assert_eq!(credential_review["restart_required"], false);
    next.api.listen.set_port(port());
    let changed = toml::to_string(&next).unwrap();
    let result = review(&w, &changed, None).await;
    assert_eq!(result["valid"], false);
    assert_eq!(result["errors"][0]["code"], "accepted_work");
    // Respect the API rate limit while this fixture delays completion.
    tokio::time::sleep(Wait::from_millis(2100)).await;
    assert_eq!(
        w.complete(accepted["operation_id"].as_str().unwrap()).await["status"],
        "succeeded"
    );
    assert_eq!(review(&w, &changed, None).await["valid"], true);
}

async fn review_json(w: &World, configuration: Value) -> Value {
    let response = w
        .client
        .post(format!("{}/api/v1/configuration/validate", w.url))
        .bearer_auth(&w.token)
        .json(&json!({"configuration":configuration}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200, "{}", response.text().await.unwrap());
    response.json().await.unwrap()
}
#[tokio::test]
async fn settings_form_drafts_use_the_document_review_and_convert_both_ways() {
    let w = World::start(false).await;
    let original = std::fs::read(&w.config).unwrap();
    let current = w.get("/api/v1/configuration").await;
    let form = w.get("/api/v1/configuration/form").await;
    let field = |path: &str| {
        form["sections"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|s| s["fields"].as_array().unwrap())
            .find(|f| f["path"] == path)
            .cloned()
            .unwrap()
    };
    // Limits and defaults come from the daemon's own validation.
    let active = field("availability.active_timeout_seconds");
    assert_eq!(
        (
            active["min"].clone(),
            active["max"].clone(),
            active["default"].clone()
        ),
        (json!(60), json!(86400), json!(600))
    );
    assert_eq!(field("data_dir")["activation"], "restart");
    assert_eq!(
        field("backup.refresh_interval_seconds")["activation"],
        "live"
    );
    let unchanged = review_json(&w, current["configuration"].clone()).await;
    assert_eq!(unchanged["valid"], true, "{unchanged}");
    assert_eq!(unchanged["changes"], json!([]));
    assert_eq!(unchanged["candidate_fingerprint"], current["fingerprint"]);
    assert_eq!(unchanged["draft"]["document"], current["document"]);
    let mut edited = current["configuration"].clone();
    edited["availability"] = json!({"active_timeout_seconds":1200,"ping":false});
    let result = review_json(&w, edited.clone()).await;
    assert_eq!(result["valid"], true, "{result}");
    assert_eq!(
        result["changes"],
        json!([{"path":"availability","activation":"live"}])
    );
    let document = result["draft"]["document"].as_str().unwrap();
    assert!(
        document.contains("active_timeout_seconds = 1200"),
        "{document}"
    );
    // The TOML form of the draft reviews identically and converts back.
    let text = review(&w, document, None).await;
    assert_eq!(
        text["candidate_fingerprint"],
        result["candidate_fingerprint"]
    );
    assert_eq!(
        text["draft"]["configuration"]["availability"],
        json!({"enabled":true,"active_timeout_seconds":1200,"passive_timeout_seconds":90000,"ping":false})
    );
    // Values outside the limits fail review and are not echoed in another form.
    edited["availability"]["active_timeout_seconds"] = json!(30);
    let result = review_json(&w, edited.clone()).await;
    assert_eq!(result["valid"], false);
    assert_eq!(result["errors"][0]["code"], "invalid_configuration");
    assert_eq!(result["draft"], Value::Null);
    // Unknown fields and wrong types are refused without echoing the value.
    edited["availability"]["unexpected"] = json!("FORM_MARKER");
    let result = review_json(&w, edited).await;
    assert_eq!(result["valid"], false);
    assert_eq!(result["draft"], Value::Null);
    assert!(!result.to_string().contains("FORM_MARKER"));
    for body in [
        json!({}),
        json!({"document":current["document"],"configuration":current["configuration"]}),
    ] {
        let response = w
            .client
            .post(format!("{}/api/v1/configuration/validate", w.url))
            .bearer_auth(&w.token)
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 422);
    }
    let oversized = json!({"configuration":{"data_dir":"x".repeat(70_000)}});
    let response = w
        .client
        .post(format!("{}/api/v1/configuration/validate", w.url))
        .bearer_auth(&w.token)
        .json(&oversized)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 413);
    assert_eq!(std::fs::read(&w.config).unwrap(), original);
    assert_eq!(w.get("/api/v1/configuration").await, current);
}
