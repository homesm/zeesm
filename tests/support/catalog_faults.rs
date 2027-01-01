//! The catalog fault matrix: the daemon is killed at each step of a first activation and
//! of an installation. A restart leaves either the previous selection with a failed
//! outcome or the new one with its success, never a mixture, and a new request completes.
use super::*;
use crate::configuration_catalog_tests::activation_fault_tests::{arm, crashed, recover};

/// Only the saved original catalog remains in the rollback slot's directory.
fn baseline_files(w: &World) -> Vec<String> {
    match std::fs::read_dir(w.dir.path().join("data/catalogs/baseline")) {
        Ok(entries) => entries
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => vec![],
        Err(error) => panic!("{error}"),
    }
}

#[tokio::test]
async fn catalog_activation_recovers_one_consistent_selection_after_a_crash_at_every_step() {
    for point in [
        "catalog.baseline_reserved",
        "catalog.baseline_saved",
        "catalog.prepared",
        "catalog.committed",
    ] {
        let mut w = World::start(false).await;
        let f = Fixture::new().await;
        let bytes = scaled(&f, 2);
        setup(&w, &f).await;
        let old = temperature(&w).await;
        let id = install(&w, &bytes).await;
        arm(&mut w, point).await;
        let body = selection(&w, Some(&id)).await;
        let receipt = accepted(&w, &body).await;
        crashed(&mut w).await;
        recover(&mut w).await;
        let op = outcome(&w, receipt["operation_id"].as_str().unwrap()).await;
        let catalogs = w.get("/api/v1/catalogs").await;
        if point == "catalog.committed" {
            assert_eq!(op["status"], "succeeded", "{point}: {op}");
            assert_eq!(catalogs["revision"], "1", "{point}");
            assert_eq!(catalogs["active"]["source"]["generation_id"], id, "{point}");
            assert_eq!(
                temperature(&w).await,
                (old.0.clone(), old.1 * 2.0),
                "{point}"
            );
        } else {
            // Nothing was selected: the operation failed and the original catalog stays.
            assert_eq!(op["status"], "failed", "{point}: {op}");
            assert_eq!(op["error"]["code"], "catalog_selection_interrupted");
            assert_eq!(catalogs["revision"], "0", "{point}");
            assert!(catalogs["active"].is_null(), "{point}: {catalogs}");
            assert_eq!(temperature(&w).await, old, "{point}");
            // A new request completes the activation; an interrupted original-catalog copy
            // is replaced, not reused.
            let retried = finish(&w, &selection(&w, Some(&id)).await).await;
            assert_eq!(retried["status"], "succeeded", "{point}: {retried}");
            assert_eq!(
                temperature(&w).await,
                (old.0.clone(), old.1 * 2.0),
                "{point}"
            );
        }
        assert_eq!(baseline_files(&w), ["catalog.cbor"], "{point}");
        // The saved original remains the rollback point.
        let restored = finish(&w, &selection(&w, None).await).await;
        assert_eq!(restored["status"], "succeeded", "{point}: {restored}");
        assert_eq!(temperature(&w).await, old, "{point}");
    }
}

#[tokio::test]
async fn catalog_rollback_crash_before_commit_keeps_the_selected_generation() {
    let mut w = World::start(false).await;
    let f = Fixture::new().await;
    let bytes = scaled(&f, 2);
    setup(&w, &f).await;
    let old = temperature(&w).await;
    let id = install(&w, &bytes).await;
    assert_eq!(
        finish(&w, &selection(&w, Some(&id)).await).await["status"],
        "succeeded"
    );
    arm(&mut w, "catalog.prepared").await;
    let receipt = accepted(&w, &selection(&w, None).await).await;
    crashed(&mut w).await;
    recover(&mut w).await;
    let op = outcome(&w, receipt["operation_id"].as_str().unwrap()).await;
    assert_eq!(op["status"], "failed", "{op}");
    assert_eq!(op["error"]["code"], "catalog_selection_interrupted");
    assert_eq!(w.get("/api/v1/catalogs").await["revision"], "1");
    assert_eq!(temperature(&w).await, (old.0.clone(), old.1 * 2.0));
    arm(&mut w, "catalog.committed").await;
    let receipt = accepted(&w, &selection(&w, None).await).await;
    crashed(&mut w).await;
    recover(&mut w).await;
    let op = outcome(&w, receipt["operation_id"].as_str().unwrap()).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    assert_eq!(w.get("/api/v1/catalogs").await["revision"], "2");
    assert_eq!(temperature(&w).await, old);
}

#[tokio::test]
async fn catalog_installation_crash_after_publication_reclaims_the_generation() {
    let mut w = World::start(false).await;
    let f = Fixture::new().await;
    let bytes = scaled(&f, 2);
    setup(&w, &f).await;
    let artifact = upload(&w, &w.token, &bytes).await;
    arm(&mut w, "catalog.install.published").await;
    let receipt = accepted(&w, &install_request(&w, &artifact).await).await;
    crashed(&mut w).await;
    recover(&mut w).await;
    let op = outcome(&w, receipt["operation_id"].as_str().unwrap()).await;
    // Installation keeps the documented uncertain outcome and is never retried silently.
    assert_eq!(op["status"], "unknown", "{op}");
    let catalogs = w.get("/api/v1/catalogs").await;
    assert_eq!(catalogs["items"], json!([]), "{catalogs}");
    let generations = w.dir.path().join("data/catalogs/generations");
    let published = std::fs::read_dir(&generations)
        .map(|entries| entries.count())
        .unwrap_or(0);
    assert_eq!(published, 0, "the published files were reclaimed");
    let id = install(&w, &bytes).await;
    assert_eq!(
        w.get("/api/v1/catalogs").await["items"][0]["generation_id"],
        id
    );
}
