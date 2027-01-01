use super::*;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
fn sha(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}
fn post(w: &World, token: &str, kind: &str, bytes: &[u8]) -> reqwest::RequestBuilder {
    w.client
        .post(format!("{}/api/v1/artifacts", w.url))
        .bearer_auth(token)
        .header("content-type", "application/octet-stream")
        .header("x-zeesm-artifact-kind", kind)
        .header("x-zeesm-artifact-length", bytes.len())
        .header("x-zeesm-artifact-sha256", sha(bytes))
        .body(bytes.to_vec())
}
fn database(w: &World) -> rusqlite::Connection {
    rusqlite::Connection::open(w.dir.path().join("data/zeesm.sqlite")).unwrap()
}
fn count(w: &World) -> usize {
    database(w)
        .query_row("SELECT count(*) FROM artifacts", [], |r| r.get::<_, i64>(0))
        .unwrap() as usize
}
async fn settled(w: &World, expected: usize) {
    for _ in 0..100 {
        if count(w) == expected {
            return;
        }
        tokio::time::sleep(Wait::from_millis(20)).await;
    }
    assert_eq!(count(w), expected);
}
async fn upload(w: &World, kind: &str, bytes: &[u8]) -> Value {
    let response = post(w, &w.token, kind, bytes).send().await.unwrap();
    let status = response.status();
    let value: Value = response.json().await.unwrap();
    assert_eq!(status, 201, "{value}");
    value
}
async fn download(w: &World, token: &str, id: &str) -> reqwest::Response {
    w.client
        .get(format!("{}/api/v1/artifacts/{id}", w.url))
        .bearer_auth(token)
        .send()
        .await
        .unwrap()
}
async fn partial(w: &World, token: &str, length: usize) -> tokio::net::TcpStream {
    let address = w.url.trim_start_matches("http://");
    let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
    stream.write_all(format!("POST /api/v1/artifacts HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/octet-stream\r\nX-Zeesm-Artifact-Kind: profile\r\nX-Zeesm-Artifact-Length: {length}\r\nX-Zeesm-Artifact-Sha256: {}\r\nContent-Length: {length}\r\nConnection: close\r\n\r\nx",sha(&vec![b'x';length])).as_bytes()).await.unwrap();
    stream
}

#[tokio::test]
async fn artifact_roundtrip_survives_restart_without_changing_devices() {
    let mut w = World::start(false).await;
    let identities = w.component().await;
    let bytes = (0..2 * 1024 * 1024 + 17)
        .map(|i| (i % 251) as u8)
        .collect::<Vec<_>>();
    let metadata = upload(&w, "profile", &bytes).await;
    let id = metadata["artifact_id"].as_str().unwrap();
    assert_eq!(metadata["length"], bytes.len());
    assert_eq!(metadata["sha256"], sha(&bytes));
    assert_eq!(metadata["download_allowed"], true);
    assert!(metadata.get("principal").is_none());
    let created =
        chrono::DateTime::parse_from_rfc3339(metadata["created_at"].as_str().unwrap()).unwrap();
    let expires =
        chrono::DateTime::parse_from_rfc3339(metadata["expires_at"].as_str().unwrap()).unwrap();
    assert_eq!((expires - created).num_seconds(), 86400);
    let path = w.dir.path().join(format!("data/artifacts/{id}.blob"));
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    for restart in [false, true] {
        if restart {
            w.restart().await;
        }
        let response = download(&w, &w.token, id).await;
        assert_eq!(response.status(), 200);
        assert_eq!(response.headers()["x-zeesm-artifact-sha256"], sha(&bytes));
        assert_eq!(response.headers()["cache-control"], "no-store");
        assert_eq!(response.bytes().await.unwrap().as_ref(), bytes);
        assert_eq!(w.component().await, identities);
        assert_eq!(
            execute(&w, "component", &identities.1, "switch.toggle", json!({})).await["status"],
            "succeeded"
        );
    }
}

