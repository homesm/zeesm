//! Durable replacement of the daemon's selected configuration source.
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::{
    io::Write,
    path::{Path, PathBuf},
};
struct Temporary(PathBuf, bool);
impl Drop for Temporary {
    fn drop(&mut self) {
        if self.1 {
            let _ = std::fs::remove_file(&self.0);
        }
    }
}
pub(crate) fn replace(path: &Path, document: &str) -> Result<()> {
    ensure!(
        document.len() <= crate::configuration::SOURCE_BYTES,
        "configuration exceeds byte limit"
    );
    let parent = path
        .parent()
        .context("configuration source has no parent")?;
    ensure!(
        std::fs::symlink_metadata(path)?.is_file(),
        "configuration source must be a regular file"
    );
    // One reserved temporary pathname per source bounds interrupted writes.
    // The data-directory lease serializes recovery and application.
    let name = hex::encode(Sha256::digest(
        path.to_str()
            .context("configuration source must be UTF-8")?
            .as_bytes(),
    ));
    let mut temporary = Temporary(
        parent.join(format!(".zeesm-configuration-{name}.tmp")),
        false,
    );
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    if let Ok(metadata) = std::fs::symlink_metadata(&temporary.0) {
        ensure!(
            metadata.is_file(),
            "configuration temporary path is not a regular file"
        );
    }
    let mut file = options.open(&temporary.0)?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file(),
        "configuration temporary path is not a regular file"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(
            metadata.nlink() == 1
                && metadata.mode() & 0o077 == 0
                && metadata.uid() == unsafe { libc::geteuid() },
            "configuration temporary file is not privately owned"
        );
    }
    temporary.1 = true;
    file.set_len(0)?;
    file.write_all(document.as_bytes())?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&temporary.0, path)?;
    temporary.1 = false;
    #[cfg(unix)]
    std::fs::File::open(parent)
        .and_then(|directory| directory.sync_all())
        .context(Replaced)?;
    Ok(())
}
/// Marks a replacement that failed after its rename: the source holds the new document. Any
/// other failure left the source as it was.
#[derive(Debug)]
pub(crate) struct Replaced;
impl std::fmt::Display for Replaced {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the configuration file holds the new document, but its folder could not be synchronized")
    }
}
/// The operation error for a configuration file that could not be written: a stable cause and
/// a plain message. File paths and system messages stay in the log.
pub(crate) fn failure(error: &anyhow::Error) -> serde_json::Value {
    let kind = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<std::io::Error>())
        .map(std::io::Error::kind);
    let (cause, message) = match kind {
        Some(std::io::ErrorKind::ReadOnlyFilesystem) => (
            "read_only_file_system",
            "The configuration file is on a read-only file system, so the new settings could not be saved. The gateway keeps the settings it had before.",
        ),
        Some(std::io::ErrorKind::PermissionDenied) => (
            "permission_denied",
            "The gateway may not write the configuration file or its folder, so the new settings could not be saved. The gateway keeps the settings it had before.",
        ),
        Some(std::io::ErrorKind::StorageFull) => (
            "storage_full",
            "The disk that holds the configuration file is full, so the new settings could not be saved. The gateway keeps the settings it had before.",
        ),
        _ => (
            "write_failed",
            "The configuration file could not be written, so the new settings could not be saved. The gateway keeps the settings it had before.",
        ),
    };
    serde_json::json!({"code":"configuration_file_failed","cause":cause,"message":message})
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn write_failures_name_their_cause_without_system_text() {
        // The errors the file system returns: EROFS (30) on Linux, as from a read-only mount.
        #[cfg(target_os = "linux")]
        {
            let read_only = anyhow::Error::from(std::io::Error::from_raw_os_error(30))
                .context("replace configuration source");
            let value = failure(&read_only);
            assert_eq!(value["code"], "configuration_file_failed");
            assert_eq!(value["cause"], "read_only_file_system");
            assert!(
                value["message"]
                    .as_str()
                    .unwrap()
                    .starts_with("The configuration file is on a read-only file system")
            );
            let full = anyhow::Error::from(std::io::Error::from_raw_os_error(28));
            assert_eq!(failure(&full)["cause"], "storage_full");
        }
        let denied =
            anyhow::Error::from(std::io::Error::from(std::io::ErrorKind::PermissionDenied));
        assert_eq!(failure(&denied)["cause"], "permission_denied");
        // A source that is not a regular file fails a check, not a system call.
        let directory = tempfile::tempdir().unwrap();
        let error = replace(directory.path(), "schema_version=1\n").unwrap_err();
        assert!(error.downcast_ref::<Replaced>().is_none());
        let value = failure(&error);
        assert_eq!(value["cause"], "write_failed");
        assert!(!value["message"].as_str().unwrap().contains("regular file"));
    }
}
