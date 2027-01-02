async fn mcp_unix_world(mapped: bool) -> (World, PathBuf, String, String) {
    let mut w = World::start(false).await;
    let (resource, component) = w.component().await;
    w.grant("mcp-local", &["read", "control"], &[&resource]).await;
    let socket = w.dir.path().join("api.sock");
    let uid = unsafe { libc::geteuid() };
    let mut config = zeesm::config::Config::load(&w.config).unwrap();
    config.api.unix_socket = socket.clone();
    config.api.administrator_uid = uid.saturating_add(1);
    if mapped { config.api.unix_peers.insert(uid.to_string(), "mcp-local".into()); }
    std::fs::write(&w.config, toml::to_string(&config).unwrap()).unwrap();
    w.restart().await;
    (w, socket, resource, component)
}

#[tokio::test]
async fn mcp_unix_peer_scopes_read_only_control_idempotency_and_revocation() {
    let (w, socket, resource, component) = mcp_unix_world(true).await;
    let resources = w.get("/api/v1/resources").await;
    let other = resources["items"].as_array().unwrap().iter().find(|r|r["id"] != resource).unwrap()["id"].as_str().unwrap();
    for version in ["2025-11-25", "2026-07-28"] {
        let mut reader = Mcp::start_transport(&w, false, version, Some(&socket)).await;
        let listed = reader.rpc(json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"list_devices","arguments":{}}})).await;
        let items = listed["result"]["structuredContent"]["items"].as_array().unwrap();
        assert_eq!(items.len(),1,"{listed}"); assert_eq!(items[0]["id"],resource);
        let req = request("component", &component, "switch.set", json!({"on":true}));
        let denied = reader.rpc(json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"execute","arguments":{"request":req}}})).await;
        assert_eq!(denied["result"]["isError"],true,"{denied}");
        let mut control = Mcp::start_transport(&w, true, version, Some(&socket)).await;
        let accepted = control.rpc(json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"execute","arguments":{"request":req}}})).await;
        let op = accepted["result"]["structuredContent"]["operation_id"].as_str().unwrap();
        assert_eq!(w.complete(op).await["status"],"succeeded");
        let retry = control.rpc(json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"execute","arguments":{"request":req}}})).await;
        assert_eq!(retry["result"]["structuredContent"]["operation_id"],op);
        let denied = control.rpc(json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"describe_device","arguments":{"resource_id":other}}})).await;
        assert_eq!(denied["result"]["isError"],true,"{denied}");
        let outside = request("resource", other, "device.read", json!({}));
        let denied = control.rpc(json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"execute","arguments":{"request":outside}}})).await;
        assert_eq!(denied["result"]["isError"],true,"{denied}");
    }
    let mut pooled = Mcp::start_transport(&w, true, "2026-07-28", Some(&socket)).await;
    let listed = pooled.rpc(json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"list_devices","arguments":{}}})).await;
    assert_eq!(listed["result"]["structuredContent"]["items"].as_array().unwrap().len(),1);
    let response = w.client.post(format!("{}/api/v1/credentials/mcp-local/revoke",w.url)).bearer_auth(&w.token).json(&json!({"request_id":Uuid::new_v4(),"admit_before":(Utc::now()+Duration::seconds(30)).to_rfc3339()})).send().await.unwrap();
    assert!(response.status().is_success());
    let revoked = pooled.rpc(json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"list_devices","arguments":{}}})).await;
    assert_eq!(revoked["result"]["isError"],true,"{revoked}");
}

#[tokio::test]
async fn mcp_unix_unmapped_peer_and_missing_socket_fail_without_tcp_fallback() {
    let (w,socket,_,_) = mcp_unix_world(false).await;
    for path in [socket, w.dir.path().join("missing.sock")] {
        let mut mcp = Mcp::start_transport(&w, true, "2026-07-28", Some(&path)).await;
        let denied = mcp.rpc(json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"list_devices","arguments":{}}})).await;
        assert_eq!(denied["result"]["isError"],true,"{denied}");
    }
    assert_eq!(w.get("/api/v1/resources").await["items"].as_array().unwrap().len(),2);
    for args in [vec!["--unix-socket","/tmp/zeesm.sock","--api","http://127.0.0.1:8787"],vec!["--unix-socket","/tmp/zeesm.sock","--token-file","/tmp/token"],vec!["--unix-socket","relative.sock"]] {
        let output = Command::new(env!("CARGO_BIN_EXE_zeesm")).args(["mcp","--stdio"]).args(args).stdin(Stdio::null()).output().unwrap();
        assert!(!output.status.success());
        assert!(output.stdout.is_empty(),"configuration errors must not enter the MCP stream");
    }
}
