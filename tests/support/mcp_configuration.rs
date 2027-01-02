#[tokio::test]
async fn mcp_configuration_discovery_and_execution_share_service_contract_and_retry() {
    use super::configuration_apply_tests::{candidate,application,outcome};
    let w=World::start(false).await;
    for version in ["2025-11-25","2026-07-28"] {
        let mut mcp=Mcp::start(&w,true,version).await;
        let found=mcp.rpc(json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"available_actions","arguments":{"target_kind":"service","target_id":"daemon"}}})).await;
        assert_eq!(found["result"]["structuredContent"]["items"][0]["action"],"configuration.apply","{found}");
        let (current,mut config)=candidate(&w).await;config.networks[0].name=format!("MCP {version}");
        let body=application(&config,&current["revision"]);
        let receipt=mcp.rpc(json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"execute","arguments":{"request":body}}})).await;
        let id=receipt["result"]["structuredContent"]["operation_id"].as_str().unwrap_or_else(||panic!("{receipt}"));
        assert_eq!(outcome(&w,id).await["status"],"succeeded");
        assert_eq!(w.submit(&body).await.json::<Value>().await.unwrap()["operation_id"],id);
    }
    let mut readonly=Mcp::start(&w,false,"2026-07-28").await;
    let found=readonly.rpc(json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"available_actions","arguments":{"target_kind":"service","target_id":"daemon"}}})).await;
    assert_eq!(found["result"]["structuredContent"]["items"],json!([]));
}

#[tokio::test]
async fn mcp_network_runtime_uses_shared_revision_and_terminal_evidence() {
    let w=World::start(false).await;
    for version in ["2025-11-25","2026-07-28"] {
        let mut mcp=Mcp::start(&w,true,version).await;
        for (index,action) in ["network.stop","network.start","network.restart"].iter().enumerate() {
            let n=w.get(&format!("/api/v1/networks/{NETWORK}")).await;
            let mut body=request("network",NETWORK,action,json!({}));body["expected_revision"]=n["revision"].clone();
            let receipt=mcp.rpc(json!({"jsonrpc":"2.0","id":index+2,"method":"tools/call","params":{"name":"execute","arguments":{"request":body}}})).await;
            let id=receipt["result"]["structuredContent"]["operation_id"].as_str().unwrap_or_else(||panic!("{receipt}"));
            let outcome=w.complete(id).await;assert_eq!(outcome["status"],"succeeded");
            if *action!="network.start" {assert_eq!(outcome["result"]["checkpoint_refresh"],"saved","{outcome}");}
            if *action=="network.stop" {
                let (current,mut config)=super::configuration_apply_tests::candidate(&w).await;
                config.networks[0].transmit_power_dbm=Some(if version=="2025-11-25" {-8} else {17});
                let mut body=super::network_configuration_tests::edit(&config.networks[0],&current["revision"]);
                body["arguments"]["network"]["transmit_power_dbm"]=json!(if version=="2025-11-25" {-8.0} else {17.0});
                let receipt=mcp.rpc(json!({"jsonrpc":"2.0","id":99,"method":"tools/call","params":{"name":"execute","arguments":{"request":body}}})).await;
                let id=receipt["result"]["structuredContent"]["operation_id"].as_str().unwrap_or_else(||panic!("{receipt}"));
                assert_eq!(w.complete(id).await["status"],"succeeded");
                body["arguments"]["network"]["transmit_power_dbm"]=json!(config.networks[0].transmit_power_dbm);
                assert_eq!(w.submit(&body).await.json::<Value>().await.unwrap()["operation_id"],id);
            } else {
                assert_eq!(w.get(&format!("/api/v1/networks/{NETWORK}")).await["capabilities"]["transmit_power_dbm"],if version=="2025-11-25" {-8} else {17});
            }

        }
    }
}

#[tokio::test]
async fn mcp_topology_scan_and_read_share_the_saved_network_map() {
    let w=World::start(false).await;
    for version in ["2025-11-25","2026-07-28"] {
        let mut mcp=Mcp::start(&w,true,version).await;
        let body=request("network",NETWORK,"network.map.scan",json!({}));
        let receipt=mcp.rpc(json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"execute","arguments":{"request":body}}})).await;
        let id=receipt["result"]["structuredContent"]["operation_id"].as_str().unwrap_or_else(||panic!("{receipt}"));
        assert_eq!(w.complete(id).await["status"],"succeeded");
        let map=mcp.rpc(json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"network_map","arguments":{"network_id":NETWORK,"limit":250}}})).await;
        assert_eq!(map["result"]["structuredContent"]["items"][0]["operation_id"],id,"{map}");
    }
}

