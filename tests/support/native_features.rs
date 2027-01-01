use super::*;

#[tokio::test]
async fn native_feature_attributes_are_typed_endpoint_scoped_and_durable() {
    let mut world = World::start_extra(false, &["--color-capabilities", "25"]).await;
    let resource = world.get("/api/v1/resources").await["items"][0].clone();
    let id = resource["id"].as_str().unwrap();
    let interview = world
        .get(&format!("/api/v1/resources/{id}/interview"))
        .await;
    let facts = &interview["descriptor"]["interview_attributes"];
    assert_eq!(
        facts,
        &json!([
            {"endpoint":1,"cluster":768,"attribute":16394,"data_type":25,"value":25},
            {"endpoint":1,"cluster":768,"attribute":16395,"data_type":33,"value":153},
            {"endpoint":1,"cluster":768,"attribute":16396,"data_type":33,"value":500}
        ])
    );
    world.restart().await;
    let restored = world
        .get(&format!("/api/v1/resources/{id}/interview"))
        .await;
    assert_eq!(restored["descriptor"]["interview_attributes"], *facts);
    assert_eq!(
        world.get(&format!("/api/v1/resources/{id}")).await["components"],
        resource["components"]
    );
}

#[tokio::test]
async fn native_optional_feature_facts_never_guess_missing_or_wrong_type_capabilities() {
    for (mode, count) in [("unsupported", 0), ("missing", 2), ("wrong-type", 2)] {
        let world = World::start_extra(
            false,
            &["--color-capabilities", "25", "--color-metadata-mode", mode],
        )
        .await;
        let resource = world.get("/api/v1/resources").await["items"][0].clone();
        let id = resource["id"].as_str().unwrap();
        let interview = world
            .get(&format!("/api/v1/resources/{id}/interview"))
            .await;
        let facts = interview["descriptor"]["interview_attributes"]
            .as_array()
            .unwrap();
        assert_eq!(facts.len(), count, "{mode}");
        assert!(!facts.iter().any(|fact| fact["attribute"] == 16394));
        if mode == "wrong-type" {
            let mut request = request("resource", id, "device.interview", json!({}));
            request["expected_revision"] = resource["revision"].clone();
            let admitted = world.submit(&request).await;
            let completed = world
                .complete(admitted["operation_id"].as_str().unwrap())
                .await;
            assert_eq!(completed["status"], "failed", "{completed}");
            assert_eq!(
                world
                    .get(&format!("/api/v1/resources/{id}/interview"))
                    .await["descriptor"],
                interview["descriptor"]
            );
        }
    }
}
