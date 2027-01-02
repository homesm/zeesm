//! Emulator-only durable security fixture. This is not a physical backend guarantee.
use anyhow::{Context, Result, ensure};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use std::{
    fs::{File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
};
use uuid::Uuid;
use zeesm::{backup_radio::SecretBytes, coordinator_backup::Backup};

#[path = "counter_floors.rs"]
mod counter_floors;
use counter_floors::Floors;

const LIMIT: u64 = zeesm::coordinator_backup::LIMIT as u64 + 1024;
const COUNTER_BLOCK: u32 = 256;
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Saved {
    schema_version: u8,
    network_id: Uuid,
    security: Backup,
    #[serde(default = "formed_default")]
    formed: bool,
    #[serde(default)]
    restored: bool,
    #[serde(default)]
    floors: Floors,
}
fn formed_default() -> bool {
    true
}
#[derive(Serialize)]
struct Record<'a> {
    schema_version: u8,
    network_id: Uuid,
    security: &'a Backup,
    formed: bool,
    restored: bool,
    floors: &'a Floors,
}
struct Store {
    path: PathBuf,
    network: Uuid,
    _lock: File,
}
pub struct Security {
    pub value: Backup,
    pub formed: bool,
    store: Option<Store>,
    reserved: u32,
    failed: bool,
    restored: bool,
    floors: Floors,
}
fn private_regular(file: &File) -> Result<()> {
    let m = file.metadata()?;
    ensure!(
        m.is_file() && m.len() <= LIMIT,
        "invalid security fixture file"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(
            m.uid() == unsafe { libc::geteuid() } && m.mode() & 0o077 == 0,
            "security fixture must be privately owned"
        );
    }
    Ok(())
}
fn options() -> OpenOptions {
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC);
    }
    options
}
impl Store {
    fn open(path: &Path, network: Uuid) -> Result<Self> {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .context("security state needs an explicit parent directory")?;
        let meta = std::fs::symlink_metadata(parent)?;
        ensure!(
            meta.is_dir() && !meta.file_type().is_symlink(),
            "invalid security fixture directory"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            ensure!(
                meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o077 == 0,
                "security fixture directory must be privately owned"
            );
        }
        let mut lock_path = path.as_os_str().to_owned();
        lock_path.push(".lock");
        let lock = options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(Path::new(&lock_path))?;
        private_regular(&lock)?;
        lock.try_lock_exclusive()
            .context("security fixture already owned")?;
        let store = Self {
            path: path.into(),
            network,
            _lock: lock,
        };
        // One bounded pending file. Before rename no counter from it can have been used.
        match options().read(true).open(store.pending()) {
            Ok(file) => {
                private_regular(&file)?;
                drop(file);
                std::fs::remove_file(store.pending())?;
                #[cfg(unix)]
                File::open(parent)?.sync_all()?;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        Ok(store)
    }
    fn pending(&self) -> PathBuf {
        let mut path = self.path.as_os_str().to_owned();
        path.push(".pending");
        PathBuf::from(path)
    }
    fn read(&self) -> Result<Option<Saved>> {
        let file = match options().read(true).open(&self.path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        private_regular(&file)?;
        let mut bytes = SecretBytes::default();
        // SecretBytes has its own stricter 4 MiB bound, including envelope overhead.
        std::io::copy(&mut file.take(LIMIT + 1), &mut bytes)?;
        let saved: Saved = serde_json::from_slice(bytes.bytes())
            .map_err(|_| anyhow::anyhow!("invalid security fixture records"))?;
        ensure!(
            saved.schema_version == 1 && saved.network_id == self.network,
            "security fixture identity mismatch"
        );
        saved.security.validate()?;
        saved.floors.validate()?;
        Ok(Some(saved))
    }
    fn save(&self, value: &Backup, formed: bool, restored: bool, floors: &Floors) -> Result<()> {
        #[cfg(unix)]
        let parent = self.path.parent().unwrap();
        let temporary = self.pending();
        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(&self.0);
            }
        }
        let mut file = options().write(true).create_new(true).open(&temporary)?;
        let _cleanup = Cleanup(temporary.clone());
        // Serialize to one erased, bounded buffer; fixture state is small and off the daemon path.
        let mut bytes = SecretBytes::default();
        serde_json::to_writer(
            &mut bytes,
            &Record {
                schema_version: 1,
                network_id: self.network,
                security: value,
                formed,
                restored,
                floors,
            },
        )?;
        file.write_all(bytes.bytes())?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temporary, &self.path)?;
        #[cfg(unix)]
        File::open(parent)?.sync_all()?;
        Ok(())
    }
}
impl Security {
    pub fn open(path: Option<&Path>, network: Uuid, initial: Backup) -> Result<Self> {
        Self::open_with_mode(path, network, initial, false)
    }
    pub fn open_with_mode(
        path: Option<&Path>,
        network: Uuid,
        initial: Backup,
        blank: bool,
    ) -> Result<Self> {
        initial.validate()?;
        let mut formed = !blank;
        let mut restored = false;
        let mut floors = Floors::default();
        let store = path.map(|path| Store::open(path, network)).transpose()?;
        let value = if let Some(store) = &store {
            if let Some(saved) = store.read()? {
                formed = saved.formed;
                restored = saved.restored;
                floors = saved.floors;
                let saved = saved.security;
                ensure!(
                    (saved.coordinator_ieee == initial.coordinator_ieee
                        && (restored
                            || (saved.identity() == initial.identity()
                                && saved.channel == initial.channel
                                && saved.channel_mask == initial.channel_mask)))
                        && saved.security_level == initial.security_level
                        && saved.metadata.source == initial.metadata.source
                        && saved.stack_specific.zstack.is_none()
                        && saved.stack_specific.ezsp.is_none()
                        && saved.devices.iter().all(|d| d.link_key.is_some())
                        && saved
                            .devices
                            .iter()
                            .map(|d| d.ieee_address)
                            .collect::<std::collections::BTreeSet<_>>()
                            == initial.devices.iter().map(|d| d.ieee_address).collect(),
                    "security fixture network/device inventory mismatch"
                );
                saved
            } else {
                store.save(&initial, formed, false, &floors)?;
                initial
            }
        } else {
            initial
        };
        let reserved = value.network_key.frame_counter;
        Ok(Self {
            value,
            formed,
            store,
            reserved,
            failed: false,
            restored,
            floors,
        })
    }
    pub fn check(&self) -> Result<()> {
        ensure!(
            !self.failed,
            "security fixture requires recovery after persistence failure"
        );
        Ok(())
    }
    pub fn next_counter(&mut self) -> Result<()> {
        ensure!(
            !self.failed && self.formed,
            "security fixture requires recovery after persistence failure"
        );
        let current = self.value.network_key.frame_counter;
        let next = current
            .checked_add(1)
            .context("emulated security counter exhausted")?;
        if let Some(store) = &self.store
            && next > self.reserved
        {
            let reserved = current.saturating_add(COUNTER_BLOCK);
            self.value.network_key.frame_counter = reserved;
            let result = store.save(&self.value, true, self.restored, &self.floors);
            self.value.network_key.frame_counter = current;
            if let Err(error) = result {
                self.failed = true;
                return Err(error);
            }
            self.reserved = reserved;
        }
        self.value.network_key.frame_counter = next;
        Ok(())
    }
    /// Move the formed network to another channel with the next NWK update ID; persisted
    /// before it is visible, like a stack writing its NIB.
    #[cfg_attr(test, allow(dead_code))] // Used by the emulator binary, not the security test.
    pub fn change_channel(&mut self, channel: u8) -> Result<u8> {
        ensure!(
            !self.failed && self.formed && (11..=26).contains(&channel),
            "channel change requires a formed emulator network"
        );
        // Secret-bearing state is not cloned; restore the previous fields on failure.
        let previous = (
            self.value.channel,
            std::mem::replace(&mut self.value.channel_mask, vec![channel]),
            self.value.nwk_update_id,
        );
        self.value.channel = channel;
        self.value.nwk_update_id = previous.2.wrapping_add(1);
        if let Some(store) = &self.store
            && let Err(error) = store.save(&self.value, true, self.restored, &self.floors)
        {
            (
                self.value.channel,
                self.value.channel_mask,
                self.value.nwk_update_id,
            ) = previous;
            self.failed = true;
            return Err(error);
        }
        Ok(self.value.nwk_update_id)
    }
    pub fn restore(&mut self, network: Uuid, mut next: Backup) -> Result<()> {
        ensure!(
            !network.is_nil() && !self.failed,
            "security fixture persistence failure requires recovery"
        );
        next.validate()?;
        ensure!(
            next.coordinator_ieee == self.value.coordinator_ieee
                && next.security_level == 5
                && next.stack_specific.zstack.is_none()
                && next.stack_specific.ezsp.is_none()
                && next.devices.iter().all(|d| d.link_key.is_some()),
            "incompatible emulator security state"
        );
        let mut floors = self.floors.clone();
        if self.formed {
            floors.record(&self.value, self.reserved)?;
        }
        floors.advance(&mut next, COUNTER_BLOCK)?;
        next.metadata.source = "zeesm-emulator@1".into();
        if let Some(store) = &mut self.store {
            let previous = store.network;
            store.network = network;
            if let Err(error) = store.save(&next, true, true, &floors) {
                store.network = previous;
                self.failed = true;
                return Err(error);
            }
        }
        self.reserved = next.network_key.frame_counter;
        self.value = next;
        self.formed = true;
        self.restored = true;
        self.floors = floors;
        Ok(())
    }
    pub fn snapshot(&mut self) -> Result<SecretBytes> {
        ensure!(
            !self.failed && self.formed,
            "security fixture requires recovery after persistence failure"
        );
        let current = self.value.network_key.frame_counter;
        self.value.network_key.frame_counter = current.max(self.reserved);
        let mut bytes = SecretBytes::default();
        let result = serde_json::to_writer(&mut bytes, &self.value);
        self.value.network_key.frame_counter = current;
        result?;
        Ok(bytes)
    }
}
