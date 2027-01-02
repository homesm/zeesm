//! The protocol's `backup`: zeesm's live copy of the module's data folder
//! ([`crate::backup_live`]), written while the networks keep running, as HomeSM's backup
//! result. Restoring is the host's: it stops the module, puts the copy in place of the data
//! folder and starts it again; a blank radio of the same type then receives the network from
//! the checkpoint.

use crate::app::App;
use homesm_protocol::{BackupFile, BackupResult, RpcError, code};
use std::path::{Path, PathBuf};

/// The copy into `folder`: with a live checkpoint of each running network first when the
/// application runs, otherwise of the data folder as it is. `zeesm.toml` is the module's.
pub async fn write(
    app: Option<&App>,
    principal: &str,
    data: &Path,
    folder: &Path,
    zeesm: &Path,
) -> Result<BackupResult, RpcError> {
    let settings = super::setup::config_path(data);
    let files = match app {
        Some(app) => {
            let copy = crate::backup_live::write(app, principal, folder, Some(&settings))
                .await
                .map_err(|e| {
                    RpcError::new(code::INTERNAL, format!("the backup failed: {}", e.message))
                })?;
            for checkpoint in copy.checkpoints.iter().filter(|c| !c.live) {
                tracing::warn!(
                    network = %checkpoint.network,
                    detail = checkpoint.detail.as_deref().unwrap_or_default(),
                    "the backup holds the coordinator checkpoint saved before"
                );
            }
            copy.files
        }
        None => {
            let (zeesm, folder) = (zeesm.to_path_buf(), folder.to_path_buf());
            tokio::task::spawn_blocking(move || {
                crate::backup_live::copy(&zeesm, &folder, Some(&settings))
            })
            .await
            .map_err(|_| RpcError::new(code::INTERNAL, "the backup task stopped"))?
            .map_err(|e| RpcError::new(code::INTERNAL, format!("the backup failed: {e:#}")))?
        }
    };
    result(files, folder)
}

/// zeesm's files as HomeSM's; an empty copy holds a marker, as the protocol lists one file
/// at least.
fn result(files: Vec<crate::backup_live::File>, folder: &Path) -> Result<BackupResult, RpcError> {
    if files.is_empty() {
        let marker = b"{\"empty\":true}\n";
        let path: PathBuf = folder.join("empty.json");
        std::fs::write(&path, marker)
            .map_err(|e| RpcError::new(code::INTERNAL, format!("the backup failed: {e}")))?;
        return Ok(BackupResult::new(vec![BackupFile::new(
            "empty.json",
            marker.len() as u64,
            hex::encode(<sha2::Sha256 as sha2::Digest>::digest(marker)),
        )]));
    }
    Ok(BackupResult::new(
        files
            .into_iter()
            .map(|f| BackupFile::new(f.path, f.bytes, f.sha256))
            .collect(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zeesms_files_are_homesms_and_an_empty_copy_holds_a_marker() {
        let out = tempfile::tempdir().unwrap();
        let files = vec![crate::backup_live::File {
            path: "zeesm/zeesm.sqlite".into(),
            bytes: 4096,
            sha256: "ab".repeat(32),
        }];
        let listed = result(files, out.path()).unwrap();
        assert_eq!(listed.files.len(), 1);
        assert_eq!(
            (listed.files[0].path.as_str(), listed.files[0].bytes),
            ("zeesm/zeesm.sqlite", 4096)
        );
        let empty = result(vec![], out.path()).unwrap();
        assert_eq!(empty.files[0].path, "empty.json");
        assert_eq!(
            std::fs::read(out.path().join("empty.json")).unwrap(),
            b"{\"empty\":true}\n"
        );
    }
}
