//! A live copy of the gateway's data: every file of the data directory, with the database
//! copied by SQLite's `VACUUM INTO`, which reads one consistent state, while the networks keep
//! running. A live coordinator checkpoint of each running network is asked for first, where
//! its radio can capture one, so that the copy holds each network as its radio has it now; a
//! network whose radio cannot (Z-Stack, deCONZ, ESP Zigbee) keeps the checkpoint of its last
//! orderly stop. Restoring the copy is putting it in place of the data directory with the
//! daemon stopped; a blank radio then receives its network from the checkpoint
//! (`network.recover` with `source_retired`). The stopped-network export
//! (`network.backup.export`) is the encrypted, portable form of one network.
//!
//! The copy holds network keys as the data directory does: it is written with the data
//! directory's own permissions and never leaves the gateway through this module.
use crate::app::{Action, App};
use crate::backup_archive::CountHash;
use crate::model::*;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::Duration;
use uuid::Uuid;

/// How long the live checkpoints of the running networks may take together.
pub const CHECKPOINTS: Duration = Duration::from_secs(40);
/// The copy holds at most this many files.
pub const MAX_FILES: usize = 4096;
/// The files besides the database hold at most this many bytes.
pub const MAX_FILE_BYTES: u64 = 256 * 1024 * 1024;
/// The database copied holds at most this many bytes (its own limit).
pub const MAX_DATABASE_BYTES: u64 = 1024 * 1024 * 1024;
/// Where `into_data_folder` writes its copies, inside the data directory.
pub const FOLDER: &str = "live-backups";
/// Copies kept there; the oldest goes when another is written.
pub const KEPT: usize = 3;
/// The database's file name in the data directory.
const DATABASE: &str = "zeesm.sqlite";
/// Files of the data directory not copied as files: the database, copied consistently, its
/// journal and shared memory, and the process lock.
const SKIPPED: [&str; 5] = [
    "zeesm.sqlite",
    "zeesm.sqlite-wal",
    "zeesm.sqlite-shm",
    "zeesm.sqlite-journal",
    "daemon.lock",
];
/// Folders of the data directory not copied: staged transfers, which expire within a day and
/// are no gateway state, and the copies themselves.
const SKIPPED_FOLDERS: [&str; 2] = ["artifacts", FOLDER];

/// One file of a copy: its path inside the copy with `/` separators, size and SHA-256.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct File {
    pub path: String,
    pub bytes: u64,
    pub sha256: String,
}

/// What a running network's checkpoint in the copy is.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Checkpoint {
    pub network: Uuid,
    /// A live capture was saved for this copy; otherwise the copy holds the checkpoint saved
    /// before, and `detail` says why.
    pub live: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Copy {
    pub files: Vec<File>,
    pub checkpoints: Vec<Checkpoint>,
}

/// Write a live copy into `folder`, which must be empty or not exist: `zeesm.toml` from
/// `settings` when given, and the data directory under `zeesm/`. `principal` needs
/// `backup.manage`.
pub async fn write(
    app: &App,
    principal: &str,
    folder: &Path,
    settings: Option<&Path>,
) -> ApiResult<Copy> {
    app.call(principal, Action::RequireScope("backup.manage"))
        .await?;
    let checkpoints = live_checkpoints(app, principal).await?;
    let data = app.configuration().await?.data_dir;
    let (folder, settings) = (folder.to_path_buf(), settings.map(Path::to_path_buf));
    let files = tokio::task::spawn_blocking(move || copy(&data, &folder, settings.as_deref()))
        .await
        .map_err(|_| ApiError::unavailable())?
        .map_err(|error| ApiError::new(500, "backup_failed", format!("{error:#}")))?;
    Ok(Copy { files, checkpoints })
}

/// Write a live copy into the data directory's `live-backups/<UTC time>/` and keep the newest
/// [`KEPT`]; the result names the folder relative to the data directory.
pub async fn into_data_folder(app: &App, principal: &str) -> ApiResult<Value> {
    app.call(principal, Action::RequireScope("backup.manage"))
        .await?;
    let data = app.configuration().await?.data_dir;
    let name = chrono::Utc::now().format("%Y%m%dT%H%M%S%.3fZ").to_string();
    let parent = data.join(FOLDER);
    let copy = write(app, principal, &parent.join(&name), None).await?;
    let kept = tokio::task::spawn_blocking(move || prune(&parent, KEPT))
        .await
        .map_err(|_| ApiError::unavailable())?;
    if let Err(error) = kept {
        tracing::warn!(%error, "an older live backup could not be removed");
    }
    Ok(
        json!({"folder":format!("{FOLDER}/{name}"),"files":copy.files,"checkpoints":copy.checkpoints}),
    )
}

