//! Independent ZDO management-leave and pairing fixtures with a transmission audit.
use anyhow::{Result, bail};
use std::{io::Write, path::Path};

/// Append one line to a private audit file.
fn audit(path: Option<&Path>, line: std::fmt::Arguments<'_>) -> Result<()> {
    if let Some(path) = path {
        let mut options = std::fs::OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(path)?;
        writeln!(file, "{line}")?;
        file.sync_all()?;
    }
    Ok(())
}

/// The coordinator's own pairing window.
pub fn pairing(path: Option<&Path>, seconds: u8) -> Result<()> {
    audit(path, format_args!("pairing {seconds}"))
}

/// A Mgmt_Permit_Joining_req broadcast to all routers (0xFFFC).
pub fn pairing_broadcast(path: Option<&Path>, seconds: u8) -> Result<()> {
    audit(path, format_args!("broadcast {seconds}"))
}

/// A Mgmt_Permit_Joining_req unicast to one router, which answers success.
pub fn pairing_router(path: Option<&Path>, address: u16, seconds: u8) -> Result<()> {
    audit(path, format_args!("router {address:04x} {seconds}"))
}

/// A key the radio received for one joining device: `code N` for an install code of N bytes
/// with its CRC, `derived` for a key it hashed from one, `key` for a link key. The key
/// itself is never recorded.
#[allow(dead_code)] // deCONZ firmware takes no install codes.
pub fn install_code(path: Option<&Path>, ieee: u64, kind: &str) -> Result<()> {
    audit(path, format_args!("install code {ieee:016x} {kind}"))
}

/// The duration of a Mgmt_Permit_Joining_req payload, which must carry TC significance 1.
pub fn permit_payload(payload: &[u8]) -> Result<u8> {
    match payload {
        [seconds, 1] => Ok(*seconds),
        _ => bail!("invalid permit-joining payload"),
    }
}

pub fn leave(mode: &str, path: Option<&Path>, payload: &[u8]) -> Result<Option<u8>> {
    if payload.len() != 9
        || payload[..8] != 0x00124b0000000001u64.to_le_bytes()
        || payload[8] & 0x3f != 0
    {
        bail!("invalid management-leave payload");
    }
    audit(path, format_args!("leave {}", payload[8]))?;
    Ok(match mode {
        "drop" => None,
        "reject" => Some(0x84),
        _ => Some(0),
    })
}
