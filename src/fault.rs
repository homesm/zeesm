//! Deterministic fault points for the activation fault matrix, compiled into debug builds
//! only. A test names one point in `ZEESM_TEST_FAULT`; the process then aborts there, as a
//! crash or power loss ends it: no destructor runs and nothing that is not yet durable
//! survives. Release builds contain no lookup and no abort.
//!
//! Configuration activation: `configuration.committed` (the new document, revision, running
//! operation and activation intent are committed; the source file is unchanged),
//! `configuration.source_replaced` (the source file holds the new document),
//! `configuration.restarting` (the previous runtime stopped for a restart activation),
//! `configuration.started` (the new runtime started; the operation is not yet finished) and
//! `configuration.finished` (the outcome and intent removal are committed; the running
//! process has not applied them). `configuration.start` makes the first start after a
//! restart activation fail once instead of aborting, which exercises automatic rollback.
//!
//! Catalog selection: `catalog.baseline_reserved` (the original catalog's rollback record is
//! reserved; its copy is not written), `catalog.baseline_saved` (the copy is saved),
//! `catalog.prepared` (device plans are prepared; nothing selected) and `catalog.committed`
//! (the selection transaction is committed; the running process has not switched).
//! `catalog.prepared_late` makes the first selection wait there for two seconds instead, so
//! a test can let its deadline pass or revoke its principal before it is committed.
//! Catalog installation: `catalog.install.published` (the generation's files are published;
//! its record and outcome are not committed).
//!
//! Storage migration: `storage.copying` (the first file is copied; the copy is unfinished),
//! `storage.copied` (the copy is complete and verified; the previous directory is not yet
//! retired and the configuration still names it) and `storage.switched` (the configuration
//! names the new directory; the operation is not yet finished). `storage.copy` makes one
//! copy fail after its first file instead of aborting.
//!
//! Updates: `update.saved` (the new version is unpacked and the data saved; the record still
//! names the version that runs), `update.installed` (the record names the new version, which has
//! not started) and `update.returned` (`release rollback` put the saved data back; the record
//! still names the newer version).
//!
//! MQTT connector: `mqtt.reply_connection_lost` makes the first final reply of a management
//! request wait until the broker connection is lost (at most a minute), so a test can cut the
//! connection exactly as the reply is published.

/// Abort the process when the test fault names this point.
#[cfg(debug_assertions)]
pub fn point(name: &str) {
    if std::env::var("ZEESM_TEST_FAULT").is_ok_and(|fault| fault == name) {
        eprintln!("fault injection: aborting at {name}");
        std::process::abort();
    }
}
#[cfg(not(debug_assertions))]
#[inline(always)]
pub fn point(_: &str) {}

/// True once per process when the test fault names this point: the caller fails there.
#[cfg(debug_assertions)]
pub fn fails_once(name: &str) -> bool {
    use std::sync::atomic::{AtomicBool, Ordering};
    static FAILED: AtomicBool = AtomicBool::new(false);
    std::env::var("ZEESM_TEST_FAULT").is_ok_and(|fault| fault == name)
        && !FAILED.swap(true, Ordering::SeqCst)
}
#[cfg(not(debug_assertions))]
#[inline(always)]
pub fn fails_once(_: &str) -> bool {
    false
}
