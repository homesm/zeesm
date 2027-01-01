//! An installed catalog is checked member by member against its manifest.
use super::*;

async fn retained(
    f: &Fixture,
) -> (
    PathBuf,
    zeesm::catalog_package::Manifest,
    Vec<(String, Vec<u8>)>,
) {
    let files = members(f._directory.path());
    let manifest = manifest(&files);
    let bytes = package(&manifest, &files, "");
    f.publish(&bytes);
    let path = f.state("generation");
    let result = f.unpack(&path).await;
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    (path, serde_json::from_value(manifest).unwrap(), files)
}
fn put(path: &Path, bytes: &[u8]) {
    std::fs::write(path, bytes).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
}

#[tokio::test]
async fn catalog_retained_validation_preserves_the_verified_lazy_file_generation() {
    let w = World::start(false).await;
    let epoch = w.get("/api/v1/info").await["epoch"].clone();
    let f = Fixture::new().await;
    let (path, manifest, _) = retained(&f).await;
    let loaded = zeesm::catalog_package::validate_retained(&path, &manifest).unwrap();
    assert!(loaded.profiles.is_empty());
    let original: Vec<_> = loaded
        .summaries()
        .map(|(id, version, _)| (id.to_owned(), version.to_owned()))
        .collect();
    assert_eq!(original.len(), zeesm::profiles::Catalog::builtin().len());
    let mut replacement = zeesm::profiles::Catalog::builtin();
    replacement.profiles[0].version = "9.0.0".into();
    replacement.save(&path.join("catalog.cbor")).unwrap();
    // Replacing a path after validation does not redirect the returned reader.
    assert_eq!(
        loaded
            .summaries()
            .map(|(id, version, _)| (id.to_owned(), version.to_owned()))
            .collect::<Vec<_>>(),
        original
    );
    let copy = f.state("original-reader.cbor");
    loaded.save(&copy).unwrap();
    let member = manifest
        .files
        .iter()
        .find(|m| m.path == "catalog.cbor")
        .unwrap();
    assert_eq!(hash(&std::fs::read(copy).unwrap()), member.sha256);
    assert!(zeesm::catalog_package::validate_retained(&path, &manifest).is_err());
    still_controls(&w, &epoch).await;
}

#[tokio::test]
async fn catalog_retained_validation_rejects_missing_changed_extra_and_invalid_provenance_members()
{
    let w = World::start(false).await;
    let epoch = w.get("/api/v1/info").await["epoch"].clone();
    let f = Fixture::new().await;
    let (path, manifest, files) = retained(&f).await;
    for (name, bytes) in &files {
        let member = path.join(name);
        let mut damaged = bytes.clone();
        damaged[0] ^= 1;
        put(&member, &damaged);
        assert!(
            zeesm::catalog_package::validate_retained(&path, &manifest).is_err(),
            "{name}"
        );
        std::fs::remove_file(&member).unwrap();
        assert!(
            zeesm::catalog_package::validate_retained(&path, &manifest).is_err(),
            "{name}"
        );
        put(&member, bytes);
    }
    let unexpected = path.join("undeclared");
    put(&unexpected, b"extra");
    assert!(zeesm::catalog_package::validate_retained(&path, &manifest).is_err());
    std::fs::remove_file(&unexpected).unwrap();
    std::fs::create_dir(&unexpected).unwrap();
    assert!(zeesm::catalog_package::validate_retained(&path, &manifest).is_err());
    std::fs::remove_dir(&unexpected).unwrap();
    // Even a manifest matching malformed provenance bytes cannot bypass the
    // complete profile/source coverage checks.
    let mut altered = manifest.clone();
    let provenance = b"{\"schema_version\":1,\"sources\":[],\"profiles\":[]}";
    put(&path.join("provenance.json"), provenance);
    let member = altered
        .files
        .iter_mut()
        .find(|m| m.path == "provenance.json")
        .unwrap();
    member.length = provenance.len() as u64;
    member.sha256 = hash(provenance);
    assert!(zeesm::catalog_package::validate_retained(&path, &altered).is_err());
    let original = files
        .iter()
        .find(|(name, _)| name == "provenance.json")
        .unwrap();
    put(&path.join(&original.0), &original.1);
    assert!(zeesm::catalog_package::validate_retained(&path, &manifest).is_ok());
    let missing = f.state("absent");
    assert!(zeesm::catalog_package::validate_retained(&missing, &manifest).is_err());
    assert!(!missing.exists());
    still_controls(&w, &epoch).await;
}

#[cfg(unix)]
#[tokio::test]
async fn catalog_retained_validation_rejects_links_special_files_and_shared_permissions() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let w = World::start(false).await;
    let epoch = w.get("/api/v1/info").await["epoch"].clone();
    let f = Fixture::new().await;
    let (path, manifest, files) = retained(&f).await;
    let (name, bytes) = &files[0];
    let member = path.join(name);
    let outside = f.state("outside");
    put(&outside, bytes);
    std::fs::remove_file(&member).unwrap();
    symlink(&outside, &member).unwrap();
    assert!(zeesm::catalog_package::validate_retained(&path, &manifest).is_err());
    std::fs::remove_file(&member).unwrap();
    std::fs::hard_link(&outside, &member).unwrap();
    assert!(zeesm::catalog_package::validate_retained(&path, &manifest).is_err());
    std::fs::remove_file(&member).unwrap();
    let fifo = std::ffi::CString::new(member.to_str().unwrap()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
    assert!(zeesm::catalog_package::validate_retained(&path, &manifest).is_err());
    std::fs::remove_file(&member).unwrap();
    put(&member, bytes);
    std::fs::set_permissions(&member, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(zeesm::catalog_package::validate_retained(&path, &manifest).is_err());
    std::fs::set_permissions(&member, std::fs::Permissions::from_mode(0o600)).unwrap();
    let licenses = path.join("licenses");
    let moved = f.state("moved-licenses");
    std::fs::rename(&licenses, &moved).unwrap();
    symlink(&moved, &licenses).unwrap();
    assert!(zeesm::catalog_package::validate_retained(&path, &manifest).is_err());
    std::fs::remove_file(&licenses).unwrap();
    std::fs::rename(&moved, &licenses).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(zeesm::catalog_package::validate_retained(&path, &manifest).is_err());
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(zeesm::catalog_package::validate_retained(&path, &manifest).is_ok());
    assert_eq!(std::fs::read(&outside).unwrap(), *bytes);
    still_controls(&w, &epoch).await;
}
