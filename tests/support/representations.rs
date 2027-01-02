use super::*;

#[tokio::test]
async fn object_etags_follow_exact_bytes_changes_and_current_authorization() {
    use sha2::{Digest, Sha256};
    let mut w = World::start(false).await;
    let (id, cid) = w.component().await;
    let other = w.get("/api/v1/resources").await["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] != id)
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let limited = w.grant("other-device-reader", &["read"], &[&other]).await;
    let url = format!("{}/api/v1/resources/{id}", w.url);
    let first = w
        .client
        .get(&url)
        .bearer_auth(&w.token)
        .send()
        .await
        .unwrap();
    assert_eq!(first.status(), 200);
    let tag = first.headers()["etag"].to_str().unwrap().to_owned();
    assert_eq!(first.headers()["cache-control"], "no-store");
    assert_eq!(first.headers()["vary"], "Authorization, Cookie");
    let bytes = first.bytes().await.unwrap();
    assert_eq!(tag, format!("\"{}\"", hex::encode(Sha256::digest(&bytes))));
    for condition in [
        tag.clone(),
        format!("W/{tag}"),
        format!("\"old\", W/{tag}"),
        "*".into(),
    ] {
        let r = w
            .client
            .get(&url)
            .bearer_auth(&w.token)
            .header("if-none-match", condition)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 304);
        assert_eq!(r.headers()["etag"], tag);
        assert!(r.bytes().await.unwrap().is_empty());
    }
    assert_eq!(
        w.client
            .get(&url)
            .header("if-none-match", &tag)
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    let denied = w
        .client
        .get(&url)
        .bearer_auth(&limited)
        .header("if-none-match", &tag)
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), 404);
    assert!(!denied.headers().contains_key("etag"));
    execute(&w, "component", &cid, "switch.set", json!({"on":true})).await;
    assert_eq!(
        w.client
            .get(&url)
            .bearer_auth(&w.token)
            .header("if-none-match", &tag)
            .send()
            .await
            .unwrap()
            .status(),
        304,
        "telemetry is a separate representation"
    );
    execute(
        &w,
        "resource",
        &id,
        "device.settings",
        json!({"name":"New device name"}),
    )
    .await;
    let changed = w
        .client
        .get(&url)
        .bearer_auth(&w.token)
        .header("if-none-match", &tag)
        .send()
        .await
        .unwrap();
    assert_eq!(changed.status(), 200);
    assert_ne!(changed.headers()["etag"], tag);
    assert_eq!(
        changed.json::<Value>().await.unwrap()["name"],
        "New device name"
    );
    assert_eq!(
        w.client
            .get(format!("{}/api/v1/resources/{}", w.url, Uuid::new_v4()))
            .bearer_auth(&w.token)
            .header("if-none-match", "*")
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    let operation = execute(&w, "component", &cid, "switch.set", json!({"on":false})).await;
    let operation_url = format!(
        "{}/api/v1/operations/{}",
        w.url,
        operation["operation_id"].as_str().unwrap()
    );
    let r = w
        .client
        .get(&operation_url)
        .bearer_auth(&w.token)
        .send()
        .await
        .unwrap();
    let tag = r.headers()["etag"].to_str().unwrap().to_owned();
    w.restart().await;
    assert_eq!(
        w.client
            .get(&operation_url)
            .bearer_auth(&w.token)
            .header("if-none-match", tag)
            .send()
            .await
            .unwrap()
            .status(),
        304
    );
}
