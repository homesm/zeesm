//! Bounded, durable staging for management artifacts. Bytes never enter the actor queue.
use crate::{model::*, storage::Store};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use uuid::Uuid;

pub(crate) const CHUNK: usize = 64 * 1024;
pub(crate) const TRANSFER_SECONDS: u64 = 300;
pub(crate) const RETENTION_SECONDS: i64 = 86400;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Ota,
    Profile,
    BackupImport,
    BackupExport,
}
impl Kind {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "ota" => Some(Self::Ota),
            "profile" => Some(Self::Profile),
            "backup_import" => Some(Self::BackupImport),
            "backup_export" => Some(Self::BackupExport),
            _ => None,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Ota => "ota",
            Self::Profile => "profile",
            Self::BackupImport => "backup_import",
            Self::BackupExport => "backup_export",
        }
    }
    pub fn scope(self) -> &'static str {
        match self {
            Self::Ota => "network.manage",
            Self::Profile => "profiles.manage",
            Self::BackupImport | Self::BackupExport => "backup.manage",
        }
    }
    pub fn max_bytes(self) -> u64 {
        match self {
            Self::Ota => 32 * 1024 * 1024,
            Self::Profile => 64 * 1024 * 1024,
            Self::BackupImport | Self::BackupExport => 128 * 1024 * 1024,
        }
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Metadata {
    pub artifact_id: Uuid,
    pub kind: Kind,
    pub length: u64,
    pub sha256: String,
    pub created_at: i64,
    pub expires_at: i64,
    pub(crate) principal: String,
    pub(crate) ready: bool,
}
impl Metadata {
    pub(crate) fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.artifact_id.get_version_num() == 4
                && self.length > 0
                && self.length <= self.kind.max_bytes()
                && self.sha256.len() == 64
                && self
                    .sha256
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                && !self.principal.is_empty()
                && self.principal.len() <= 64
                && (self
                    .principal
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                    || self.principal.strip_prefix("mcp:").is_some_and(|id| id
                        .parse::<Uuid>()
                        .is_ok_and(|uuid| uuid.to_string() == id)))
                && self.created_at > 0
                && chrono::DateTime::from_timestamp(self.created_at, 0).is_some()
                && chrono::DateTime::from_timestamp(self.expires_at, 0).is_some()
                && self
                    .expires_at
                    .checked_sub(self.created_at)
                    .is_some_and(|v| v > 0 && v <= RETENTION_SECONDS),
            "invalid stored artifact metadata"
        );
        Ok(())
    }
    pub(crate) fn public(&self) -> serde_json::Value {
        let timestamp = |v| {
            chrono::DateTime::from_timestamp(v, 0)
                .unwrap()
                .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
        };
        serde_json::json!({"artifact_id":self.artifact_id,"kind":self.kind,"length":self.length,"sha256":self.sha256,
            "created_at":timestamp(self.created_at),"expires_at":timestamp(self.expires_at),"download_allowed":self.kind!=Kind::BackupImport})
    }
}
pub(crate) enum Request {
    PublishBackup {
        metadata: Metadata,
        operation: Box<Operation>,
    },
    Reserve(Metadata),
    Complete(Uuid),
    /// Complete a daemon download reserved at its published size: record the staged length
    /// (at most the reservation) and digest once the bytes are verified and synced.
    Finish {
        id: Uuid,
        length: u64,
        sha256: String,
    },
    Get(Uuid),
    Abandon(Uuid),
    /// Remove a ready backup import an operation has applied: it holds keys in the clear.
    Consume(Uuid),
    Cleanup {
        held: Vec<Uuid>,
        recovery: bool,
    },
}
impl Request {
    pub fn read_only(&self) -> bool {
        matches!(self, Self::Get(_))
    }
}
#[derive(Clone)]
pub(crate) struct Service {
    pub store: Store,
    pub directory: PathBuf,
    slots: Arc<Semaphore>,
    held: Arc<Mutex<BTreeMap<Uuid, usize>>>,
}
impl Service {
    pub fn new(store: Store, directory: PathBuf) -> Self {
        Self {
            store,
            directory,
            slots: Arc::new(Semaphore::new(4)),
            held: Arc::new(Mutex::new(BTreeMap::new())),
        }
    }
    pub fn lease(&self, id: Uuid) -> ApiResult<Lease> {
        let permit = self.slots.clone().try_acquire_owned().map_err(|_| {
            ApiError::new(429, "resource_limit", "artifact transfer slots exhausted")
        })?;
        *self.held.lock().unwrap().entry(id).or_default() += 1;
        Ok(Lease {
            id,
            held: self.held.clone(),
            _permit: permit,
        })
    }
    pub async fn cleanup(&self) -> ApiResult<()> {
        let held = self.held.lock().unwrap().keys().copied().collect();
        self.store
            .artifact(Request::Cleanup {
                held,
                recovery: false,
            })
            .await?;
        Ok(())
    }
    pub fn path(&self, id: Uuid) -> PathBuf {
        path(&self.directory, id)
    }
}
pub(crate) struct Lease {
    id: Uuid,
    held: Arc<Mutex<BTreeMap<Uuid, usize>>>,
    _permit: OwnedSemaphorePermit,
}
impl Drop for Lease {
    fn drop(&mut self) {
        let mut held = self.held.lock().unwrap();
        if let Some(count) = held.get_mut(&self.id) {
            *count -= 1;
            if *count == 0 {
                held.remove(&self.id);
            }
        }
    }
}
pub(crate) struct UploadGuard {
    pub id: Uuid,
    pub store: Store,
}
/// Each blocking file job owns the transfer's lease and buffer reservations.
/// Cancelling an HTTP future cannot release its quota while I/O still runs.
#[derive(Clone)]
pub(crate) struct File {
    file: Arc<Mutex<std::fs::File>>,
    _guard: Arc<dyn Send + Sync>,
}
struct Chunk {
    bytes: Vec<u8>,
    _permit: OwnedSemaphorePermit,
}
impl AsRef<[u8]> for Chunk {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}
impl File {
    pub async fn open(
        path: PathBuf,
        write: bool,
        length: u64,
        guard: Arc<dyn Send + Sync>,
    ) -> ApiResult<Self> {
        tokio::task::spawn_blocking(move || {
            let mut options = std::fs::OpenOptions::new();
            options.read(!write).write(write).create_new(write);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options
                    .mode(0o600)
                    .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
            }
            let file = options.open(path)?;
            let stat = file.metadata()?;
            if !stat.is_file() || (!write && stat.len() != length) {
                return Err(std::io::Error::other("invalid artifact file"));
            }
            Ok(Self {
                file: Arc::new(Mutex::new(file)),
                _guard: guard,
            })
        })
        .await
        .map_err(|_| ApiError::unavailable())?
        .map_err(|_| ApiError::unavailable())
    }
    pub async fn write(&self, bytes: &[u8]) -> ApiResult<()> {
        if bytes.len() > CHUNK {
            return Err(ApiError::unavailable());
        }
        let bytes = bytes.to_vec();
        let file = self.clone();
        tokio::task::spawn_blocking(move || {
            use std::io::Write;
            let _guard = file._guard;
            file.file.lock().unwrap().write_all(&bytes)
        })
        .await
        .map_err(|_| ApiError::unavailable())?
        .map_err(|_| ApiError::unavailable())
    }
    pub async fn read(
        &self,
        size: usize,
        permit: OwnedSemaphorePermit,
    ) -> ApiResult<axum::body::Bytes> {
        if size > CHUNK {
            return Err(ApiError::unavailable());
        }
        let file = self.clone();
        tokio::task::spawn_blocking(move || {
            use std::io::Read;
            let _guard = file._guard;
            let mut bytes = vec![0; size];
            file.file.lock().unwrap().read_exact(&mut bytes)?;
            Ok::<_, std::io::Error>(axum::body::Bytes::from_owner(Chunk {
                bytes,
                _permit: permit,
            }))
        })
        .await
        .map_err(|_| ApiError::unavailable())?
        .map_err(|_| ApiError::unavailable())
    }
    pub async fn sync(&self) -> ApiResult<()> {
        let file = self.clone();
        tokio::task::spawn_blocking(move || {
            let _guard = file._guard;
            file.file.lock().unwrap().sync_all()
        })
        .await
        .map_err(|_| ApiError::unavailable())?
        .map_err(|_| ApiError::unavailable())
    }
}
impl Drop for UploadGuard {
    fn drop(&mut self) {
        self.store.abandon_artifact(self.id);
    }
}
pub(crate) fn path(directory: &Path, id: Uuid) -> PathBuf {
    directory.join(format!("{id}.blob"))
}

