//! Explicit storage migration: move the data directory to another location. The copy runs
//! while the runtime is stopped and the previous directory is locked; it is verified file by
//! file and by SQLite's checks before the previous directory is retired and the
//! configuration names the new one. The previous directory is kept, unchanged apart from a
//! marker naming its successor, so that it is never used again by mistake.
use crate::{config::Config, model::*};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
};
use uuid::Uuid;

pub const ACTION: &str = "storage.migrate";
/// Written first in a destination; removed only after the copy is verified.
const INCOMPLETE: &str = ".zeesm-migration-incomplete";
/// Written in the previous directory once the destination holds the authoritative data.
const MOVED: &str = ".zeesm-moved";
/// The migration's outcome for the directory the daemon starts on next.
const REPORT: &str = ".zeesm-migration.json";
const LOCK: &str = "daemon.lock";
/// Free space the destination needs beyond the bytes copied.
const MARGIN: u64 = 64 * 1024 * 1024;
/// Entries a data directory may hold; it is bounded by the stores within it.
const ENTRIES: u64 = 100_000;

/// A migration whose checks passed, ready to run with the runtime stopped.
#[derive(Clone, Debug)]
pub struct Plan {
    pub operation: Uuid,
    pub from: PathBuf,
    pub to: PathBuf,
    pub deadline: chrono::DateTime<chrono::Utc>,
}
/// Files and bytes a data directory holds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    pub files: u64,
    pub bytes: u64,
}
/// What startup found before using the configured data directory.
pub enum Startup {
    Ready,
    /// The directory moved; the configuration names the destination now.
    Moved(Box<Config>),
    /// A migration the previous process admitted did not finish; it runs again.
    Resume(Plan),
}
fn skipped(name: &std::ffi::OsStr) -> bool {
    [LOCK, MOVED, INCOMPLETE, REPORT]
        .iter()
        .any(|skip| name == *skip)
}
/// The destination path's own form: absolute, at most 4,096 bytes of UTF-8, without `.` or
/// `..` components, and neither the data directory, inside it, nor containing it.
pub fn check_path(from: &Path, to: &Path) -> ApiResult<()> {
    let invalid = |message: &str| ApiError::new(422, "storage_destination_invalid", message);
    let text = to
        .to_str()
        .ok_or_else(|| invalid("The new data directory must be UTF-8 text."))?;
    if !to.is_absolute() || text.len() > 4096 {
        return Err(invalid(
            "The new data directory must be an absolute path of at most 4096 bytes.",
        ));
    }
    // Path components drop inner `.` segments, so the text is checked.
    if text
        .split(std::path::is_separator)
        .any(|segment| matches!(segment, "." | ".."))
    {
        return Err(invalid(
            "The new data directory must not contain . or .. components.",
        ));
    }
    if to.starts_with(from) || from.starts_with(to) {
        return Err(invalid(
            "The new data directory must be outside the current one and must not contain it.",
        ));
    }
    Ok(())
}
/// Count the files and bytes of a data directory, refusing links and special files.
pub fn usage(dir: &Path) -> Result<Usage> {
    let mut usage = Usage::default();
    walk(dir, Path::new(""), &mut |_, metadata| {
        if metadata.is_file() {
            usage.files += 1;
            usage.bytes += metadata.len();
        }
        ensure!(
            usage.files <= ENTRIES,
            "the data directory holds too many files"
        );
        Ok(())
    })?;
    Ok(usage)
}
/// Visit every entry below `root`, depth first, directories before their contents. The
/// root's lock and migration markers are left out.
fn walk(
    root: &Path,
    relative: &Path,
    visit: &mut dyn FnMut(&Path, &std::fs::Metadata) -> Result<()>,
) -> Result<()> {
    let mut entries =
        std::fs::read_dir(root.join(relative))?.collect::<std::io::Result<Vec<_>>>()?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        if relative.as_os_str().is_empty() && skipped(&entry.file_name()) {
            continue;
        }
        let path = relative.join(entry.file_name());
        let metadata = std::fs::symlink_metadata(root.join(&path))?;
        ensure!(
            metadata.is_file() || metadata.is_dir(),
            "{} is neither a regular file nor a directory",
            path.display()
        );
        visit(&path, &metadata)?;
        if metadata.is_dir() {
            walk(root, &path, visit)?;
        }
    }
    Ok(())
}
/// Free bytes on the file system that holds `dir`, or None where the system does not say.
fn free(dir: &Path) -> Option<u64> {
    crate::runtime_summary::storage(dir)["free_bytes"].as_u64()
}
/// Checks before anything durable changes: the destination is empty or absent, its parent
/// exists, and it has room for the copy.
pub fn check_destination(from: &Path, to: &Path) -> ApiResult<Usage> {
    check_path(from, to)?;
    let refuse = |status, code: &str, message: &str| ApiError::new(status, code, message);
    match std::fs::symlink_metadata(to) {
        Ok(metadata) if !metadata.is_dir() => {
            return Err(refuse(
                409,
                "storage_destination_not_empty",
                "The new data directory exists and is not a directory.",
            ));
        }
        Ok(_) => {
            let mut entries = std::fs::read_dir(to).map_err(|_| {
                refuse(
                    409,
                    "storage_destination_unavailable",
                    "The new data directory cannot be read.",
                )
            })?;
            if entries.next().is_some() {
                return Err(refuse(
                    409,
                    "storage_destination_not_empty",
                    "The new data directory must be empty.",
                ));
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            if !to.parent().is_some_and(Path::is_dir) {
                return Err(refuse(
                    409,
                    "storage_destination_unavailable",
                    "The new data directory's parent must exist.",
                ));
            }
        }
        Err(_) => {
            return Err(refuse(
                409,
                "storage_destination_unavailable",
                "The new data directory cannot be inspected.",
            ));
        }
    }
    let usage = usage(from).map_err(|_| {
        refuse(
            409,
            "storage_source_unreadable",
            "The current data directory cannot be read completely.",
        )
    })?;
    let at = if to.exists() {
        to
    } else {
        to.parent().unwrap_or(to)
    };
    match free(at) {
        Some(free) if free >= usage.bytes.saturating_add(MARGIN) => Ok(usage),
        Some(_) => Err(refuse(
            409,
            "storage_space_insufficient",
            "The new location lacks free space for the data directory and a 64 MiB margin.",
        )),
        None => Err(refuse(
            409,
            "storage_destination_unavailable",
            "The free space at the new location cannot be read.",
        )),
    }
}
fn sync_directory(dir: &Path) -> Result<()> {
    #[cfg(unix)]
    std::fs::File::open(dir)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}
fn private_directory(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}
fn write_synced(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut file = std::fs::File::create(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    sync_directory(path.parent().context("marker without a directory")?)
}
fn digest(path: &Path) -> Result<[u8; 32]> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            return Ok(hasher.finalize().into());
        }
        hasher.update(&buffer[..read]);
    }
}
fn report(dir: &Path) -> Result<Option<Value>> {
    match std::fs::read(dir.join(REPORT)) {
        Ok(bytes) if bytes.len() <= 4096 => Ok(Some(serde_json::from_slice(&bytes)?)),
        Ok(_) => bail!("storage migration report too large"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}
/// Empty a destination that holds this migration's own unfinished copy; anything else
/// there is left alone and refused.
fn clear_own(to: &Path, operation: Uuid) -> Result<()> {
    let Ok(mut entries) = std::fs::read_dir(to) else {
        return Ok(());
    };
    if entries.next().is_none() {
        return Ok(());
    }
    let own = to.join(INCOMPLETE).try_exists()?
        || report(to)?.is_some_and(|r| r["operation_id"] == json!(operation));
    ensure!(
        own,
        "{} is not empty and holds no unfinished copy of this migration",
        to.display()
    );
    for entry in std::fs::read_dir(to)? {
        let entry = entry?;
        let metadata = std::fs::symlink_metadata(entry.path())?;
        if metadata.is_dir() {
            std::fs::remove_dir_all(entry.path())?;
        } else {
            std::fs::remove_file(entry.path())?;
        }
    }
    sync_directory(to)
}
/// Copy, verify and switch: with the runtime stopped and `plan.from` locked. Returns the
/// configuration that names the new directory. A failure before the switch leaves the
/// previous directory in use and removes the unfinished copy.
pub fn relocate(config: &Config, plan: &Plan, source: &Path) -> Result<Config> {
    ensure!(
        config.data_dir == plan.from,
        "the configuration names another data directory"
    );
    check_path(&plan.from, &plan.to).map_err(|error| anyhow::anyhow!("{}", error.message))?;
    ensure!(
        chrono::Utc::now() < plan.deadline,
        "the operation deadline passed before the copy started"
    );
    crate::storage::relocation::checkpoint(&plan.from)?;
    clear_own(&plan.to, plan.operation)?;
    private_directory(&plan.to)?;
    write_synced(
        &plan.to.join(INCOMPLETE),
        plan.operation.to_string().as_bytes(),
    )?;
    let copied = copy(plan).and_then(|usage| {
        crate::storage::relocation::verify(&plan.to)?;
        Ok(usage)
    });
    let usage = match copied {
        Ok(usage) => usage,
        Err(error) => {
            // The previous directory stays authoritative; the unfinished copy is ours.
            let _ = clear_own(&plan.to, plan.operation);
            return Err(error);
        }
    };
    let facts = json!({"operation_id":plan.operation,"outcome":"copied",
        "previous_data_dir":plan.from,"data_dir":plan.to,"files":usage.files,"bytes":usage.bytes,
        "verified_at":now()});
    write_synced(&plan.to.join(REPORT), &serde_json::to_vec(&facts)?)?;
    std::fs::remove_file(plan.to.join(INCOMPLETE))?;
    sync_directory(&plan.to)?;
    crate::fault::point("storage.copied");
    // From here the new directory holds the authoritative data.
    write_synced(
        &plan.from.join(MOVED),
        plan.to
            .to_str()
            .context("non-UTF-8 data directory")?
            .as_bytes(),
    )?;
    let mut moved = config.clone();
    moved.data_dir = plan.to.clone();
    crate::configuration_file::replace(source, &toml::to_string(&moved)?)?;
    crate::fault::point("storage.switched");
    Ok(moved)
}
/// Copy every file with its permissions, then compare each copy's SHA-256 with its source.
fn copy(plan: &Plan) -> Result<Usage> {
    let mut usage = Usage::default();
    walk(&plan.from, Path::new(""), &mut |relative, metadata| {
        ensure!(
            chrono::Utc::now() < plan.deadline,
            "the operation deadline passed during the copy"
        );
        let destination = plan.to.join(relative);
        if metadata.is_dir() {
            private_directory(&destination)?;
            std::fs::set_permissions(&destination, metadata.permissions())?;
            return Ok(());
        }
        std::fs::copy(plan.from.join(relative), &destination)?;
        std::fs::File::open(&destination)?.sync_all()?;
        usage.files += 1;
        usage.bytes += metadata.len();
        if usage.files == 1 {
            crate::fault::point("storage.copying");
            ensure!(
                !crate::fault::fails_once("storage.copy"),
                "injected copy failure"
            );
        }
        ensure!(
            usage.files <= ENTRIES,
            "the data directory holds too many files"
        );
        Ok(())
    })?;
    walk(&plan.from, Path::new(""), &mut |relative, metadata| {
        if metadata.is_dir() {
            sync_directory(&plan.to.join(relative))?;
            return Ok(());
        }
        ensure!(
            digest(&plan.from.join(relative))? == digest(&plan.to.join(relative))?,
            "the copy of {} differs from its source",
            relative.display()
        );
        Ok(())
    })?;
    sync_directory(&plan.to)?;
    Ok(usage)
}
/// Before the configured data directory is used: follow a completed move, refuse an
/// unfinished copy, or resume a migration the previous process did not finish.
pub fn startup(config: &Config, source: &Path) -> Result<Startup> {
    let dir = &config.data_dir;
    if dir.join(INCOMPLETE).try_exists()? {
        bail!(
            "{} holds an unfinished storage migration copy; start with the previous data directory to resume the migration",
            dir.display()
        );
    }
    if let Ok(target) = std::fs::read_to_string(dir.join(MOVED)) {
        let target = PathBuf::from(target);
        ensure!(
            target.is_absolute()
                && !target.join(INCOMPLETE).try_exists()?
                && target.join("zeesm.sqlite").try_exists()?,
            "{} moved to {}, which does not hold a complete copy",
            dir.display(),
            target.display()
        );
        let mut moved = config.clone();
        moved.data_dir = target;
        crate::configuration_file::replace(source, &toml::to_string(&moved)?)?;
        return Ok(Startup::Moved(Box::new(moved)));
    }
    let Some((operation, to, deadline)) = crate::storage::relocation::pending(dir)? else {
        return Ok(Startup::Ready);
    };
    // The destination holds a copy of the operation too: there it is finished, not resumed.
    if &to == dir {
        return Ok(Startup::Ready);
    }
    let deadline = chrono::DateTime::parse_from_rfc3339(&deadline)
        .context("invalid storage migration deadline")?
        .with_timezone(&chrono::Utc);
    Ok(Startup::Resume(Plan {
        operation,
        from: dir.clone(),
        to,
        deadline,
    }))
}
/// Record why a migration did not complete, for the outcome the next start reports.
pub fn failed(plan: &Plan, error: &anyhow::Error) -> Result<()> {
    let facts = json!({"operation_id":plan.operation,"outcome":"failed",
        "message":format!("{error:#}").chars().take(512).collect::<String>()});
    write_synced(&plan.from.join(REPORT), &serde_json::to_vec(&facts)?)
}
/// The outcome of an unfinished migration operation found at startup, from the directory the
/// daemon runs on; the report is removed once the outcome is stored.
pub fn outcome(dir: &Path, op: &mut Operation) -> Result<()> {
    let facts = report(dir)?.filter(|r| r["operation_id"] == json!(op.operation_id));
    let at = now();
    op.updated_at = at.clone();
    match facts {
        Some(facts) if facts["outcome"] == "copied" && facts["data_dir"] == json!(dir) => {
            op.status = "succeeded".into();
            op.error = None;
            op.result = Some(json!({"previous_data_dir":facts["previous_data_dir"],
                "data_dir":facts["data_dir"],"files":facts["files"],"bytes":facts["bytes"],
                "verified":true,"previous_retained":true}));
            op.progress = Some(Progress {
                stage: "migrated".into(),
                completed: 3,
                total: 3,
            });
            op.evidence
                .push(json!({"kind":"durable_local_commit","at":at,"source":"storage_migration"}));
        }
        Some(facts) if facts["outcome"] == "failed" => {
            op.status = "failed".into();
            op.error = Some(json!({"code":"storage_migration_failed",
                "message":format!("The data directory was not moved and stays in use: {}",
                    facts["message"].as_str().unwrap_or("the copy failed"))}));
        }
        _ => {
            op.status = "failed".into();
            op.error = Some(json!({"code":"storage_migration_interrupted",
                "message":"The gateway stopped before the data directory was moved; it stays in use."}));
        }
    }
    Ok(())
}
/// Remove the outcome report once its operation outcome is stored.
pub fn reported(dir: &Path) -> Result<()> {
    match std::fs::remove_file(dir.join(REPORT)) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
        _ => sync_directory(dir),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn destinations_must_be_absolute_plain_and_apart_from_the_data_directory() {
        let from = Path::new("/var/lib/zeesm");
        for (to, valid) in [
            ("/srv/zeesm", true),
            ("relative/zeesm", false),
            ("/var/lib/zeesm/inner", false),
            ("/var/lib", false),
            ("/var/lib/zeesm", false),
            ("/srv/../var/lib/zeesm-copy", false),
            ("/srv/./zeesm", false),
        ] {
            assert_eq!(check_path(from, Path::new(to)).is_ok(), valid, "{to}");
        }
    }
    #[test]
    fn a_copy_is_verified_and_only_its_own_unfinished_copy_is_cleared() {
        let root = tempfile::tempdir().unwrap();
        let from = root.path().join("from");
        std::fs::create_dir_all(from.join("catalogs/baseline")).unwrap();
        std::fs::write(from.join("catalogs/baseline/catalog.cbor"), b"catalog").unwrap();
        std::fs::write(from.join("artifact"), vec![7; 200_000]).unwrap();
        std::fs::write(from.join(LOCK), b"").unwrap();
        let plan = Plan {
            operation: Uuid::new_v4(),
            from: from.clone(),
            to: root.path().join("to"),
            deadline: chrono::Utc::now() + chrono::Duration::minutes(1),
        };
        std::fs::create_dir_all(&plan.to).unwrap();
        let usage = copy(&plan).unwrap();
        assert_eq!(
            usage,
            Usage {
                files: 2,
                bytes: 200_007
            }
        );
        assert!(!plan.to.join(LOCK).exists(), "the lock is not copied");
        assert_eq!(usage, super::usage(&plan.to).unwrap());
        // Someone else's files in a destination are never removed.
        std::fs::write(plan.to.join("unrelated"), b"keep").unwrap();
        assert!(clear_own(&plan.to, plan.operation).is_err());
        assert!(plan.to.join("unrelated").exists());
        std::fs::write(plan.to.join(INCOMPLETE), b"").unwrap();
        clear_own(&plan.to, plan.operation).unwrap();
        assert_eq!(std::fs::read_dir(&plan.to).unwrap().count(), 0);
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/etc/passwd", from.join("link")).unwrap();
            assert!(super::usage(&from).is_err(), "links are refused");
            std::fs::remove_file(from.join("link")).unwrap();
        }
        let expired = Plan {
            deadline: chrono::Utc::now() - chrono::Duration::seconds(1),
            ..plan.clone()
        };
        assert!(
            copy(&expired).is_err(),
            "an expired deadline stops the copy"
        );
    }
}
