#[tokio::test]
async fn mcp_lists_touchlink_through_the_generic_tools_with_the_shared_availability() {
    let w = World::start(false).await;
    let mut mcp = Mcp::start(&w, true, "2026-07-28").await;
    let found = mcp.rpc(json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"available_actions","arguments":{"target_kind":"network","target_id":NETWORK}}})).await;
    let items = found["result"]["structuredContent"]["items"].as_array().unwrap();
    for name in ["network.touchlink.scan", "network.touchlink.identify", "network.touchlink.reset", "network.touchlink.hue_reset"] {
        let action = items.iter().find(|a| a["action"] == name).unwrap_or_else(|| panic!("{name}: {found}"));
        assert_eq!(action["available"], false, "{action}");
        assert_eq!(action["unavailable_reason"], "touchlink_unavailable");
    }
    let scan = request("network", NETWORK, "network.touchlink.scan", json!({}));
    let refused = mcp.rpc(json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"execute","arguments":{"request":scan}}})).await;
    assert_eq!(refused["result"]["isError"], true, "{refused}");
    // MCP tool errors carry the shared admission message.
    assert_eq!(
        refused["result"]["content"][0]["text"],
        "This coordinator's driver or firmware cannot send Touchlink (Inter-PAN) frames.",
        "{refused}"
    );
}