/// Ask every running network for a live checkpoint and wait for them all, at most
/// [`CHECKPOINTS`]; each one's outcome says what the copy holds.
async fn live_checkpoints(app: &App, principal: &str) -> ApiResult<Vec<Checkpoint>> {
    let listed = app
        .call(
            principal,
            Action::Query {
                collection: "networks".into(),
                id: None,
                limit: 100,
                cursor: None,
            },
        )
        .await?;
    let mut asked = Vec::new();
    for n in listed["items"].as_array().into_iter().flatten() {
        let (Some(id), Some(revision)) = (
            n["id"].as_str().and_then(|v| v.parse::<Uuid>().ok()),
            n["revision"].as_str(),
        ) else {
            continue;
        };
        if !matches!(n["state"].as_str(), Some("ready" | "degraded")) {
            continue;
        }
        let request = OperationRequest {
            request_id: Uuid::new_v4(),
            admit_before: (chrono::Utc::now() + chrono::Duration::seconds(30))
                .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            target: Target {
                kind: "network".into(),
                id: id.to_string(),
            },
            action: "network.backup".into(),
            arguments: json!({}),
            timeout_ms: CHECKPOINTS.as_millis() as u64,
            expected_revision: Some(revision.to_owned()),
            confirm_within_ms: None,
        };
        match app.call(principal, Action::Submit(request)).await {
            Ok(receipt) => match receipt["operation_id"]
                .as_str()
                .and_then(|v| v.parse::<Uuid>().ok())
            {
                Some(operation) => asked.push((id, Some(operation), None)),
                None => asked.push((id, None, Some("no operation was admitted".to_owned()))),
            },
            Err(error) => asked.push((id, None, Some(error.message))),
        }
    }
    let until = tokio::time::Instant::now() + CHECKPOINTS;
    let mut updates = app.updates();
    let mut outcomes: Vec<Option<Value>> = vec![None; asked.len()];
    loop {
        for (i, (_, operation, _)) in asked.iter().enumerate() {
            if outcomes[i].is_some() {
                continue;
            }
            let Some(operation) = operation else {
                continue;
            };
            let record = app
                .call(
                    principal,
                    Action::Query {
                        collection: "operations".into(),
                        id: Some(operation.to_string()),
                        limit: 1,
                        cursor: None,
                    },
                )
                .await?;
            if !matches!(record["status"].as_str(), Some("queued" | "running")) {
                outcomes[i] = Some(record);
            }
        }
        let waiting = asked
            .iter()
            .zip(&outcomes)
            .any(|((_, operation, _), outcome)| operation.is_some() && outcome.is_none());
        if !waiting {
            break;
        }
        // Each change of the application may end one; the time limit ends the wait.
        match tokio::time::timeout_at(until, updates.changed()).await {
            Ok(Ok(())) => {}
            Ok(Err(_)) => return Err(ApiError::unavailable()),
            Err(_) => break,
        }
    }
    Ok(asked
        .into_iter()
        .zip(outcomes)
        .map(|((network, _, refused), outcome)| {
            let live = outcome
                .as_ref()
                .is_some_and(|record| record["status"] == "succeeded");
            let detail = match (refused, outcome) {
                (Some(refused), _) => Some(refused),
                (None, _) if live => None,
                (None, Some(record)) => Some(
                    record["error"]["message"]
                        .as_str()
                        .unwrap_or("the live checkpoint did not succeed")
                        .to_owned(),
                ),
                (None, None) => Some(format!(
                    "the live checkpoint took longer than {} s",
                    CHECKPOINTS.as_secs()
                )),
            };
            Checkpoint {
                network,
                live,
                detail,
            }
        })
        .collect())
}

