//! One process at a time uses a data directory: the daemon, or a command that changes what a
//! stopped daemon left there.
use anyhow::{Context, Result};
use std::path::Path;

/// Hold a data directory for this process, as long as the returned file is open.
pub fn lock(directory: &Path) -> Result<std::fs::File> {
    use fs2::FileExt;
    std::fs::create_dir_all(directory)?;
    let mut options = std::fs::OpenOptions::new();
    options.create(true).truncate(false).write(true);
    // Root commands work on the service account's directory: never follow a link planted there.
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let lock = options.open(directory.join("daemon.lock"))?;
    lock.try_lock_exclusive()
        .context("another zeesm process uses this data directory; stop it first")?;
    // A lock file a root command creates must stay usable by the service account.
    #[cfg(unix)]
    give_to_owner(&lock, directory)?;
    Ok(lock)
}
/// Give a file this process made in `directory` to the directory's owner, when a root command
/// made it.
#[cfg(unix)]
pub(crate) fn give_to_owner(file: &std::fs::File, directory: &Path) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    let (owner, now) = (std::fs::metadata(directory)?, file.metadata()?);
    if (owner.uid(), owner.gid()) != (now.uid(), now.gid()) {
        std::os::unix::fs::fchown(file, Some(owner.uid()), Some(owner.gid()))?;
    }
    Ok(())
}
