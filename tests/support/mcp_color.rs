#[tokio::test]
async fn mcp_color_discovery_limits_control_and_observed_evidence_share_api_contracts() {
    let w=World::start_extra(false,0,2,0,false,&["--color-capabilities","25"]).await;
    let resources=w.get("/api/v1/resources").await;
    let r=resources["items"].as_array().unwrap().iter().find(|r|r["components"].as_array().unwrap().len()==5).unwrap();
    let c=|key:&str|r["components"].as_array().unwrap().iter().find(|c|c["key"]==key).unwrap()["id"].as_str().unwrap();
    for version in ["2025-11-25","2026-07-28"] {
        let mut mcp=Mcp::start(&w,true,version).await;
        let discovery=mcp.rpc(json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"available_actions","arguments":{"target_kind":"component","target_id":c("color_temperature")}}})).await;
        let actions=discovery["result"]["structuredContent"]["items"].as_array().unwrap();
        let action=actions.iter().find(|a|a["action"]=="color.temperature.set").unwrap();assert_eq!(action["arguments"]["properties"]["mired"]["minimum"],153);assert_eq!(action["arguments"]["properties"]["mired"]["maximum"],500);
        let req=request("component",c("color_hs"),"color.hs.set",json!({"hue":180,"saturation":50}));
        let response=mcp.rpc(json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"execute","arguments":{"request":req}}})).await;
        let operation=response["result"]["structuredContent"]["operation_id"].as_str().unwrap();let op=w.complete(operation).await;
        assert_eq!(op["status"],"succeeded");assert!(op["evidence"].as_array().unwrap().iter().any(|e|e["kind"]=="observed_state"&&e["confirmation"]=="matched"));
        let retry=mcp.rpc(json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"execute","arguments":{"request":req}}})).await;assert_eq!(retry["result"]["structuredContent"]["operation_id"],operation);
        let invalid=request("component",c("color_temperature"),"color.temperature.set",json!({"mired":501}));
        let denied=mcp.rpc(json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"execute","arguments":{"request":invalid}}})).await;assert_eq!(denied["result"]["isError"],true);
    }
    let mut readonly=Mcp::start(&w,false,"2026-07-28").await;
    let req=request("component",c("color_xy"),"color.xy.set",json!({"x":0.5,"y":0.25}));
    let denied=readonly.rpc(json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"execute","arguments":{"request":req}}})).await;assert_eq!(denied["result"]["isError"],true);
}
