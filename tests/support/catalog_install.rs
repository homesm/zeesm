//! Installation of catalog packages by a running gateway.
use super::super::configuration_apply_tests::{accepted, application, candidate, outcome};
use super::*;
#[path = "catalog_selection.rs"]
mod selection_tests;

#[tokio::test]
async fn catalog_install_migrates_schema_five_and_rejects_corrupt_records_before_recovery() {
    let mut w = World::start(false).await;
    let prior = w.get("/api/v1/configuration").await;
    w.daemon.take();
    db(&w).execute_batch("DROP TABLE catalog_installations; DROP TABLE catalog_repository; DROP TABLE catalog_selection; PRAGMA user_version=5; PRAGMA wal_checkpoint(TRUNCATE)").unwrap();
    w.restart().await;
    assert_eq!(
        w.get("/api/v1/configuration").await["revision"],
        prior["revision"]
    );
    assert_eq!(
        db(&w)
            .pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
            .unwrap(),
        16
    );
    let f = Fixture::new().await;
    let bytes = publish(&f);
    setup(&w, &f).await;
    let artifact = upload(&w, &w.token, &bytes).await;
    let receipt = accepted(&w, &install_request(&w, &artifact).await).await;
    assert_eq!(
        outcome(&w, receipt["operation_id"].as_str().unwrap()).await["status"],
        "succeeded"
    );
    w.daemon.take();
    db(&w)
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
        .unwrap();
    let path = w.dir.path().join("data/zeesm.sqlite");
    let original = std::fs::read(&path).unwrap();
    for mutation in [
        "UPDATE catalog_installations SET body=zeroblob(131073)",
        "UPDATE catalog_installations SET reserved_bytes=0",
        "UPDATE catalog_installations SET id='../../../escape'",
        "DROP TABLE catalog_repository",
    ] {
        let conn = db(&w);
        conn.execute_batch(mutation).unwrap();
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
            .unwrap();
        drop(conn);
        crate::storage_recovery_tests::rejected(&w).await;
        std::fs::write(&path, &original).unwrap();
    }
    w.restart().await;
    assert_eq!(
        w.get("/api/v1/catalogs").await["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[cfg(unix)]
#[tokio::test]
async fn catalog_install_recovery_refuses_linked_parent_and_preserves_external_files() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let mut w = World::start(false).await;
    let f = Fixture::new().await;
    let bytes = publish(&f);
    setup(&w, &f).await;
    let artifact = upload(&w, &w.token, &bytes).await;
    f.delay(3000);
    let receipt = accepted(&w, &install_request(&w, &artifact).await).await;
    let id = receipt["operation_id"].as_str().unwrap();
    pending(&w, id).await;
    w.daemon.take();
    db(&w)
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
        .unwrap();
    // The installation still waited for the list, so it had made no directory yet.
    let catalogs = w.dir.path().join("data/catalogs");
    assert!(!catalogs.exists());
    std::fs::create_dir(&catalogs).unwrap();
    std::fs::set_permissions(&catalogs, std::fs::Permissions::from_mode(0o700)).unwrap();
    let parent = catalogs.join("generations");
    let external = f._directory.path().join("outside");
    std::fs::create_dir_all(external.join(id)).unwrap();
    let sentinel = external.join(id).join("preserve");
    std::fs::write(&sentinel, b"outside retained catalog storage").unwrap();
    symlink(&external, &parent).unwrap();
    crate::storage_recovery_tests::rejected(&w).await;
    assert_eq!(
        std::fs::read(&sentinel).unwrap(),
        b"outside retained catalog storage"
    );
    std::fs::remove_file(&parent).unwrap();
    std::fs::create_dir(&parent).unwrap();
    std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o700)).unwrap();
    f.delay(0);
    w.restart().await;
    empty(&w).await;
}
fn db(w: &World) -> rusqlite::Connection {
    rusqlite::Connection::open(w.dir.path().join("data/zeesm.sqlite")).unwrap()
}

