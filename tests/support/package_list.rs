//! A package list on a local server, and what the catalog command makes of its packages.
use super::*;
use sha2::{Digest, Sha256, Sha512};
use std::{
    collections::BTreeMap,
    io::Write,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

const TARGET: &str = "profiles/fixture.tar.zst";
#[path = "catalog_install.rs"]
mod install_tests;
#[path = "catalog_retained.rs"]
mod retained_tests;
fn hash(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}
fn sha512(bytes: &[u8]) -> String {
    hex::encode(Sha512::digest(bytes))
}
/// A package's entry in the list.
fn listed(target: &str, bytes: &[u8]) -> Value {
    json!({"target":target,"length":bytes.len(),"sha512":sha512(bytes)})
}

/// The catalog target name the fixture publishes, for the MCP tests.
#[cfg(feature = "mcp")]
pub(super) const CATALOG_TARGET: &str = TARGET;
/// A catalog package on a fresh list the gateway is now configured with, for the MCP tests;
/// the list is served while the fixture lives.
#[cfg(feature = "mcp")]
pub(super) async fn listed_catalog(w: &World) -> (Fixture, Vec<u8>) {
    let f = Fixture::new().await;
    let bytes = install_tests::publish(&f);
    install_tests::setup(w, &f).await;
    (f, bytes)
}
pub(super) struct Fixture {
    _directory: TempDir,
    package: PathBuf,
    /// The list's address; its files lie beside it.
    list: String,
    files: Arc<Mutex<BTreeMap<String, Vec<u8>>>>,
    /// Requests for anything but the list.
    downloads: Arc<AtomicU64>,
    /// Milliseconds before the list is answered.
    delay: Arc<AtomicU64>,
    server: tokio::task::JoinHandle<()>,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}
impl Fixture {
    async fn new() -> Self {
        let directory = TempDir::new().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700))
                .unwrap();
        }
        let files = Arc::new(Mutex::new(BTreeMap::<String, Vec<u8>>::new()));
        let (downloads, delay) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
        let state = (files.clone(), downloads.clone(), delay.clone());
        let router = axum::Router::new().route(
            "/updates/{*path}",
            axum::routing::get(
                move |axum::extract::Path(path): axum::extract::Path<String>| {
                    let (files, downloads, delay) = state.clone();
                    async move {
                        if path == "packages.json" {
                            tokio::time::sleep(Wait::from_millis(delay.load(Ordering::Relaxed)))
                                .await;
                        } else {
                            downloads.fetch_add(1, Ordering::Relaxed);
                        }
                        match files.lock().unwrap().get(&path).cloned() {
                            Some(bytes) => (StatusCode::OK, bytes),
                            None => (StatusCode::NOT_FOUND, Vec::new()),
                        }
                    }
                },
            ),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let list = format!(
            "http://{}/updates/packages.json",
            listener.local_addr().unwrap()
        );
        let server = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        Self {
            package: directory.path().join("catalog.tar.zst"),
            _directory: directory,
            list,
            files,
            downloads,
            delay,
            server,
        }
    }
    fn state(&self, name: &str) -> PathBuf {
        self._directory.path().join(name)
    }
    fn delay(&self, milliseconds: u64) {
        self.delay.store(milliseconds, Ordering::Relaxed);
    }
    /// Serve `bytes` at `name` beside the list.
    fn serve(&self, name: &str, bytes: &[u8]) {
        self.files
            .lock()
            .unwrap()
            .insert(name.into(), bytes.to_vec());
    }
    fn publish_list(&self, packages: Value) {
        let list = json!({"kind":"zeesm-packages","format":1,"packages":packages});
        self.serve("packages.json", &serde_json::to_vec(&list).unwrap());
    }
    /// Publish one catalog package and keep a local copy of it.
    fn publish(&self, package: &[u8]) {
        std::fs::write(&self.package, package).unwrap();
        self.publish_list(json!([listed(TARGET, package)]));
    }
    async fn unpack(&self, output: &Path) -> std::process::Output {
        let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_zeesm"));
        command
            .args(["catalog-verify", "--list-url", &self.list, "--target"])
            .args([TARGET, "--package"])
            .arg(&self.package)
            .arg("--output")
            .arg(output)
            .kill_on_drop(true);
        tokio::time::timeout(Wait::from_secs(25), command.output())
            .await
            .unwrap()
            .unwrap()
    }
    /// The command refuses, says why and leaves nothing behind.
    async fn reject(&self, name: &str, reason: &str) {
        let output = self.unpack(&self.state(name)).await;
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            !output.status.success() && stderr.contains(reason),
            "{name}: {stderr}"
        );
        assert!(!self.state(name).exists(), "{name}");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn catalog_verify_unpacks_a_listed_package_into_a_new_private_directory() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let w = World::start(false).await;
    let epoch = w.get("/api/v1/info").await["epoch"].clone();
    let fixture = Fixture::new().await;
    let mut files = members(fixture._directory.path());
    files.push((
        "licenses/nested/notices/extra.txt".into(),
        b"Original fixture notice".to_vec(),
    ));
    let data = package(&manifest(&files), &files, "");
    fixture.publish(&data);
    let destination = fixture.state("unpacked");
    let output = fixture.unpack(&destination).await;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["directory"], destination.to_str().unwrap());
    assert_eq!(result["target"], TARGET);
    assert_eq!(result["length"], data.len());
    assert_eq!(result["sha512"], sha512(&data));
    assert_eq!(result["manifest"], manifest(&files));
    let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    for (path, bytes) in &files {
        assert_eq!(std::fs::read(destination.join(path)).unwrap(), *bytes);
        assert_eq!(mode(&destination.join(path)), 0o600);
    }
    for path in ["", "licenses", "licenses/nested", "licenses/nested/notices"] {
        assert_eq!(mode(&destination.join(path)), 0o700);
    }
    assert_eq!(
        zeesm::profiles::Catalog::load(&destination.join("catalog.cbor"))
            .unwrap()
            .summaries()
            .count(),
        zeesm::profiles::Catalog::builtin().len()
    );
    // Even an empty existing directory survives, rather than being replaced, and so does
    // what a link names.
    let existing = fixture.state("existing");
    std::fs::create_dir(&existing).unwrap();
    assert!(!fixture.unpack(&existing).await.status.success());
    assert_eq!(std::fs::read_dir(&existing).unwrap().count(), 0);
    std::fs::write(existing.join("keep"), b"preserved").unwrap();
    let link = fixture.state("link");
    symlink(&existing, &link).unwrap();
    assert!(!fixture.unpack(&link).await.status.success());
    assert!(std::fs::symlink_metadata(&link).unwrap().is_symlink());
    assert_eq!(std::fs::read(existing.join("keep")).unwrap(), b"preserved");
    still_controls(&w, &epoch).await;
}

