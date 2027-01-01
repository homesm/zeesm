use super::*;
use sha2::{Digest, Sha256};

/// Serve a language source directory: `index.json` plus packs, from fixed bytes.
async fn source(files: Vec<(&'static str, Vec<u8>)>) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let files = std::sync::Arc::new(files);
    tokio::spawn(async move {
        let app = axum::Router::new().route(
            "/packs/{file}",
            axum::routing::get(
                move |axum::extract::Path(file): axum::extract::Path<String>| {
                    let files = files.clone();
                    async move {
                        files
                            .iter()
                            .find(|(name, _)| *name == file)
                            .map(|(_, bytes)| bytes.clone())
                            .ok_or(axum::http::StatusCode::NOT_FOUND)
                    }
                },
            ),
        );
        axum::serve(listener, app).await.unwrap();
    });
    format!("http://{address}/packs/")
}
fn pack(locale: &str, text: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({"schema_version":1,"locale":locale,"name":"Deutsch","machine_translated":true,"messages":{"Devices":text,"{count} devices":{"one":"{count} Gerät","other":"{count} Geräte"}}})).unwrap()
}
fn entry(locale: &str, bytes: &[u8]) -> Value {
    json!({"locale":locale,"name":"Deutsch","file":format!("{locale}.json"),"size":bytes.len(),"sha256":hex::encode(Sha256::digest(bytes)),"machine_translated":true})
}
async fn call(w: &World, method: reqwest::Method, path: &str, token: &str) -> (StatusCode, Value) {
    let response = w
        .client
        .request(method, format!("{}{path}", w.url))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    let status = response.status();
    (status, response.json().await.unwrap_or(Value::Null))
}

#[tokio::test]
async fn language_packs_install_verify_serve_publicly_and_remove() {
    let mut w = World::start(false).await;
    let good = pack("de", "Geräte");
    let tampered = pack("fr", "Appareils");
    let mut listed = entry("fr", &tampered);
    listed["sha256"] = json!("0".repeat(64));
    let wrong_locale = pack("de", "x");
    let url = source(vec![
        (
            "index.json",
            serde_json::to_vec(&json!({"schema_version":1,"languages":[entry("de",&good),listed,entry("it",&wrong_locale)]})).unwrap(),
        ),
        ("de.json", good.clone()),
        ("fr.json", tampered),
        ("it.json", wrong_locale),
    ])
    .await;
    let mut config: zeesm::config::Config =
        toml::from_str(&std::fs::read_to_string(&w.config).unwrap()).unwrap();
    config.ui.enabled = true;
    config.ui.assets_dir = super::ui_package_tests::package(&w);
    config.ui.language_packs_url = Some(url);
    std::fs::write(&w.config, toml::to_string(&config).unwrap()).unwrap();
    w.restart().await;
    let admin = w.token.clone();

    // Nothing is installed; the public index is empty and needs no credential.
    let index: Value = w
        .client
        .get(format!("{}/languages/index.json", w.url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(index["languages"], json!([]));
    let (status, listing) = call(
        &w,
        reqwest::Method::GET,
        "/api/v1/ui/languages?available=true",
        &admin,
    )
    .await;
    assert_eq!(status, 200, "{listing}");
    assert_eq!(listing["source_configured"], true);
    assert_eq!(listing["available"].as_array().unwrap().len(), 3);

    // A read-only principal can list but not change languages.
    let issued: Value = w.client.post(format!("{}/api/v1/credentials", w.url)).bearer_auth(&admin)
        .json(&json!({"request_id":Uuid::new_v4(),"admit_before":(Utc::now()+Duration::seconds(30)).to_rfc3339(),"principal":"language-reader","scopes":["read"]}))
        .send().await.unwrap().json().await.unwrap();
    let reader = issued["token"].as_str().unwrap().to_owned();
    assert_eq!(
        call(&w, reqwest::Method::GET, "/api/v1/ui/languages", &reader)
            .await
            .0,
        200
    );
    assert_eq!(
        call(&w, reqwest::Method::PUT, "/api/v1/ui/languages/de", &reader)
            .await
            .0,
        403
    );
    // Configuration authority limited to one network (device settings) changes no
    // gateway-wide UI files and starts no download from the language source.
    let issued: Value = w.client.post(format!("{}/api/v1/credentials", w.url)).bearer_auth(&admin)
        .json(&json!({"request_id":Uuid::new_v4(),"admit_before":(Utc::now()+Duration::seconds(30)).to_rfc3339(),"principal":"network-settings","scopes":["read","configuration.manage"],"networks":[NETWORK]}))
        .send().await.unwrap().json().await.unwrap();
    let scoped = issued["token"].as_str().unwrap().to_owned();
    for (method, path) in [
        (reqwest::Method::PUT, "/api/v1/ui/languages/de"),
        (reqwest::Method::DELETE, "/api/v1/ui/languages/de"),
        (reqwest::Method::GET, "/api/v1/ui/languages?available=true"),
    ] {
        assert_eq!(call(&w, method, path, &scoped).await.0, 403, "{path}");
    }

    // Digest and locale mismatches are refused and leave nothing installed.
    let (status, refused) = call(&w, reqwest::Method::PUT, "/api/v1/ui/languages/fr", &admin).await;
    assert_eq!(status, 422, "{refused}");
    assert!(
        refused["message"].as_str().unwrap().contains("SHA-256"),
        "{refused}"
    );
    assert_eq!(
        call(&w, reqwest::Method::PUT, "/api/v1/ui/languages/it", &admin)
            .await
            .0,
        422
    );
    assert_eq!(
        call(&w, reqwest::Method::PUT, "/api/v1/ui/languages/xx", &admin)
            .await
            .0,
        422
    );
    assert_eq!(
        call(&w, reqwest::Method::PUT, "/api/v1/ui/languages/en", &admin)
            .await
            .0,
        422
    );
    assert_eq!(
        w.client
            .get(format!("{}/languages/fr.json", w.url))
            .send()
            .await
            .unwrap()
            .status(),
        404
    );

    let (status, installed) =
        call(&w, reqwest::Method::PUT, "/api/v1/ui/languages/de", &admin).await;
    assert_eq!(status, 200, "{installed}");
    let served = w
        .client
        .get(format!("{}/languages/de.json", w.url))
        .send()
        .await
        .unwrap();
    assert_eq!(served.status(), 200);
    assert_eq!(served.bytes().await.unwrap().as_ref(), good.as_slice());
    let index: Value = w
        .client
        .get(format!("{}/languages/index.json", w.url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(index["languages"][0]["locale"], "de");
    assert_eq!(index["languages"][0]["machine_translated"], true);
    for path in [
        "/languages/..%2Fzeesm.sqlite",
        "/languages/de",
        "/languages/DE.json",
    ] {
        assert_eq!(
            w.client
                .get(format!("{}{path}", w.url))
                .send()
                .await
                .unwrap()
                .status(),
            404,
            "{path}"
        );
    }

    // Installed packs survive a restart; removal unlists and deletes the pack.
    w.restart().await;
    assert_eq!(
        w.client
            .get(format!("{}/languages/de.json", w.url))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    let (status, removed) = call(
        &w,
        reqwest::Method::DELETE,
        "/api/v1/ui/languages/de",
        &admin,
    )
    .await;
    assert_eq!(
        (status, removed["removed"].clone()),
        (StatusCode::OK, json!(true))
    );
    assert_eq!(
        w.client
            .get(format!("{}/languages/de.json", w.url))
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    let (_, listing) = call(&w, reqwest::Method::GET, "/api/v1/ui/languages", &admin).await;
    assert_eq!(listing["installed"], json!([]));
}
