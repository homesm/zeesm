async fn rejected(client:&mut Mcp) {
    let status=tokio::time::timeout(Wait::from_secs(8),client.child.wait()).await.expect("MCP helper did not close within its bound").unwrap();
    assert!(!status.success(),"MCP transport limit must be reported");
}
#[tokio::test]
async fn mcp_bounds_fragmented_lines_nesting_and_notification_flood_before_dispatch() {
    let w=World::start(false).await;
    for version in ["2025-11-25","2026-07-28"] {
        let mut mcp=Mcp::start(&w,false,version).await;
        // Structural-looking text within strings must not consume the nesting budget.
        let reply=mcp.rpc(json!({
            "jsonrpc":"2.0","id":2,"method":"tools/call",
            "params":{"name":"list_devices","arguments":{"cursor":"[{{\\\"".repeat(12)}}
        })).await;
        assert!(reply.get("result").is_some());
        for _ in 0..65 {if mcp.input.write_all(&[b' ';4096]).await.is_err(){break;}}
        rejected(&mut mcp).await;
        let mut mcp=Mcp::start(&w,false,version).await;
        mcp.input.write_all(format!("{{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"ping\",\"params\":{{\"nested\":{}0{}}}}}\n","[".repeat(33),"]".repeat(33)).as_bytes()).await.unwrap();
        rejected(&mut mcp).await;
        let mut mcp=Mcp::start(&w,false,version).await;
        // Blank/malformed traffic also spends the frame-rate allowance.
        mcp.input.write_all(&[b'\n';100]).await.unwrap();
        rejected(&mut mcp).await;
    }
    assert_eq!(execute(&w,"network",NETWORK,"diagnostics.scan",json!({})).await["result"]["actuations"],0);
}
#[tokio::test]
async fn mcp_bounds_pending_requests_and_duplicate_ids_against_stalled_api() {
    use std::sync::{Arc,atomic::{AtomicUsize,Ordering}};
    let mut w=World::start(false).await;
    let count=Arc::new(AtomicUsize::new(0));let requests=count.clone();
    let listener=tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url=format!("http://{}",listener.local_addr().unwrap());
    let router=axum::Router::new().route("/api/v1/resources",axum::routing::get(move||{let count=requests.clone();async move {
        count.fetch_add(1,Ordering::SeqCst);tokio::time::sleep(Wait::from_secs(20)).await;
        axum::Json(json!({"items":[]}))
    }}));
    let server=tokio::spawn(async move{axum::serve(listener,router).await.unwrap();});
    let original=std::mem::replace(&mut w.url,url);
    for duplicate in [false,true] {
        let mut mcp=Mcp::start(&w,false,"2025-11-25").await;
        for id in 2..=10 {
            let bytes=format!("{}\n",json!({"jsonrpc":"2.0","id":if duplicate{2}else{id},"method":"tools/call","params":{"name":"list_devices","arguments":{}}}));
            if mcp.input.write_all(bytes.as_bytes()).await.is_err(){break;}
        }
        rejected(&mut mcp).await;
    }
    assert!(count.load(Ordering::SeqCst)<=9,"requests beyond the eight-request and duplicate-ID bounds reached API");
    w.url=original;server.abort();
}
#[tokio::test]
async fn mcp_bounds_expanded_results_and_slow_stdout_consumers() {
    let mut w=World::start(false).await;
    for (body_size,slow) in [(150_000,false),(40_000,true)] {
        let listener=tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url=format!("http://{}",listener.local_addr().unwrap());
        let router=axum::Router::new().route("/api/v1/resources",axum::routing::get(move||async move{axum::Json(json!({"label":"x".repeat(body_size)}))}));
        let server=tokio::spawn(async move{axum::serve(listener,router).await.unwrap();});
        let original=std::mem::replace(&mut w.url,url);
        let mut mcp=Mcp::start(&w,false,"2025-11-25").await;
        if !slow {
            // The API body fits its bound, but MCP's text+structured representation does not.
            // The request gets the shared resource-limit error and the session continues.
            let reply=mcp.rpc(json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"list_devices","arguments":{}}})).await;
            assert!(reply.to_string().len()<256*1024);
            assert_eq!(reply["result"]["isError"],true,"{reply}");
            assert_eq!(reply["result"]["structuredContent"]["status"],413,"{reply}");
            assert_eq!(reply["result"]["structuredContent"]["error"]["code"],"resource_limit","{reply}");
            let tools=mcp.rpc(json!({"jsonrpc":"2.0","id":3,"method":"tools/list","params":{}})).await;
            assert!(tools["result"]["tools"].is_array(),"{tools}");
            drop(mcp);
        } else {
            mcp.send(json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"list_devices","arguments":{}}})).await;
            rejected(&mut mcp).await;
        }
        w.url=original;server.abort();
    }
}
#[tokio::test]
async fn mcp_credential_loading_rejects_oversize_before_starting_transport() {
    let w=World::start(false).await;
    let path=w.dir.path().join("oversized.token");std::fs::write(&path,"x".repeat(1024)).unwrap();
    #[cfg(unix)]{use std::os::unix::fs::PermissionsExt;std::fs::set_permissions(&path,std::fs::Permissions::from_mode(0o600)).unwrap();}
    let result=tokio::process::Command::new(env!("CARGO_BIN_EXE_zeesm")).args(["mcp","--stdio","--api",&w.url,"--token-file"]).arg(path).output().await.unwrap();
    assert!(!result.status.success());assert!(result.stdout.is_empty());
    assert!(String::from_utf8(result.stderr).unwrap().contains("input exceeds its byte limit"));
}