#[tokio::test]
async fn catalog_verify_refuses_a_file_the_list_does_not_name_and_a_list_it_cannot_read() {
    let fixture = Fixture::new().await;
    fixture.reject("missing-list", "404").await;
    let files = members(fixture._directory.path());
    let data = package(&manifest(&files), &files, "");
    fixture.publish(&data);
    let mut changed = data.clone();
    let middle = changed.len() / 2;
    changed[middle] ^= 1;
    for (name, bytes) in [
        ("changed", changed),
        ("shorter", data[..data.len() - 1].to_vec()),
    ] {
        std::fs::write(&fixture.package, bytes).unwrap();
        fixture.reject(name, "does not match the length").await;
    }
    std::fs::write(&fixture.package, [&data[..], b"0"].concat()).unwrap();
    fixture.reject("longer", "is not the listed package").await;
    std::fs::write(&fixture.package, &data).unwrap();

    fixture.publish_list(json!([listed("profiles/other.tar.zst", &data)]));
    fixture.reject("unnamed", "does not name").await;
    fixture.publish_list(json!([listed(TARGET, &data), listed(TARGET, &data)]));
    fixture.reject("twice", "listed twice").await;
    fixture.serve("packages.json", b"{");
    fixture.reject("broken", "could not be read").await;
    fixture.serve("packages.json", &vec![b' '; 256 * 1024 + 1]);
    fixture.reject("oversize", "more than 262144 bytes").await;
    let nested = format!("{}0{}", "[".repeat(40), "]".repeat(40));
    fixture.serve("packages.json", nested.as_bytes());
    fixture.reject("nested", "nesting").await;
    // The command never asks the server for the package itself.
    assert_eq!(fixture.downloads.load(Ordering::Relaxed), 0);
}