#[tokio::test]
async fn mcp_backup_export_uses_the_same_durable_operation() {
    use super::backup_export_tests::{control,done,stop};
    let w=World::start(false).await;stop(&w).await;let key=zeesm::backup_archive::generate_identity();
    for version in ["2025-11-25","2026-07-28"] {
        let mut mcp=Mcp::start(&w,true,version).await;
        let body=control(&w,"network.backup.export",json!({"recipients":[key.to_public().to_string()]})).await;
        let r=mcp.rpc(json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"execute","arguments":{"request":body}}})).await;
        let id=r["result"]["structuredContent"]["operation_id"].as_str().unwrap_or_else(||panic!("{r}"));
        let op=done(&w,id).await;assert_eq!(op["status"],"succeeded","{op}");assert_eq!(op["result"]["artifact"]["artifact_id"],id);
        assert_eq!(w.submit(&body).await.json::<Value>().await.unwrap()["operation_id"],id);
    }
}

#[tokio::test]
async fn mcp_coordinator_recovery_uses_shared_readback_receipt_and_http_retry() {
    use super::coordinator_recovery_tests::{control, export, replace_radio};
    for version in ["2025-11-25", "2026-07-28"] {
        let mut w = World::start(false).await; export(&w, NETWORK).await; replace_radio(&mut w, "normal", 0).await;
        let mut mcp = Mcp::start(&w, true, version).await;
        let body = control(&w, NETWORK, "network.recover", json!({})).await;
        let found = mcp.rpc(json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"available_actions","arguments":{"target_kind":"network","target_id":NETWORK}}})).await;
        assert!(found["result"]["structuredContent"]["items"].as_array().unwrap().iter().any(|a|a["action"]=="network.recover" && a["available"]==true));
        let receipt = mcp.rpc(json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"execute","arguments":{"request":body}}})).await;
        let id = receipt["result"]["structuredContent"]["operation_id"].as_str().unwrap_or_else(||panic!("{receipt}"));
        let op = backup_export_tests::done(&w, id).await;
        assert_eq!(op["status"], "succeeded", "{op}"); assert_eq!(op["result"]["security_state_verified"], true);
        assert_eq!(w.submit(&body).await.json::<Value>().await.unwrap()["operation_id"], id);
    }
}

#[tokio::test]
async fn mcp_automatic_recovery_start_uses_the_shared_policy_and_receipt() {
    use super::coordinator_recovery_tests::{control,export,replace_radio};
    for version in ["2025-11-25","2026-07-28"] {
        let mut w=World::start(false).await; export(&w,NETWORK).await; replace_radio(&mut w,"normal",0).await;
        let mut mcp=Mcp::start(&w,true,version).await;
        let body=control(&w,NETWORK,"network.start",json!({})).await;
        let receipt=mcp.rpc(json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"execute","arguments":{"request":body}}})).await;
        let id=receipt["result"]["structuredContent"]["operation_id"].as_str().unwrap_or_else(||panic!("{receipt}"));
        let result=backup_export_tests::done(&w,id).await; assert_eq!(result["status"],"succeeded","{result}");
        assert_eq!(w.submit(&body).await.json::<Value>().await.unwrap()["operation_id"],id);
        assert_eq!(w.get(&format!("/api/v1/networks/{NETWORK}")).await["state"],"ready");
    }
}

#[tokio::test]
async fn mcp_coordinator_snapshot_shares_http_retry_and_keeps_network_ready(){
    use super::backup_export_tests::{control,done};
    let w=World::start(false).await;
    for version in ["2025-11-25","2026-07-28"] {
        let mut mcp=Mcp::start(&w,true,version).await;
        let body=control(&w,"network.backup",json!({})).await;
        let r=mcp.rpc(json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"execute","arguments":{"request":body}}})).await;
        let id=r["result"]["structuredContent"]["operation_id"].as_str().unwrap_or_else(||panic!("{r}"));
        let op=done(&w,id).await;assert_eq!(op["status"],"succeeded","{op}");assert_eq!(op["result"]["retained"],true);
        assert_eq!(w.submit(&body).await.json::<Value>().await.unwrap()["operation_id"],id);assert_eq!(w.get(&format!("/api/v1/networks/{NETWORK}")).await["state"],"ready");
    }
}
