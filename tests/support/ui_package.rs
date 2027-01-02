use super::*;
use rusqlite::Connection;

pub(super) fn package(w: &World) -> PathBuf {
    let source = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ui-package");
    let directory = w.dir.path().join("ui");
    std::fs::create_dir_all(directory.join("assets")).unwrap();
    let manifest: Value =
        serde_json::from_slice(&std::fs::read(source.join("zeesm-ui.json")).unwrap()).unwrap();
    for file in manifest["files"].as_array().unwrap() {
        let path = file["path"].as_str().unwrap();
        std::fs::copy(source.join(path), directory.join(path)).unwrap();
    }
    std::fs::copy(
        source.join("zeesm-ui.json"),
        directory.join("zeesm-ui.json"),
    )
    .unwrap();
    directory
}
async fn reject(w: &World, database: &[u8], radio: &tokio::net::TcpListener) {
    let output = tokio::time::timeout(
        Wait::from_secs(3),
        tokio::process::Command::new(env!("CARGO_BIN_EXE_zeesm"))
            .args(["serve", "--config"])
            .arg(&w.config)
            .kill_on_drop(true)
            .output(),
    )
    .await
    .expect("package validation blocked")
    .unwrap();
    assert!(!output.status.success(), "invalid package started");
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(!error.contains("UNTRUSTED_MARKER"), "{error}");
    assert!(!error.contains("API ready"), "{error}");
    assert_eq!(
        std::fs::read(w.dir.path().join("data/zeesm.sqlite")).unwrap(),
        database,
        "invalid UI changed storage"
    );
    assert!(
        tokio::time::timeout(Wait::from_millis(20), radio.accept())
            .await
            .is_err(),
        "invalid UI contacted radio"
    );
}
#[tokio::test]
async fn ui_package_rejects_incompatible_malformed_or_corrupt_assets_before_activation() {
    let mut w = World::start(false).await;
    let original = std::fs::read(&w.config).unwrap();
    let directory = package(&w);
    let manifest_path = directory.join("zeesm-ui.json");
    let manifest_bytes = std::fs::read(&manifest_path).unwrap();
    let manifest: Value = serde_json::from_slice(&manifest_bytes).unwrap();
    w.daemon.take();
    Connection::open(w.dir.path().join("data/zeesm.sqlite"))
        .unwrap()
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
        .unwrap();
    let database = std::fs::read(w.dir.path().join("data/zeesm.sqlite")).unwrap();
    let radio = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut config: zeesm::config::Config =
        toml::from_str(std::str::from_utf8(&original).unwrap()).unwrap();
    config.ui.enabled = true;
    config.ui.assets_dir = directory.clone();
    config.networks[0].transport = format!("tcp:{}", radio.local_addr().unwrap());
    std::fs::write(&w.config, toml::to_string(&config).unwrap()).unwrap();
    let mut candidates = vec![];
    for (field, value) in [
        ("api_major", json!(2)),
        ("schema_version", json!(2)),
        ("entry", json!("../UNTRUSTED_MARKER")),
        ("package_version", json!("")),
    ] {
        let mut candidate = manifest.clone();
        candidate[field] = value;
        candidates.push(candidate);
    }
    for path in [
        "../UNTRUSTED_MARKER",
        "/index.html",
        "assets/../UNTRUSTED_MARKER",
        "assets\\UNTRUSTED_MARKER",
        "assets/%2e%2e/UNTRUSTED_MARKER",
        "assets/.hidden-12345678.js",
        "assets/plain.js",
    ] {
        let mut candidate = manifest.clone();
        candidate["files"][0]["path"] = json!(path);
        candidates.push(candidate);
    }
    for (field, value) in [
        ("size", json!(0)),
        ("size", json!(4 * 1024 * 1024 + 1)),
        ("sha256", json!("A".repeat(64))),
    ] {
        let mut candidate = manifest.clone();
        candidate["files"][0][field] = value;
        candidates.push(candidate);
    }
    let mut duplicate = manifest.clone();
    duplicate["files"]
        .as_array_mut()
        .unwrap()
        .push(manifest["files"][0].clone());
    candidates.push(duplicate);
    let mut missing_variant = manifest.clone();
    missing_variant["files"].as_array_mut().unwrap().remove(1);
    candidates.push(missing_variant);
    let mut missing_entry = manifest.clone();
    missing_entry["files"].as_array_mut().unwrap().remove(0);
    candidates.push(missing_entry);
    let mut too_many = manifest.clone();
    too_many["files"] = json!(vec![manifest["files"][0].clone(); 257]);
    candidates.push(too_many);
    let mut unknown = manifest.clone();
    unknown["UNTRUSTED_MARKER"] = json!("UNTRUSTED_MARKER");
    candidates.push(unknown);
    let mut oversized_package = manifest.clone();
    for i in 0..5 {
        oversized_package["files"].as_array_mut().unwrap().push(json!({
            "path":format!("assets/image{i}-12345678.png"),"size":4*1024*1024,"sha256":"0".repeat(64)
        }));
    }
    candidates.push(oversized_package);
    for candidate in candidates {
        std::fs::write(&manifest_path, serde_json::to_vec(&candidate).unwrap()).unwrap();
        reject(&w, &database, &radio).await;
    }
    for bytes in [b"UNTRUSTED_MARKER".to_vec(), vec![b' '; 65537]] {
        std::fs::write(&manifest_path, bytes).unwrap();
        reject(&w, &database, &radio).await;
    }
    std::fs::write(&manifest_path, &manifest_bytes).unwrap();
    for name in [
        "index.html",
        "assets/app-12345678.js",
        "assets/app-12345678.js.br",
        "assets/app-12345678.js.gz",
    ] {
        let path = directory.join(name);
        let original = std::fs::read(&path).unwrap();
        let mut corrupt = original.clone();
        corrupt[0] ^= 1;
        std::fs::write(&path, corrupt).unwrap();
        reject(&w, &database, &radio).await;
        std::fs::remove_file(&path).unwrap();
        reject(&w, &database, &radio).await;
        std::fs::write(&path, original).unwrap();
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let path = directory.join("assets/app-12345678.js");
        let original = std::fs::read(&path).unwrap();
        let outside = w.dir.path().join("outside.js");
        std::fs::write(&outside, &original).unwrap();
        std::fs::remove_file(&path).unwrap();
        symlink(&outside, &path).unwrap();
        reject(&w, &database, &radio).await;
        std::fs::remove_file(&path).unwrap();
        use std::os::unix::ffi::OsStrExt;
        let fifo = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        reject(&w, &database, &radio).await;
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, original).unwrap();
    }
    // Restore a valid package and actual coordinator; activation and control recover.
    let mut config: zeesm::config::Config =
        toml::from_str(std::str::from_utf8(&original).unwrap()).unwrap();
    config.ui.enabled = true;
    config.ui.assets_dir = directory;
    std::fs::write(&w.config, toml::to_string(&config).unwrap()).unwrap();
    w.restart().await;
    let (_, component) = w.component().await;
    assert_eq!(
        execute(
            &w,
            "component",
            &component,
            "switch.set",
            json!({"on":true})
        )
        .await["status"],
        "succeeded"
    );
}
#[tokio::test]
async fn ui_package_serves_only_verified_files_with_precompressed_variants_and_cache_policy() {
    let mut w = World::start(false).await;
    let directory = package(&w);
    std::fs::write(directory.join("private.txt"), "UNTRUSTED_MARKER").unwrap();
    let mut config: zeesm::config::Config =
        toml::from_str(&std::fs::read_to_string(&w.config).unwrap()).unwrap();
    config.ui.enabled = true;
    config.ui.assets_dir = directory.clone();
    std::fs::write(&w.config, toml::to_string(&config).unwrap()).unwrap();
    w.restart().await;
    for path in ["/", "/index.html", "/assets/app-12345678.js"] {
        for (encoding, suffix) in [("identity", ""), ("gzip", ".gz"), ("br", ".br")] {
            let response = w
                .client
                .get(format!("{}{path}", w.url))
                .header("accept-encoding", encoding)
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), 200);
            assert_eq!(response.headers()["x-content-type-options"], "nosniff");
            let source = if path == "/" {
                "index.html"
            } else {
                &path[1..]
            };
            assert_eq!(
                response.headers()["cache-control"],
                if source == "index.html" {
                    "no-cache"
                } else {
                    "public, max-age=31536000, immutable"
                }
            );
            if !suffix.is_empty() {
                assert_eq!(response.headers()["content-encoding"], encoding);
            }
            assert_eq!(
                response.bytes().await.unwrap().as_ref(),
                std::fs::read(directory.join(format!("{source}{suffix}"))).unwrap()
            );
        }
    }
    for path in [
        "/private.txt",
        "/zeesm-ui.json",
        "/assets/missing.js",
        "/assets/app-12345678.js.gz",
        "/assets/app-12345678.js/",
        "/%69ndex.html",
    ] {
        let response = w
            .client
            .get(format!("{}{path}", w.url))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 404, "{path}");
        assert!(!response.text().await.unwrap().contains("UNTRUSTED_MARKER"));
    }
    assert_eq!(
        w.client
            .head(format!("{}/assets/app-12345678.js", w.url))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    let denied = w
        .client
        .post(format!("{}/assets/app-12345678.js", w.url))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), 405);
    assert_eq!(denied.headers()["cache-control"], "no-store");
    let (_, component) = w.component().await;
    assert_eq!(
        execute(
            &w,
            "component",
            &component,
            "switch.set",
            json!({"on":true})
        )
        .await["status"],
        "succeeded"
    );
    config.ui.enabled = false;
    std::fs::write(directory.join("zeesm-ui.json"), "invalid disabled package").unwrap();
    std::fs::write(&w.config, toml::to_string(&config).unwrap()).unwrap();
    w.restart().await;
    assert_eq!(w.client.get(&w.url).send().await.unwrap().status(), 404);
    assert_eq!(w.get("/api/v1/health").await["process"], "ready");
}