pub(crate) async fn directory(path: &Path) -> ApiResult<()> {
    match tokio::fs::create_dir(path).await {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(_) => return Err(ApiError::unavailable()),
    }
    let metadata = tokio::fs::symlink_metadata(path)
        .await
        .map_err(|_| ApiError::unavailable())?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(ApiError::unavailable());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tokio::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
            .await
            .map_err(|_| ApiError::unavailable())?;
    }
    Ok(())
}
pub(crate) async fn sync_directory(path: PathBuf) -> ApiResult<()> {
    #[cfg(unix)]
    {
        tokio::task::spawn_blocking(move || std::fs::File::open(path)?.sync_all())
            .await
            .map_err(|_| ApiError::unavailable())?
            .map_err(|_| ApiError::unavailable())?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn cancelled_file_job_retains_its_transfer_and_memory_reservation_until_io_finishes() {
        let temporary = tempfile::NamedTempFile::new().unwrap();
        let pool = Arc::new(Semaphore::new(CHUNK));
        let guard = Arc::new(pool.clone().try_acquire_many_owned(CHUNK as u32).unwrap());
        let weak = Arc::downgrade(&guard);
        let file = File {
            file: Arc::new(Mutex::new(temporary.reopen().unwrap())),
            _guard: guard,
        };
        let (locked, wait_locked) = std::sync::mpsc::channel();
        let (release, wait_release) = std::sync::mpsc::channel();
        let gate = file.file.clone();
        let blocker = std::thread::spawn(move || {
            let _lock = gate.lock().unwrap();
            locked.send(()).unwrap();
            wait_release.recv().unwrap();
        });
        wait_locked.recv().unwrap();
        let copy = file.clone();
        let request = tokio::spawn(async move { copy.write(&vec![42; CHUNK]).await });
        for _ in 0..100 {
            if weak.strong_count() >= 3 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert!(weak.strong_count() >= 3);
        request.abort();
        assert!(request.await.unwrap_err().is_cancelled());
        drop(file);
        assert!(weak.upgrade().is_some());
        assert_eq!(pool.available_permits(), 0);
        release.send(()).unwrap();
        blocker.join().unwrap();
        // The last owner drops the reservation after its strong count reaches zero, so wait
        // for the permits themselves rather than the weak reference alone.
        for _ in 0..100 {
            if weak.upgrade().is_none() && pool.available_permits() == CHUNK {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert!(weak.upgrade().is_none());
        assert_eq!(pool.available_permits(), CHUNK);
        assert_eq!(std::fs::read(temporary.path()).unwrap(), vec![42; CHUNK]);
    }
}
