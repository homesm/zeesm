//! Bounded emulator restore transaction. A disconnected upload has no radio effect.
use anyhow::{Result, ensure};
use sha2::{Digest, Sha256};
use std::{
    io::Write,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};
use uuid::Uuid;
use zeesm::backup_radio::SecretBytes;
#[derive(Default)]
pub struct Ownership {
    pub restoring: Arc<AtomicBool>,
    pub ordinary: Arc<AtomicUsize>,
}
pub struct Ordinary(Arc<AtomicUsize>);
impl Ordinary {
    // Called under the emulator state mutex, also held when restore is admitted.
    pub fn acquire(owners: &Ownership) -> Result<Self> {
        ensure!(
            !owners.restoring.load(Ordering::Acquire),
            "coordinator restore in progress"
        );
        owners.ordinary.fetch_add(1, Ordering::AcqRel);
        Ok(Self(owners.ordinary.clone()))
    }
}
impl Drop for Ordinary {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}
pub struct Transfer {
    pub network: Uuid,
    length: usize,
    sha256: String,
    bytes: SecretBytes,
    owner: Arc<AtomicBool>,
    pub deadline: tokio::time::Instant,
}
impl Transfer {
    pub fn begin(owners: &Ownership, network: Uuid, length: usize, sha256: String) -> Result<Self> {
        ensure!(
            !network.is_nil()
                && (1..=zeesm::coordinator_backup::LIMIT).contains(&length)
                && sha256.len() == 64
                && sha256
                    .bytes()
                    .all(|v| v.is_ascii_digit() || (b'a'..=b'f').contains(&v)),
            "invalid restore bounds/digest"
        );
        ensure!(
            owners.ordinary.load(Ordering::Acquire) == 0
                && !owners.restoring.swap(true, Ordering::AcqRel),
            "coordinator is owned by another session"
        );
        Ok(Self {
            network,
            length,
            sha256,
            bytes: SecretBytes::default(),
            owner: owners.restoring.clone(),
            deadline: tokio::time::Instant::now() + std::time::Duration::from_secs(30),
        })
    }
    pub fn append(&mut self, offset: usize, bytes: &[u8]) -> Result<usize> {
        ensure!(
            offset == self.bytes.bytes().len()
                && !bytes.is_empty()
                && bytes.len() <= zeesm::backup_radio::CHUNK
                && offset
                    .checked_add(bytes.len())
                    .is_some_and(|n| n <= self.length),
            "invalid restore page"
        );
        self.bytes.write_all(bytes)?;
        Ok(self.bytes.bytes().len())
    }
    pub fn complete(&self) -> Result<zeesm::coordinator_backup::Backup> {
        ensure!(
            self.bytes.bytes().len() == self.length
                && hex::encode(Sha256::digest(self.bytes.bytes())) == self.sha256,
            "incomplete or corrupted restore payload"
        );
        self.bytes.parse()
    }
    pub fn len(&self) -> usize {
        self.bytes.bytes().len()
    }
}
impl Drop for Transfer {
    fn drop(&mut self) {
        self.owner.store(false, Ordering::Release);
    }
}