fn members(directory: &Path) -> Vec<(String, Vec<u8>)> {
    let catalog = zeesm::profiles::Catalog::builtin();
    members_for_catalog(directory, &catalog)
}
fn members_for_catalog(
    directory: &Path,
    catalog: &zeesm::profiles::Catalog,
) -> Vec<(String, Vec<u8>)> {
    let path = directory.join("source.cbor");
    catalog.save(&path).unwrap();
    let origins: Vec<_> = catalog
        .summaries()
        .map(|(id, _, _)| json!({"profile_id":id,"source_ids":["original"]}))
        .collect();
    let provenance = json!({"schema_version":1,"sources":[{"id":"original","repository":"https://example.invalid/fixture","revision":"1".repeat(40),"paths":["profiles/fixture.toml"],"license":"Apache-2.0","license_file":"licenses/Apache-2.0.txt"}],"profiles":origins});
    vec![
        ("catalog.cbor".into(), std::fs::read(path).unwrap()),
        (
            "provenance.json".into(),
            serde_json::to_vec(&provenance).unwrap(),
        ),
        (
            "licenses/Apache-2.0.txt".into(),
            include_bytes!("../../licenses/home-assistant-Apache-2.0.txt").to_vec(),
        ),
    ]
}
fn manifest(members: &[(String, Vec<u8>)]) -> Value {
    json!({"schema_version":1,"kind":"zeesm-profile-catalog","package_version":"fixture-1","runtime_api":1,"catalog_format":2,
        "files":members.iter().map(|(name,bytes)|json!({"path":name,"length":bytes.len(),"sha256":hash(bytes)})).collect::<Vec<_>>()})
}
fn tar_bytes(manifest: &Value, members: &[(String, Vec<u8>)], fault: &str) -> Vec<u8> {
    let mut archive = tar::Builder::new(Vec::new());
    let mut entries = vec![(
        "manifest.json".to_string(),
        serde_json::to_vec(manifest).unwrap(),
    )];
    entries.extend_from_slice(members);
    if fault == "duplicate" {
        entries.push(members[0].clone());
    }
    if fault == "missing" {
        entries.pop();
    }
    if fault == "traversal" {
        entries.push(("../escape".into(), b"unsafe".to_vec()));
    }
    for (index, (name, bytes)) in entries.iter().enumerate() {
        let mut header = tar::Header::new_ustar();
        // Raw names deliberately bypass the writer's safe-path helper, exercising
        // the reader with archives produced by an independent hostile publisher.
        header.as_mut_bytes()[..name.len()].copy_from_slice(name.as_bytes());
        header.set_size(bytes.len() as u64);
        header.set_mode(0o777);
        header.set_entry_type(if fault == "link" && index == 1 {
            tar::EntryType::Symlink
        } else if fault == "pax" && index == 1 {
            tar::EntryType::XHeader
        } else {
            tar::EntryType::Regular
        });
        header.set_cksum();
        archive.append(&header, bytes.as_slice()).unwrap();
    }
    archive.into_inner().unwrap()
}
fn package(manifest: &Value, members: &[(String, Vec<u8>)], fault: &str) -> Vec<u8> {
    let mut tar = tar_bytes(manifest, members, fault);
    if fault == "trailing-tar" {
        tar.extend_from_slice(b"hidden");
    }
    let mut encoder = zstd::stream::write::Encoder::new(Vec::new(), 1).unwrap();
    encoder
        .window_log(if fault == "window" { 24 } else { 23 })
        .unwrap();
    encoder.write_all(&tar).unwrap();
    if matches!(fault, "window" | "decompression") {
        let blocks = if fault == "window" { 1200 } else { 10241 };
        for _ in 0..blocks {
            encoder.write_all(&[0; 8192]).unwrap();
        }
    }
    let mut encoded = encoder.finish().unwrap();
    if fault == "second-frame" {
        encoded.extend_from_slice(&zstd::stream::encode_all(&b"hidden"[..], 1).unwrap());
    }
    encoded
}
async fn still_controls(w: &World, epoch: &Value) {
    assert_eq!(w.get("/api/v1/info").await["epoch"], *epoch);
    assert_eq!(
        execute(
            w,
            "component",
            &w.component().await.1,
            "switch.toggle",
            json!({})
        )
        .await["status"],
        "succeeded"
    );
}