#[tokio::test]
async fn artifact_permissions_ownership_and_backup_download_rights_are_independent() {
    let mut w = World::start(false).await;
    let owner = w.grant("author", &["read", "profiles.manage"], &[]).await;
    let other = w.grant("other", &["read", "profiles.manage"], &[]).await;
    let reader = w.grant("reader", &["read"], &[]).await;
    let backup = w.grant("backup", &["read", "backup.manage"], &[]).await;
    let bytes = b"not trusted merely because the upload succeeded";
    let response = post(&w, &owner, "profile", bytes).send().await.unwrap();
    assert_eq!(response.status(), 201);
    let metadata: Value = response.json().await.unwrap();
    let id = metadata["artifact_id"].as_str().unwrap();
    assert_eq!(download(&w, &owner, id).await.status(), 200);
    assert_eq!(download(&w, &other, id).await.status(), 404);
    assert_eq!(download(&w, &reader, id).await.status(), 403);
    assert_eq!(download(&w, &w.token, id).await.status(), 200);
    assert_eq!(
        post(&w, &reader, "profile", bytes)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(
        post(&w, &owner, "ota", bytes)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    let response = post(&w, &backup, "backup_import", bytes)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 201);
    let imported: Value = response.json().await.unwrap();
    assert_eq!(imported["download_allowed"], false);
    assert_eq!(
        download(&w, &backup, imported["artifact_id"].as_str().unwrap())
            .await
            .status(),
        403
    );
    assert_eq!(
        download(&w, &w.token, imported["artifact_id"].as_str().unwrap())
            .await
            .status(),
        403
    );
    assert_eq!(
        post(&w, &w.token, "backup_export", bytes)
            .send()
            .await
            .unwrap()
            .status(),
        422
    );
    assert_eq!(
        post(&w, "invalid", "profile", bytes)
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
}

#[tokio::test]
async fn artifact_invalid_lengths_hashes_headers_and_corruption_fail_closed() {
    let w = World::start(false).await;
    let bytes = vec![17; 1024];
    for (kind, header, value, status, code) in [
        (
            "ota",
            "x-zeesm-artifact-length",
            "33554433",
            413,
            "artifact_too_large",
        ),
        (
            "profile",
            "x-zeesm-artifact-sha256",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            422,
            "artifact_integrity",
        ),
        (
            "profile",
            "x-zeesm-artifact-length",
            "1023",
            400,
            "invalid_request",
        ),
        (
            "profile",
            "content-encoding",
            "gzip",
            400,
            "invalid_request",
        ),
        (
            "profile",
            "x-zeesm-artifact-sha256",
            "../not-a-path",
            400,
            "invalid_request",
        ),
    ] {
        let mut request = post(&w, &w.token, kind, &bytes).build().unwrap();
        request.headers_mut().insert(header, value.parse().unwrap());
        let response = w.client.execute(request).await.unwrap();
        assert_eq!(response.status(), status);
        let error: Value = response.json().await.unwrap();
        assert_eq!(error["code"], code, "{error}");
    }
    let response = post(&w, &w.token, "profile", &bytes)
        .header("x-zeesm-artifact-length", bytes.len())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 400);
    settled(&w, 0).await;
    let metadata = upload(&w, "profile", &bytes).await;
    let id = metadata["artifact_id"].as_str().unwrap();
    let path = w.dir.path().join(format!("data/artifacts/{id}.blob"));
    let mut changed = bytes.clone();
    changed[0] ^= 1;
    std::fs::write(&path, changed).unwrap();
    let result = w
        .client
        .get(format!("{}/api/v1/artifacts/{id}", w.url))
        .bearer_auth(&w.token)
        .send()
        .await;
    if let Ok(response) = result {
        assert!(response.bytes().await.is_err());
    }
    std::fs::write(&path, b"truncated").unwrap();
    assert_eq!(download(&w, &w.token, id).await.status(), 503);
    std::fs::write(&path, &bytes).unwrap();
    assert_eq!(
        download(&w, &w.token, id)
            .await
            .bytes()
            .await
            .unwrap()
            .as_ref(),
        bytes
    );
    let (_, component) = w.component().await;
    assert_eq!(
        execute(&w, "component", &component, "switch.toggle", json!({})).await["status"],
        "succeeded"
    );
}

#[tokio::test]
async fn artifact_transfer_slots_bound_slow_clients_and_recover_after_disconnect() {
    let limit = 4;
    let w = World::start(false).await;
    let mut streams = vec![];
    for _ in 0..limit {
        streams.push(partial(&w, &w.token, 4096).await);
    }
    settled(&w, limit).await;
    assert_eq!(
        post(&w, &w.token, "profile", b"valid")
            .send()
            .await
            .unwrap()
            .status(),
        429
    );
    let (_, component) = w.component().await;
    assert_eq!(
        execute(&w, "component", &component, "switch.toggle", json!({})).await["status"],
        "succeeded"
    );
    drop(streams);
    settled(&w, 0).await;
    upload(&w, "profile", b"recovered").await;
}

#[tokio::test]
async fn artifact_revocation_interrupts_an_already_admitted_upload() {
    let mut w = World::start(false).await;
    let token = w.grant("uploader", &["read", "profiles.manage"], &[]).await;
    let mut stream = partial(&w, &token, 4096).await;
    settled(&w, 1).await;
    let response=w.client.post(format!("{}/api/v1/credentials/uploader/revoke",w.url)).bearer_auth(&w.token)
        .json(&json!({"request_id":Uuid::new_v4(),"admit_before":(Utc::now()+Duration::seconds(30)).to_rfc3339()})).send().await.unwrap();
    assert_eq!(response.status(), 202);
    stream.write_all(b"another chunk").await.unwrap();
    let mut response = vec![];
    tokio::time::timeout(Wait::from_secs(5), stream.read_to_end(&mut response))
        .await
        .unwrap()
        .unwrap();
    assert!(String::from_utf8_lossy(&response).starts_with("HTTP/1.1 401"));
    settled(&w, 0).await;
    upload(&w, "profile", b"administrator remains usable").await;
}

#[tokio::test]
async fn artifact_crash_recovery_discards_partial_bytes_and_preserves_completed_files() {
    let mut w = World::start(false).await;
    let identities = w.component().await;
    let done = upload(&w, "profile", b"durable artifact").await;
    let stream = partial(&w, &w.token, 4096).await;
    settled(&w, 2).await;
    let unfinished: String = database(&w)
        .query_row("SELECT id FROM artifacts WHERE ready=0", [], |r| r.get(0))
        .unwrap();
    w.daemon.take();
    drop(stream);
    w.restart().await;
    settled(&w, 1).await;
    assert!(
        !w.dir
            .path()
            .join(format!("data/artifacts/{unfinished}.blob"))
            .exists()
    );
    assert_eq!(
        download(&w, &w.token, done["artifact_id"].as_str().unwrap())
            .await
            .bytes()
            .await
            .unwrap()
            .as_ref(),
        b"durable artifact"
    );
    assert_eq!(w.component().await, identities);
}

#[tokio::test]
async fn artifact_expiry_reclaims_the_count_quota_without_evicting_valid_content() {
    let w = World::start(false).await;
    let mut first = String::new();
    for i in 0..256 {
        let metadata = upload(&w, "profile", b"bounded cache").await;
        if i == 0 {
            first = metadata["artifact_id"].as_str().unwrap().into();
        }
        tokio::time::sleep(Wait::from_millis(60)).await;
    }
    assert_eq!(
        post(&w, &w.token, "profile", b"one too many")
            .send()
            .await
            .unwrap()
            .status(),
        429
    );
    assert_eq!(count(&w), 256);
    let now = Utc::now().timestamp();
    database(&w)
        .execute(
            "UPDATE artifacts SET created_at=?1,expires_at=?2 WHERE id=?3",
            rusqlite::params![now - 100, now - 1, first],
        )
        .unwrap();
    assert_eq!(download(&w, &w.token, &first).await.status(), 410);
    upload(&w, "profile", b"space reclaimed").await;
    assert_eq!(count(&w), 256);
    assert!(
        !w.dir
            .path()
            .join(format!("data/artifacts/{first}.blob"))
            .exists()
    );
    assert_eq!(download(&w, &w.token, &first).await.status(), 404);
}

#[tokio::test]
async fn artifact_schema_two_migration_preserves_inventory_and_adds_durable_staging() {
    let mut w = World::start(false).await;
    let identities = w.component().await;
    w.daemon.take();
    database(&w)
        .execute_batch(
            "DROP TABLE artifacts; PRAGMA user_version=2; PRAGMA wal_checkpoint(TRUNCATE)",
        )
        .unwrap();
    w.restart().await;
    assert_eq!(w.component().await, identities);
    assert_eq!(
        database(&w)
            .pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
            .unwrap(),
        16
    );
    upload(&w, "ota", b"staged bytes require separate image validation").await;
    w.restart().await;
    settled(&w, 1).await;
}

async fn chunked(w: &World, bytes: &[u8], declared: usize) -> String {
    let address = w.url.trim_start_matches("http://");
    let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
    stream.write_all(format!("POST /api/v1/artifacts HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {}\r\nContent-Type: application/octet-stream\r\nX-Zeesm-Artifact-Kind: profile\r\nX-Zeesm-Artifact-Length: {declared}\r\nX-Zeesm-Artifact-Sha256: {}\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",w.token,sha(bytes)).as_bytes()).await.unwrap();
    for chunk in bytes.chunks(65536) {
        stream
            .write_all(format!("{:x}\r\n", chunk.len()).as_bytes())
            .await
            .unwrap();
        stream.write_all(chunk).await.unwrap();
        stream.write_all(b"\r\n").await.unwrap();
    }
    stream.write_all(b"0\r\n\r\n").await.unwrap();
    let mut response = vec![];
    tokio::time::timeout(Wait::from_secs(5), stream.read_to_end(&mut response))
        .await
        .unwrap()
        .unwrap();
    String::from_utf8(response).unwrap()
}

#[tokio::test]
async fn artifact_chunked_streams_enforce_actual_length_without_the_json_body_limit() {
    let w = World::start(false).await;
    let bytes = vec![37; 1024 * 1024 + 1];
    let response = chunked(&w, &bytes, bytes.len()).await;
    assert!(response.starts_with("HTTP/1.1 201"), "{response}");
    let metadata: Value = serde_json::from_str(response.split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(
        download(&w, &w.token, metadata["artifact_id"].as_str().unwrap())
            .await
            .bytes()
            .await
            .unwrap()
            .as_ref(),
        bytes
    );
    let response = chunked(&w, b"xx", 1).await;
    assert!(response.starts_with("HTTP/1.1 413"), "{response}");
    assert!(response.contains("artifact_too_large"));
    let response = chunked(&w, b"xx", 3).await;
    assert!(response.starts_with("HTTP/1.1 422"), "{response}");
    assert!(response.contains("artifact_integrity"));
    settled(&w, 1).await;
}

#[tokio::test]
async fn artifact_persisted_byte_quota_includes_ready_files_and_recovers_after_expiry() {
    let mut w = World::start(false).await;
    let metadata = upload(&w, "profile", b"quota seed").await;
    w.daemon.take();
    let directory = w.dir.path().join("data/artifacts");
    let id = metadata["artifact_id"].as_str().unwrap();
    std::fs::remove_file(directory.join(format!("{id}.blob"))).unwrap();
    let conn = database(&w);
    conn.execute("DELETE FROM artifacts", []).unwrap();
    // Sparse files exercise the persisted quota without writing 512 MiB of test data.
    let now = Utc::now().timestamp();
    let mut first = String::new();
    for i in 0..16 {
        let id = Uuid::new_v4().to_string();
        if i == 0 {
            first = id.clone();
        }
        std::fs::File::create(directory.join(format!("{id}.blob")))
            .unwrap()
            .set_len(32 * 1024 * 1024)
            .unwrap();
        conn.execute(
            "INSERT INTO artifacts VALUES (?1,'ota','admin',33554432,?2,?3,?4,1)",
            rusqlite::params![id, "0".repeat(64), now, now + 86400],
        )
        .unwrap();
    }
    drop(conn);
    w.restart().await;
    let response = post(&w, &w.token, "profile", b"x").send().await.unwrap();
    assert_eq!(response.status(), 429);
    assert_eq!(count(&w), 16);
    database(&w)
        .execute(
            "UPDATE artifacts SET created_at=?1,expires_at=?2 WHERE id=?3",
            rusqlite::params![now - 100, now - 1, first],
        )
        .unwrap();
    upload(&w, "profile", b"space returned").await;
    assert_eq!(count(&w), 16);
    assert!(!directory.join(format!("{first}.blob")).exists());
    let (_, component) = w.component().await;
    assert_eq!(
        execute(&w, "component", &component, "switch.toggle", json!({})).await["status"],
        "succeeded"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn artifact_links_cannot_read_or_replace_files_outside_the_artifact_directory() {
    use std::os::unix::fs::symlink;
    let w = World::start(false).await;
    let bytes = b"same sized fixture";
    let metadata = upload(&w, "profile", bytes).await;
    let id = metadata["artifact_id"].as_str().unwrap();
    let directory = w.dir.path().join("data/artifacts");
    let path = directory.join(format!("{id}.blob"));
    let outside = w.dir.path().join("unrelated-fixture");
    std::fs::write(&outside, bytes).unwrap();
    std::fs::remove_file(&path).unwrap();
    symlink(&outside, &path).unwrap();
    assert_eq!(download(&w, &w.token, id).await.status(), 503);
    let now = Utc::now().timestamp();
    database(&w)
        .execute(
            "UPDATE artifacts SET created_at=?1,expires_at=?2 WHERE id=?3",
            rusqlite::params![now - 100, now - 1, id],
        )
        .unwrap();
    upload(&w, "profile", b"cleanup unlinks only the link").await;
    assert_eq!(std::fs::read(&outside).unwrap(), bytes);
    assert!(!path.exists());
    let moved = w.dir.path().join("held-artifacts");
    std::fs::rename(&directory, &moved).unwrap();
    symlink(&moved, &directory).unwrap();
    let response = post(&w, &w.token, "profile", b"must not be stored")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 503);
    assert_eq!(std::fs::read_dir(&moved).unwrap().count(), 1);
    assert_eq!(std::fs::read(&outside).unwrap(), bytes);
    std::fs::remove_file(&directory).unwrap();
    std::fs::rename(&moved, &directory).unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn artifact_revocation_interrupts_an_active_download_and_releases_its_slot() {
    use std::os::fd::AsRawFd;
    let mut w = World::start(false).await;
    let token = w
        .grant("downloader", &["read", "profiles.manage"], &[])
        .await;
    let bytes = vec![63; 8 * 1024 * 1024];
    let response = post(&w, &token, "profile", &bytes).send().await.unwrap();
    assert_eq!(response.status(), 201);
    let metadata: Value = response.json().await.unwrap();
    let id = metadata["artifact_id"].as_str().unwrap();
    let address = w.url.trim_start_matches("http://");
    let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
    // The client stops reading after the headers until the credential is revoked; the
    // artifact (8 MiB) is larger than what both sockets can buffer (Linux caps an
    // autotuned send buffer at 4 MiB), so the transfer is still running when the revocation
    // lands, whatever the speed. Afterwards the client reads on: a fixed receive buffer large
    // enough to keep the transfer moving keeps the server's write-stall limit from ending it,
    // so only the revocation does. A server that ignored the revocation would deliver every
    // byte.
    let size: libc::c_int = 64 * 1024;
    assert_eq!(
        unsafe {
            libc::setsockopt(
                stream.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_RCVBUF,
                (&size as *const libc::c_int).cast(),
                std::mem::size_of_val(&size) as libc::socklen_t,
            )
        },
        0
    );
    stream.write_all(format!("GET /api/v1/artifacts/{id} HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
    let mut headers = vec![];
    while !headers.ends_with(b"\r\n\r\n") {
        headers.push(
            tokio::time::timeout(Wait::from_secs(5), stream.read_u8())
                .await
                .unwrap()
                .unwrap(),
        );
        assert!(headers.len() < 8192);
    }
    assert!(headers.starts_with(b"HTTP/1.1 200"));
    let response=w.client.post(format!("{}/api/v1/credentials/downloader/revoke",w.url)).bearer_auth(&w.token).json(&json!({"request_id":Uuid::new_v4(),"admit_before":(Utc::now()+Duration::seconds(30)).to_rfc3339()})).send().await.unwrap();
    assert_eq!(response.status(), 202);
    let mut body = vec![];
    let result = tokio::time::timeout(Wait::from_secs(10), stream.read_to_end(&mut body))
        .await
        .unwrap();
    if let Err(error) = result {
        assert_eq!(error.kind(), std::io::ErrorKind::ConnectionReset);
    }
    assert!(
        body.len() < bytes.len(),
        "revoked download delivered the complete artifact"
    );
    assert_eq!(
        download(&w, &w.token, id)
            .await
            .bytes()
            .await
            .unwrap()
            .as_ref(),
        bytes
    );
    upload(&w, "profile", b"slot remains available").await;
}