#[tokio::test]
async fn catalog_install_failed_completion_rolls_back_record_and_reclaims_published_files() {
    let w = World::start(false).await;
    let f = Fixture::new().await;
    let bytes = publish(&f);
    setup(&w, &f).await;
    let artifact = upload(&w, &w.token, &bytes).await;
    let body = install_request(&w, &artifact).await;
    db(&w).execute_batch("CREATE TRIGGER fail_catalog_finish BEFORE UPDATE ON catalog_installations WHEN NEW.body IS NOT NULL BEGIN SELECT RAISE(ABORT,'injected commit failure'); END").unwrap();
    let receipt = accepted(&w, &body).await;
    let id = receipt["operation_id"].as_str().unwrap();
    let op = outcome(&w, id).await;
    assert_eq!(op["status"], "failed", "{op}");
    assert_eq!(op["error"]["code"], "unavailable");
    empty(&w).await;
    assert!(
        !w.dir
            .path()
            .join(format!("data/catalogs/generations/{id}"))
            .exists()
    );
    assert!(
        w.get("/api/v1/catalogs").await["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(accepted(&w, &body).await["operation_id"], id);
    db(&w)
        .execute_batch("DROP TRIGGER fail_catalog_finish")
        .unwrap();
    let receipt = accepted(&w, &install_request(&w, &artifact).await).await;
    assert_eq!(
        outcome(&w, receipt["operation_id"].as_str().unwrap()).await["status"],
        "succeeded"
    );
    let (_, component) = w.component().await;
    assert_eq!(
        execute(&w, "component", &component, "switch.toggle", json!({})).await["status"],
        "succeeded"
    );
}
pub(super) async fn setup(w: &World, f: &Fixture) {
    let (view, mut config) = candidate(w).await;
    config.catalog_repository = Some(zeesm::catalog_install::Repository {
        list_url: f.list.clone(),
    });
    let receipt = accepted(w, &application(&config, &view["revision"])).await;
    let op = outcome(w, receipt["operation_id"].as_str().unwrap()).await;
    assert_eq!(op["status"], "succeeded", "{op}");
}
async fn upload(w: &World, token: &str, bytes: &[u8]) -> Value {
    let response = w
        .client
        .post(format!("{}/api/v1/artifacts", w.url))
        .bearer_auth(token)
        .header("content-type", "application/octet-stream")
        .header("x-zeesm-artifact-kind", "profile")
        .header("x-zeesm-artifact-length", bytes.len())
        .header("x-zeesm-artifact-sha256", hash(bytes))
        .body(bytes.to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 201, "{}", response.text().await.unwrap());
    response.json().await.unwrap()
}
async fn install_request(w: &World, artifact: &Value) -> Value {
    let mut body = request(
        "service",
        "daemon",
        "catalog.install",
        json!({"artifact_id":artifact["artifact_id"],"target":TARGET}),
    );
    body["expected_revision"] = w.get("/api/v1/configuration").await["revision"].clone();
    body["timeout_ms"] = json!(30000);
    body
}
async fn pending(w: &World, id: &str) {
    for _ in 0..100 {
        if db(w)
            .query_row(
                "SELECT count(*) FROM catalog_installations WHERE id=?1 AND body IS NULL",
                [id],
                |r| r.get::<_, i64>(0),
            )
            .unwrap()
            == 1
        {
            return;
        }
        tokio::time::sleep(Wait::from_millis(10)).await;
    }
    panic!("catalog work reservation missing");
}
async fn empty(w: &World) {
    for _ in 0..100 {
        if db(w)
            .query_row("SELECT count(*) FROM catalog_installations", [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap()
            == 0
        {
            return;
        }
        tokio::time::sleep(Wait::from_millis(10)).await;
    }
    panic!("catalog reservation was not reclaimed");
}
async fn token(w: &World, name: &str, scopes: &[&str], resources: &[&str]) -> String {
    let response=w.client.post(format!("{}/api/v1/credentials",w.url)).bearer_auth(&w.token)
        .json(&json!({"request_id":Uuid::new_v4(),"admit_before":(Utc::now()+Duration::seconds(30)).to_rfc3339(),"principal":name,"scopes":scopes,"resources":resources}))
        .send().await.unwrap();
    assert_eq!(response.status(), 200);
    response.json::<Value>().await.unwrap()["token"]
        .as_str()
        .unwrap()
        .into()
}
pub(super) fn publish(f: &Fixture) -> Vec<u8> {
    let files = members(f._directory.path());
    let bytes = package(&manifest(&files), &files, "");
    f.publish(&bytes);
    bytes
}

#[tokio::test]
async fn catalog_install_is_durable_idempotent_and_keeps_active_device_interpretation() {
    let mut w = World::start(false).await;
    let f = Fixture::new().await;
    let bytes = publish(&f);
    setup(&w, &f).await;
    let identities = w.component().await;
    let epoch = w.get("/api/v1/info").await["epoch"].clone();
    let schema = w.get("/api/v1/schema").await;
    assert!(schema["paths"]["/api/v1/catalogs"]["get"].is_object());
    let actions = w
        .get("/api/v1/actions?target_kind=service&target_id=daemon")
        .await;
    assert!(
        actions["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["action"] == "catalog.install" && a["available"] == true)
    );
    let artifact = upload(&w, &w.token, &bytes).await;
    let body = install_request(&w, &artifact).await;
    let receipt = accepted(&w, &body).await;
    let id = receipt["operation_id"].as_str().unwrap();
    let op = outcome(&w, id).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    assert_eq!(op["result"]["generation_id"], id);
    assert_eq!(op["result"]["status"], "installed");
    assert!(op["result"].get("directory").is_none());
    let generation = w.dir.path().join(format!("data/catalogs/generations/{id}"));
    for (name, content) in members(f._directory.path()) {
        assert_eq!(std::fs::read(generation.join(name)).unwrap(), content);
    }
    assert_eq!(w.get("/api/v1/info").await["epoch"], epoch);
    assert_eq!(
        w.get("/api/v1/configuration").await["revision"],
        body["expected_revision"]
    );
    for restart in [false, true] {
        if restart {
            w.restart().await;
        }
        assert_eq!(accepted(&w, &body).await["operation_id"], id);
        let listed = w.get("/api/v1/catalogs").await;
        assert_eq!(listed["items"].as_array().unwrap().len(), 1);
        assert_eq!(listed["items"][0], op["result"]);
        assert_eq!(w.component().await, identities);
        assert_eq!(
            execute(&w, "component", &identities.1, "switch.toggle", json!({})).await["status"],
            "succeeded"
        );
    }
}

#[tokio::test]
async fn catalog_install_permissions_owner_and_argument_boundaries() {
    let w = World::start(false).await;
    assert_eq!(w.get("/api/v1/catalogs").await["items"], json!([]));
    assert!(!w.dir.path().join("data/catalogs").exists());
    let f = Fixture::new().await;
    let bytes = publish(&f);
    let artifact = upload(&w, &w.token, &bytes).await;
    let mut body = install_request(&w, &artifact).await;
    assert_eq!(w.submit(&body).await.status(), 409);
    setup(&w, &f).await;
    body = install_request(&w, &artifact).await;
    let (resource, _) = w.component().await;
    for (name, scopes, resources) in [
        ("reader", vec!["read"], vec![]),
        (
            "scoped",
            vec!["read", "profiles.manage"],
            vec![resource.as_str()],
        ),
        ("noread", vec!["profiles.manage"], vec![]),
    ] {
        let t = token(&w, name, &scopes, &resources).await;
        let response = w
            .client
            .post(format!("{}/api/v1/operations", w.url))
            .bearer_auth(&t)
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 403);
        assert_eq!(
            w.client
                .get(format!("{}/api/v1/catalogs", w.url))
                .bearer_auth(&t)
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
    }
    let t = token(&w, "publisher", &["read", "profiles.manage"], &[]).await;
    let response = w
        .client
        .post(format!("{}/api/v1/operations", w.url))
        .bearer_auth(&t)
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 202);
    let receipt: Value = response.json().await.unwrap();
    let op = outcome(&w, receipt["operation_id"].as_str().unwrap()).await;
    assert_eq!(op["error"]["code"], "not_found");
    let owned = upload(&w, &t, &bytes).await;
    let owned_body = install_request(&w, &owned).await;
    let response = w
        .client
        .post(format!("{}/api/v1/operations", w.url))
        .bearer_auth(&t)
        .json(&owned_body)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 202);
    let receipt: Value = response.json().await.unwrap();
    let op = outcome(&w, receipt["operation_id"].as_str().unwrap()).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    for target in [
        "../profiles/x.tar.zst",
        "releases/x.tar.zst",
        "profiles/a/../x.tar.zst",
        "profiles/.hidden.tar.zst",
    ] {
        let mut bad = install_request(&w, &owned).await;
        bad["arguments"]["target"] = json!(target);
        assert_eq!(w.submit(&bad).await.status(), 422);
    }
    body["request_id"] = json!(Uuid::new_v4());
    body["expected_revision"] = json!("1");
    assert_eq!(w.submit(&body).await.status(), 409);
}

#[tokio::test]
async fn catalog_install_takes_only_the_package_its_current_list_names() {
    let w = World::start(false).await;
    let f = Fixture::new().await;
    let bytes = publish(&f);
    setup(&w, &f).await;
    let valid = upload(&w, &w.token, &bytes).await;
    let refused = async |artifact: &Value| {
        let receipt = accepted(&w, &install_request(&w, artifact).await).await;
        let op = outcome(&w, receipt["operation_id"].as_str().unwrap()).await;
        assert_eq!(op["status"], "failed", "{op}");
        assert_eq!(op["error"]["code"], "catalog_verification_failed");
        empty(&w).await;
        let generations = w.dir.path().join("data/catalogs/generations");
        let left = std::fs::read_dir(generations).map_or(0, |entries| entries.count());
        assert_eq!(left, 0, "a refused package left files");
    };
    // Another file, and the package with one bit changed.
    refused(&upload(&w, &w.token, b"another file").await).await;
    let mut changed = bytes.clone();
    let middle = changed.len() / 2;
    changed[middle] ^= 1;
    refused(&upload(&w, &w.token, &changed).await).await;
    // The list no longer names the package, then cannot be read at all.
    f.publish_list(json!([listed("profiles/other.tar.zst", &bytes)]));
    refused(&valid).await;
    f.serve("packages.json", b"[]");
    refused(&valid).await;
    // The administrator may name another list at any time.
    let other = Fixture::new().await;
    other.publish(&bytes);
    setup(&w, &other).await;
    let receipt = accepted(&w, &install_request(&w, &valid).await).await;
    let op = outcome(&w, receipt["operation_id"].as_str().unwrap()).await;
    assert_eq!(op["status"], "succeeded", "{op}");
}

#[tokio::test]
async fn catalog_install_reserves_shared_disk_quota_and_releases_failed_work() {
    let w = World::start(false).await;
    let f = Fixture::new().await;
    let bytes = publish(&f);
    setup(&w, &f).await;
    let artifact = upload(&w, &w.token, &bytes).await;
    // Fault injection keeps file contents small while exercising the durable
    // reservations used for in-progress uploads of their declared full length.
    db(&w)
        .execute(
            "UPDATE artifacts SET length=67108864 WHERE id=?1",
            [artifact["artifact_id"].as_str().unwrap()],
        )
        .unwrap();
    // Pending imports fill most of the 512 MiB shared quota, leaving room for the
    // installation's work but not for another 32 MiB upload.
    let fillers = [128, 128, 96].map(|mib: i64| (Uuid::new_v4().to_string(), mib * 1024 * 1024));
    let now = chrono::Utc::now().timestamp();
    for (id, length) in &fillers {
        db(&w)
            .execute(
                "INSERT INTO artifacts VALUES(?1,'backup_import','admin',?2,?3,?4,?5,0)",
                rusqlite::params![id, length, "0".repeat(64), now, now + 3600],
            )
            .unwrap();
    }
    f.publish_list(json!([listed(TARGET, b"another package")]));
    f.delay(1000);
    let receipt = accepted(&w, &install_request(&w, &artifact).await).await;
    let id = receipt["operation_id"].as_str().unwrap();
    pending(&w, id).await;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (_, component) = w.component().await;
    assert_eq!(
        execute(&w, "component", &component, "switch.toggle", json!({})).await["status"],
        "succeeded"
    );
    let address = w.url.trim_start_matches("http://");
    let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
    stream.write_all(format!("POST /api/v1/artifacts HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {}\r\nContent-Type: application/octet-stream\r\nX-Zeesm-Artifact-Kind: ota\r\nX-Zeesm-Artifact-Length: 33554432\r\nX-Zeesm-Artifact-Sha256: {}\r\nContent-Length: 33554432\r\nConnection: close\r\n\r\n",w.token,"0".repeat(64)).as_bytes()).await.unwrap();
    let mut reply = [0u8; 4096];
    let size = tokio::time::timeout(Wait::from_secs(5), stream.read(&mut reply))
        .await
        .unwrap()
        .unwrap();
    assert!(
        std::str::from_utf8(&reply[..size])
            .unwrap()
            .starts_with("HTTP/1.1 429")
    );
    assert_eq!(outcome(&w, id).await["status"], "failed");
    empty(&w).await;
    for (id, _) in &fillers {
        db(&w)
            .execute("DELETE FROM artifacts WHERE id=?1", [id])
            .unwrap();
    }
    db(&w)
        .execute(
            "UPDATE artifacts SET length=?1 WHERE id=?2",
            rusqlite::params![
                bytes.len() as i64,
                artifact["artifact_id"].as_str().unwrap()
            ],
        )
        .unwrap();
    f.publish(&bytes);
    f.delay(0);
    for _ in 0..3 {
        let receipt = accepted(&w, &install_request(&w, &artifact).await).await;
        assert_eq!(
            outcome(&w, receipt["operation_id"].as_str().unwrap()).await["status"],
            "succeeded"
        );
    }
    let receipt = accepted(&w, &install_request(&w, &artifact).await).await;
    assert_eq!(
        outcome(&w, receipt["operation_id"].as_str().unwrap()).await["error"]["code"],
        "resource_limit"
    );
    assert_eq!(
        w.get("/api/v1/catalogs").await["items"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
}

#[tokio::test]
async fn catalog_install_restart_reclaims_interrupted_work_without_replaying_it() {
    let mut w = World::start(false).await;
    let f = Fixture::new().await;
    let bytes = publish(&f);
    setup(&w, &f).await;
    let artifact = upload(&w, &w.token, &bytes).await;
    let body = install_request(&w, &artifact).await;
    f.delay(3000);
    let receipt = accepted(&w, &body).await;
    let id = receipt["operation_id"].as_str().unwrap();
    pending(&w, id).await;
    w.daemon.take();
    // Simulate the durable rename having reached disk before its SQL receipt.
    let directory = w.dir.path().join(format!("data/catalogs/generations/{id}"));
    // The daemon may not have made the generations folder yet; make it owner-only as it would.
    let mut folders = std::fs::DirBuilder::new();
    folders.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        folders.mode(0o700);
        folders.create(&directory).unwrap();
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    #[cfg(not(unix))]
    folders.create(&directory).unwrap();
    std::fs::write(directory.join("incomplete"), b"interrupted publication").unwrap();
    f.delay(0);
    w.restart().await;
    empty(&w).await;
    assert!(!directory.exists());
    assert_eq!(outcome(&w, id).await["status"], "unknown");
    assert_eq!(accepted(&w, &body).await["operation_id"], id);
    let receipt = accepted(&w, &install_request(&w, &artifact).await).await;
    assert_eq!(
        outcome(&w, receipt["operation_id"].as_str().unwrap()).await["status"],
        "succeeded"
    );
}

#[tokio::test]
async fn catalog_install_deadline_and_revocation_prevent_publication() {
    let w = World::start(false).await;
    let f = Fixture::new().await;
    let bytes = publish(&f);
    setup(&w, &f).await;
    f.delay(500);
    let artifact = upload(&w, &w.token, &bytes).await;
    let mut body = install_request(&w, &artifact).await;
    body["timeout_ms"] = json!(100);
    let receipt = accepted(&w, &body).await;
    let op = outcome(&w, receipt["operation_id"].as_str().unwrap()).await;
    assert!(
        matches!(op["status"].as_str(), Some("failed" | "expired")),
        "{op}"
    );
    empty(&w).await;
    let t = token(&w, "revoked", &["read", "profiles.manage"], &[]).await;
    let artifact = upload(&w, &t, &bytes).await;
    let body = install_request(&w, &artifact).await;
    let response = w
        .client
        .post(format!("{}/api/v1/operations", w.url))
        .bearer_auth(&t)
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 202);
    let receipt: Value = response.json().await.unwrap();
    let id = receipt["operation_id"].as_str().unwrap();
    pending(&w, id).await;
    let response = w
        .client
        .post(format!("{}/api/v1/credentials/revoked/revoke", w.url))
        .bearer_auth(&w.token)
        .json(&json!({"request_id":Uuid::new_v4(),"admit_before":(Utc::now()+Duration::seconds(30)).to_rfc3339()}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 202, "{}", response.text().await.unwrap());
    assert_ne!(outcome(&w, id).await["status"], "succeeded");
    empty(&w).await;
    assert!(
        w.get("/api/v1/catalogs").await["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}