#[tokio::test]
async fn catalog_verify_rejects_listed_hostile_archives_and_invalid_provenance() {
    let w = World::start(false).await;
    let epoch = w.get("/api/v1/info").await["epoch"].clone();
    let fixture = Fixture::new().await;
    let original = members(fixture._directory.path());
    fixture.publish(&package(&manifest(&original), &original, ""));
    assert!(
        fixture
            .unpack(&fixture.state("valid"))
            .await
            .status
            .success()
    );
    for fault in [
        "duplicate",
        "missing",
        "traversal",
        "link",
        "pax",
        "trailing-tar",
        "second-frame",
        "window",
        "decompression",
        "abi",
        "member-hash",
        "format",
        "provenance",
        "unknown-origin",
        "missing-license",
    ] {
        let mut files = original.clone();
        if fault == "format" {
            files[0].1[0] = b'x';
        }
        if matches!(fault, "provenance" | "unknown-origin" | "missing-license") {
            let mut value: Value = serde_json::from_slice(&files[1].1).unwrap();
            match fault {
                "provenance" => {
                    value["profiles"].as_array_mut().unwrap().pop();
                }
                "unknown-origin" => value["profiles"][0]["source_ids"] = json!(["absent"]),
                _ => value["sources"][0]["license_file"] = json!("licenses/absent.txt"),
            }
            files[1].1 = serde_json::to_vec(&value).unwrap();
        }
        let mut declared = manifest(&files);
        if fault == "abi" {
            declared["runtime_api"] = json!(2);
        }
        if fault == "member-hash" {
            declared["files"][0]["sha256"] = json!("0".repeat(64));
        }
        let data = package(&declared, &files, fault);
        fixture.publish(&data);
        fixture.reject(fault, "Error: ").await;
    }
    assert!(!fixture._directory.path().join("escape").exists());
    still_controls(&w, &epoch).await;
}

#[tokio::test]
#[ignore = "exports public synthetic benchmark inputs into an explicitly selected new directory"]
async fn package_list_export_resource_fixtures() {
    let destination = PathBuf::from(
        std::env::var_os("ZEESM_CATALOG_FIXTURE_DIR").expect("fixture destination required"),
    );
    std::fs::create_dir(&destination).expect("destination must be new");
    let fixture = Fixture::new().await;
    for kind in ["builtins", "1000-profiles", "decompression-limit"] {
        let mut catalog = zeesm::profiles::Catalog::builtin();
        if kind == "1000-profiles" {
            let template = catalog.profiles[0].clone();
            catalog = zeesm::profiles::Catalog::new(
                (0..1000)
                    .map(|i| {
                        let mut profile = template.clone();
                        profile.id = format!("fixture.device.{i:04}");
                        profile.matches[0].model = Some(format!("Fixture {i}"));
                        profile
                    })
                    .collect(),
            )
            .unwrap();
        }
        let files = members_for_catalog(fixture._directory.path(), &catalog);
        let data = package(
            &manifest(&files),
            &files,
            if kind == "decompression-limit" {
                "decompression"
            } else {
                ""
            },
        );
        fixture.publish(&data);
        let directory = destination.join(kind);
        std::fs::create_dir(&directory).unwrap();
        let list = fixture.files.lock().unwrap()["packages.json"].clone();
        std::fs::write(directory.join("packages.json"), list).unwrap();
        std::fs::write(directory.join("catalog.tar.zst"), data).unwrap();
    }
}