/// The copy itself, a blocking function: [`write`] runs it after the live checkpoints. A
/// caller whose application does not run (nothing else uses the data directory) may run it
/// alone.
pub fn copy(data: &Path, folder: &Path, settings: Option<&Path>) -> anyhow::Result<Vec<File>> {
    use anyhow::Context;
    std::fs::create_dir_all(folder)
        .with_context(|| format!("cannot create {}", folder.display()))?;
    anyhow::ensure!(
        std::fs::read_dir(folder)?.next().is_none(),
        "the backup folder is not empty"
    );
    let mut written: Vec<PathBuf> = Vec::new();
    if let Some(settings) = settings.filter(|s| s.exists()) {
        std::fs::copy(settings, folder.join("zeesm.toml"))
            .with_context(|| format!("cannot copy {}", settings.display()))?;
        written.push("zeesm.toml".into());
    }
    let target = folder.join("zeesm");
    std::fs::create_dir_all(&target)?;
    let database = data.join(DATABASE);
    if database.exists() {
        let connection = rusqlite::Connection::open_with_flags(
            &database,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .context("cannot open the database")?;
        connection.busy_timeout(Duration::from_secs(20))?;
        let used: i64 = connection.query_row(
            "SELECT (page_count - freelist_count) * page_size FROM pragma_page_count, pragma_freelist_count, pragma_page_size",
            [],
            |r| r.get(0),
        )?;
        anyhow::ensure!(
            u64::try_from(used).is_ok_and(|used| used <= MAX_DATABASE_BYTES),
            "the database holds more than {MAX_DATABASE_BYTES} bytes"
        );
        let copied = target.join(DATABASE);
        connection
            .execute("VACUUM INTO ?1", [copied.to_string_lossy().into_owned()])
            .context("the database could not be copied")?;
        std::fs::File::open(&copied)?.sync_all()?;
        written.push(PathBuf::from("zeesm").join(DATABASE));
    }
    let mut bytes = 0u64;
    let mut stack = vec![PathBuf::new()];
    while let Some(relative) = stack.pop() {
        let entries = std::fs::read_dir(data.join(&relative))
            .with_context(|| format!("cannot read {}", data.join(&relative).display()))?;
        for entry in entries {
            let entry = entry?;
            let name = relative.join(entry.file_name());
            let kind = entry.file_type()?;
            let file_name = entry.file_name().to_string_lossy().into_owned();
            let top = relative.as_os_str().is_empty();
            if kind.is_dir() {
                if !(top && SKIPPED_FOLDERS.contains(&file_name.as_str())) {
                    std::fs::create_dir_all(target.join(&name))?;
                    stack.push(name);
                }
            } else if kind.is_file()
                && !(top && SKIPPED.contains(&file_name.as_str()))
                && !file_name.ends_with(".partial")
            {
                bytes += entry.metadata()?.len();
                anyhow::ensure!(
                    bytes <= MAX_FILE_BYTES,
                    "the data folder's files hold more than {MAX_FILE_BYTES} bytes"
                );
                std::fs::copy(entry.path(), target.join(&name))
                    .with_context(|| format!("cannot copy {}", entry.path().display()))?;
                written.push(PathBuf::from("zeesm").join(&name));
                anyhow::ensure!(
                    written.len() <= MAX_FILES,
                    "the data folder holds more than {MAX_FILES} files"
                );
            }
        }
    }
    let mut files = Vec::with_capacity(written.len());
    for relative in written {
        let mut file = std::fs::File::open(folder.join(&relative))?;
        let mut content = CountHash::new(std::io::sink(), u64::MAX);
        std::io::copy(&mut file, &mut content)?;
        let member = content.member(&relative.to_string_lossy().replace('\\', "/"));
        files.push(File {
            path: member.path,
            bytes: member.length,
            sha256: member.sha256,
        });
    }
    Ok(files)
}

/// Remove all but the newest `keep` copies in `parent`, by name (their UTC times).
fn prune(parent: &Path, keep: usize) -> std::io::Result<()> {
    let mut names: Vec<std::ffi::OsString> = std::fs::read_dir(parent)?
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.file_name())
        .collect();
    names.sort();
    let surplus = names.len().saturating_sub(keep);
    for name in names.into_iter().take(surplus) {
        std::fs::remove_dir_all(parent.join(name))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    #[test]
    fn the_copy_lists_every_file_with_its_hash_and_takes_the_database_consistently() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("zeesm");
        std::fs::create_dir_all(data.join("green-power")).unwrap();
        std::fs::create_dir_all(data.join("artifacts")).unwrap();
        std::fs::create_dir_all(data.join(FOLDER).join("older")).unwrap();
        let settings = root.path().join("zeesm.toml");
        std::fs::write(&settings, "schema_version = 1\n").unwrap();
        std::fs::write(data.join("green-power").join("frames"), b"gp").unwrap();
        std::fs::write(data.join("artifacts").join("upload"), b"firmware").unwrap();
        std::fs::write(data.join(FOLDER).join("older").join("x"), b"x").unwrap();
        std::fs::write(data.join("daemon.lock"), b"").unwrap();
        std::fs::write(data.join("half.partial"), b"half").unwrap();
        let db = rusqlite::Connection::open(data.join(DATABASE)).unwrap();
        db.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE t(x); INSERT INTO t VALUES (42);")
            .unwrap();
        let out = tempfile::tempdir().unwrap();
        let folder = out.path().join("copy");
        let files = copy(&data, &folder, Some(&settings)).unwrap();
        let mut paths: Vec<&str> = files.iter().map(|f| f.path.as_str()).collect();
        paths.sort();
        assert_eq!(
            paths,
            [
                "zeesm.toml",
                "zeesm/green-power/frames",
                "zeesm/zeesm.sqlite"
            ]
        );
        let copied = rusqlite::Connection::open(folder.join("zeesm").join(DATABASE)).unwrap();
        let x: i64 = copied
            .query_row("SELECT x FROM t", [], |r| r.get(0))
            .unwrap();
        assert_eq!(x, 42);
        let toml = files.iter().find(|f| f.path == "zeesm.toml").unwrap();
        assert_eq!(toml.bytes, 19);
        assert_eq!(
            toml.sha256,
            hex::encode(Sha256::digest(b"schema_version = 1\n"))
        );
        // A folder already used is refused.
        assert!(copy(&data, &folder, None).is_err());
    }

    #[test]
    fn only_the_newest_copies_are_kept() {
        let parent = tempfile::tempdir().unwrap();
        for name in [
            "20261108T100000.000Z",
            "20261108T090000.000Z",
            "20261108T110000.000Z",
            "20261108T120000.000Z",
        ] {
            std::fs::create_dir_all(parent.path().join(name)).unwrap();
        }
        prune(parent.path(), 3).unwrap();
        let mut left: Vec<String> = std::fs::read_dir(parent.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(
            left,
            [
                "20261108T100000.000Z",
                "20261108T110000.000Z",
                "20261108T120000.000Z"
            ]
        );
    }
}
