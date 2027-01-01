//! Bounded regular-file inputs; special files must not stall preparation.
use anyhow::{Result, ensure};
use std::{fs::File, io::Read, path::Path};

pub(crate) fn open(path: &Path, limit: u64, private: bool) -> Result<File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // Opening a FIFO to discover its type must not wait for another process.
        options.custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC);
    }
    #[cfg(not(unix))]
    ensure!(
        std::fs::metadata(path)?.is_file(),
        "input must be a regular file"
    );
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    ensure!(metadata.is_file(), "input must be a regular file");
    ensure!(metadata.len() <= limit, "input exceeds its byte limit");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        ensure!(
            !private || metadata.permissions().mode() & 0o077 == 0,
            "private input must be owner-only (0600)"
        );
    }
    #[cfg(not(unix))]
    let _ = private;
    Ok(file)
}
pub(crate) fn read(path: &Path, limit: usize, private: bool) -> Result<Vec<u8>> {
    let file = open(path, limit as u64, private)?;
    let mut value = vec![];
    file.take(limit as u64 + 1).read_to_end(&mut value)?;
    ensure!(value.len() <= limit, "input exceeds its byte limit");
    Ok(value)
}
