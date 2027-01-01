#[tokio::test]
async fn mcp_numeric_integer_values_match_rest_and_remain_bounded() {
    let w = World::start_extra(false,0,2,0,false,&["--color-capabilities","16"]).await;
    let page=w.get("/api/v1/resources").await;
    let target=page["items"].as_array().unwrap().iter().flat_map(|r|r["components"].as_array().unwrap())
        .find(|c|c["key"]=="color_temperature").unwrap()["id"].as_str().unwrap();
    for version in ["2025-11-25","2026-07-28"] {
        let mut mcp=Mcp::start(&w,true,version).await;
        let mut request=request("component",target,"color.temperature.set",json!({"mired":500.0}));
        request["timeout_ms"]=json!(2000.0);
        let reply=mcp.rpc(json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"execute","arguments":{"request":request}}})).await;
        let id=reply["result"]["structuredContent"]["operation_id"].as_str().unwrap_or_else(||panic!("{reply}"));
        assert_eq!(w.complete(id).await["status"],"succeeded");
        request["arguments"]["mired"]=json!(500);
        request["timeout_ms"]=json!(2000);
        let retry: Value=w.submit(&request).await.json().await.unwrap();
        assert_eq!(retry["operation_id"],id);
        for (index,value) in [json!(500.5),json!(501.0),json!("500"),json!(true)].into_iter().enumerate() {
            request["request_id"]=json!(Uuid::new_v4());request["arguments"]["mired"]=value;
            let reply=mcp.rpc(json!({"jsonrpc":"2.0","id":index+3,"method":"tools/call","params":{"name":"execute","arguments":{"request":request}}})).await;
            assert_eq!(reply["result"]["isError"],true,"{reply}");
        }
    }
}
