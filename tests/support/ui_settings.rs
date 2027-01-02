use super::*;

async fn call(
    w: &World,
    method: reqwest::Method,
    token: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut request = w
        .client
        .request(method, format!("{}/api/v1/ui/settings", w.url))
        .bearer_auth(token);
    if let Some(body) = body {
        request = request.json(&body);
    }
    let response = request.send().await.unwrap();
    let status = response.status();
    (status, response.json().await.unwrap_or(Value::Null))
}
async fn issue(w: &World, principal: &str, scopes: &[&str]) -> String {
    let issued: Value = w.client.post(format!("{}/api/v1/credentials", w.url)).bearer_auth(&w.token)
        .json(&json!({"request_id":Uuid::new_v4(),"admit_before":(Utc::now()+Duration::seconds(30)).to_rfc3339(),"principal":principal,"scopes":scopes}))
        .send().await.unwrap().json().await.unwrap();
    issued["token"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn each_principal_keeps_its_own_ui_settings_across_restarts_and_stale_pages_cannot_overwrite_them()
 {
    let mut w = World::start(false).await;
    let admin = w.token.clone();
    let (status, stored) = call(&w, reqwest::Method::GET, &admin, None).await;
    assert_eq!(status, 200, "{stored}");
    assert_eq!(stored["revision"], 0);
    assert_eq!(stored["settings"]["notifications"]["presentation"], "mixed");
    assert_eq!(stored["settings"]["language"], Value::Null);

    let mut chosen = stored["settings"].clone();
    chosen["language"] = json!("de");
    chosen["appearance"] = json!({"mode":"dark","style":"contrast"});
    chosen["notifications"]["presentation"] = json!("cards");
    chosen["notifications"]["categories"]["sensors"] = json!("off");
    chosen["logs"] = json!({"level":"debug","network":null,"follow":false});
    assert_eq!(stored["settings"]["layouts"]["devices"], "default");
    chosen["layouts"]["devices"] = json!("compact");
    let (status, saved) = call(
        &w,
        reqwest::Method::PUT,
        &admin,
        Some(json!({"expected_revision":0,"settings":chosen})),
    )
    .await;
    assert_eq!(status, 200, "{saved}");
    assert_eq!(saved, json!({"revision":1,"settings":chosen}));

    // A page that read revision 0 cannot overwrite revision 1.
    let (status, refused) = call(
        &w,
        reqwest::Method::PUT,
        &admin,
        Some(json!({"expected_revision":0,"settings":stored["settings"]})),
    )
    .await;
    assert_eq!(
        (status, refused["code"].as_str()),
        (StatusCode::CONFLICT, Some("revision_conflict")),
        "{refused}"
    );

    // Documents the UI cannot apply are refused before anything is written.
    let mut unknown = chosen.clone();
    unknown["notifications"]["sound"] = json!(true);
    assert_eq!(
        call(
            &w,
            reqwest::Method::PUT,
            &admin,
            Some(json!({"expected_revision":1,"settings":unknown}))
        )
        .await
        .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let mut tiles = chosen.clone();
    tiles["layouts"]["devices"] = json!("tiles");
    assert_eq!(
        call(
            &w,
            reqwest::Method::PUT,
            &admin,
            Some(json!({"expected_revision":1,"settings":tiles}))
        )
        .await
        .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let mut bad = chosen.clone();
    bad["appearance"]["style"] = json!("../theme");
    let (status, refused) = call(
        &w,
        reqwest::Method::PUT,
        &admin,
        Some(json!({"expected_revision":1,"settings":bad})),
    )
    .await;
    assert_eq!(
        (status, refused["code"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid_arguments")),
        "{refused}"
    );

    // A read-only principal has its own settings and may change them; the administrator's stay.
    let tablet = issue(&w, "kitchen-tablet", &["read"]).await;
    let (status, own) = call(&w, reqwest::Method::GET, &tablet, None).await;
    assert_eq!(
        (status, own["revision"].clone()),
        (StatusCode::OK, json!(0)),
        "{own}"
    );
    let mut quiet = own["settings"].clone();
    quiet["notifications"]["presentation"] = json!("highlights");
    let (status, saved) = call(
        &w,
        reqwest::Method::PUT,
        &tablet,
        Some(json!({"expected_revision":0,"settings":quiet})),
    )
    .await;
    assert_eq!(
        (status, saved["revision"].clone()),
        (StatusCode::OK, json!(1)),
        "{saved}"
    );
    // Settings are the reader's own, so a principal without read has none to keep.
    let logger = issue(&w, "log-collector", &["diagnostics"]).await;
    let (status, refused) = call(&w, reqwest::Method::GET, &logger, None).await;
    assert_eq!(
        (status, refused["code"].as_str()),
        (StatusCode::FORBIDDEN, Some("permission_denied")),
        "{refused}"
    );

    // Both survive a restart, each under its own principal.
    w.restart().await;
    assert_eq!(
        call(&w, reqwest::Method::GET, &admin, None).await.1,
        json!({"revision":1,"settings":chosen})
    );
    assert_eq!(
        call(&w, reqwest::Method::GET, &tablet, None).await.1,
        json!({"revision":1,"settings":quiet})
    );
}
