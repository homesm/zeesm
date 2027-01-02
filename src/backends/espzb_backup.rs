//! ESPZB coordinator backup and restore through the espzb NCP protocol 1.x
//! (espzb-ncp a33545c, `docs/PROTOCOL.md`): PAN ID, extended PAN ID, primary
//! channel set, current channel, update ID, trust-center address and global link key, long
//! address, and EXT_NWK_KEY_INFO_GET for the network key, its sequence number and the live NWK
//! frame counter; the setters behind capability bit 0 (BACKUP_RESTORE: long address, frame
//! counter, update ID) and bit 7 (KEY_SEQ) restore them before NETWORK_FORM. The protocol's own
//! host restore (§8) writes the frame counter 2,500 above a backup's; the implementation is
//! original.
//!
//! A capture reads the live counter, then reboots the NCP with EXT_RESET, after which it waits
//! in NOT_STARTED for a host: the network is off the air until the next Start. The record's
//! frame counter is the reading plus one counter per started millisecond until the reboot was
//! confirmed, plus the protocol's 2,500. The NCP exposes no neighbor, child or key tables, so the
//! record carries no devices; children rejoin with the network key after a restore.
use super::{espzb_formation::Session, espzb_link::Link};
use crate::{
    config::NetworkConfig,
    coordinator_backup::{Backup, Hex, Key, Metadata, NetworkKey, StackSpecific},
    coordinator_import::ESPZB_COUNTER_MARGIN,
    model::CoordinatorIdentity,
};
use age::secrecy::zeroize::Zeroizing;
use anyhow::{Context, Result, bail, ensure};
use std::time::Duration;
use tokio::time::Instant;

/// Capability bit 0: the long-address, frame-counter and update-ID setters work.
const BACKUP_RESTORE: u32 = 1;
/// Capability bit 7: the network key sequence can be set before formation.
const KEY_SEQUENCE: u32 = 1 << 7;
/// NETWORK_STATE of an NCP that rebooted and waits for NETWORK_START.
const NOT_STARTED: u8 = 0x10;
/// The Zigbee Alliance's well-known trust-center link key.
const WELL_KNOWN_LINK_KEY: &[u8; 16] = b"ZigBeeAlliance09";

/// State of a radio as recovery admission needs it.
pub struct Inspection {
    pub coordinator_ieee: String,
    pub firmware: String,
    pub identity: Option<CoordinatorIdentity>,
    /// The NCP's backup-restore setters work.
    pub restorable: bool,
}

fn little(value: Hex<8>) -> [u8; 8] {
    let mut bytes = value.0;
    bytes.reverse();
    bytes
}
fn big(value: &[u8]) -> Result<Hex<8>> {
    let mut bytes: [u8; 8] = value
        .try_into()
        .map_err(|_| anyhow::anyhow!("invalid ESPZB address"))?;
    bytes.reverse();
    Ok(Hex(bytes))
}
async fn pan(session: &Session) -> Result<u16> {
    let raw: [u8; 2] = session
        .get(0xb, vec![])
        .await?
        .try_into()
        .map_err(|_| anyhow::anyhow!("invalid ESPZB PAN ID"))?;
    Ok(u16::from_le_bytes(raw))
}
/// The network's extended PAN ID (most significant byte first) and PAN ID.
async fn network(session: &Session) -> Result<(Hex<8>, u16)> {
    Ok((big(&session.get(0xd, vec![]).await?)?, pan(session).await?))
}
fn identity(ieee: Hex<8>, (extended, pan_id): (Hex<8>, u16)) -> CoordinatorIdentity {
    CoordinatorIdentity {
        coordinator_ieee: ieee.external(),
        extended_pan_id: extended.external(),
        pan_id,
    }
}

/// Reboots the NCP and waits until it answers again from NOT_STARTED, with its network off the
/// air. Returns when the reboot was confirmed.
///
/// The NCP reboots shortly after its answer. A serial NCP announces its boot, but a TCP one
/// resets without closing the connection, which then stays open and silent; neither tells when
/// the reboot happened. So the session closes at once and new connections ask for the state
/// until it is NOT_STARTED: the stack ran when the reset was asked, so only the rebooted NCP
/// answers that.
async fn reboot(config: &NetworkConfig, session: Session, expires: Instant) -> Result<Instant> {
    session.get(0xe01, vec![0]).await?;
    drop(session);
    // A rebooting NCP refuses connections for a moment, an Ethernet one until its link and
    // address are back; the last failure is the error when it never answers from NOT_STARTED.
    let mut failure: Option<anyhow::Error> = None;
    loop {
        if Instant::now() >= expires {
            return Err(failure
                .unwrap_or_else(|| anyhow::anyhow!("no connection was attempted"))
                .context("the ESPZB coordinator did not answer after its reboot"));
        }
        let link = match crate::transport::connect(config).await {
            Ok(stream) => Link::open(stream).await,
            Err(error) => Err(error),
        };
        match link {
            Ok(link) => {
                let state = link
                    .successful(2, vec![], expires.min(super::aps::deadline()))
                    .await;
                let confirmed = Instant::now();
                link.close();
                match state {
                    Ok(state) if state.first() == Some(&NOT_STARTED) => return Ok(confirmed),
                    // Asked before the reboot, the NCP still runs its network.
                    Ok(state) => {
                        failure = Some(anyhow::anyhow!(
                            "the ESPZB coordinator did not stop its network (state {:?})",
                            state.first()
                        ))
                    }
                    Err(error) => failure = Some(error),
                }
            }
            Err(error) => failure = Some(error),
        }
        tokio::time::sleep(Duration::from_millis(100)).await
    }
}

/// Reads the radio's state. A network the NCP had not started is put off the air again.
pub async fn inspect(config: &NetworkConfig, expires: Instant) -> Result<Inspection> {
    ensure!(config.backend == "espzb", "unsupported ESPZB backend");
    tokio::time::timeout_at(expires, async {
        let session = Session::connect(config, expires, false).await?;
        let restorable = session.capabilities() & (BACKUP_RESTORE | KEY_SEQUENCE)
            == BACKUP_RESTORE | KEY_SEQUENCE;
        let coordinator_ieee = session.ieee.external();
        let firmware = session.firmware.clone();
        let found = if session.blank {
            None
        } else {
            Some(identity(session.ieee, network(&session).await?))
        };
        // Reading the network needed the stack started; one that waited for a host waits again.
        if found.is_some() && session.started_here {
            reboot(config, session, expires).await?;
        }
        Ok(Inspection {
            coordinator_ieee,
            firmware,
            identity: found,
            restorable,
        })
    })
    .await
    .context("ESPZB inspection deadline elapsed")?
}

/// Captures the network the NCP holds, which must be `expected`, and reboots the NCP so that
/// the network stays off the air until the next Start.
pub async fn capture_stopped(
    config: &NetworkConfig,
    expected: &CoordinatorIdentity,
    expires: Instant,
) -> Result<(Backup, String)> {
    ensure!(config.backend == "espzb", "unsupported ESPZB backend");
    tokio::time::timeout_at(expires, capture(config, expected, expires))
        .await
        .context("ESPZB backup deadline elapsed")?
}

async fn capture(
    config: &NetworkConfig,
    expected: &CoordinatorIdentity,
    expires: Instant,
) -> Result<(Backup, String)> {
    let session = Session::connect(config, expires, false).await?;
    ensure!(!session.blank, "the coordinator holds no network");
    ensure!(
        session.get(0x1b, vec![]).await? == [0] && session.get(0x1d, vec![]).await? == [0, 0],
        "radio is not its network's coordinator"
    );
    let (extended_pan_id, pan_id) = network(&session).await?;
    ensure!(
        identity(session.ieee, (extended_pan_id, pan_id)) == *expected,
        "backup contents disagree with coordinator identity"
    );
    let channel = *session
        .get(0x13, vec![])
        .await?
        .first()
        .context("missing ESPZB channel")?;
    ensure!((11..=26).contains(&channel), "invalid ESPZB channel");
    let nwk_update_id = *session
        .get(0x23, vec![])
        .await?
        .first()
        .context("missing ESPZB update ID")?;
    ensure!(
        session.get(0x25, vec![]).await? == little(session.ieee),
        "the coordinator is not its network's trust center"
    );
    let link_key = Zeroizing::new(session.get(0x27, vec![]).await?);
    // Other trust-center link keys have no place in the portable record.
    ensure!(
        link_key.as_slice() == WELL_KNOWN_LINK_KEY,
        "the coordinator uses a trust-center link key other than the well-known one"
    );
    // Counters used after this reading are bounded by the time until the reboot is confirmed.
    let read = Instant::now();
    let info = Zeroizing::new(session.get(0xe20, vec![]).await?);
    ensure!(info.len() == 21, "invalid ESPZB network key information");
    let key = Key::from_bytes(&info[..16])?;
    let sequence_number = info[16];
    let reading = u32::from_le_bytes([info[17], info[18], info[19], info[20]]);
    let firmware = session.firmware.clone();
    let ieee = session.ieee;
    let confirmed = reboot(config, session, expires).await?;
    let window = confirmed.saturating_duration_since(read);
    let elapsed = u32::try_from(window.as_millis().saturating_add(1))
        .context("the capture window is too long")?;
    let frame_counter = reading
        .checked_add(elapsed)
        .and_then(|v| v.checked_add(ESPZB_COUNTER_MARGIN))
        .filter(|v| *v < u32::MAX)
        .context("the network frame counter is at the end of its range")?;
    let backup = Backup {
        metadata: Metadata {
            format: "zigpy/open-coordinator-backup".into(),
            version: 1,
            source: format!("zeesm@{}", env!("CARGO_PKG_VERSION")),
            internal: None,
        },
        stack_specific: StackSpecific::default(),
        coordinator_ieee: ieee,
        pan_id: Hex(pan_id.to_be_bytes()),
        extended_pan_id,
        channel,
        // The restore writes the channel alone as the primary channel set.
        channel_mask: vec![channel],
        security_level: 5,
        nwk_update_id,
        network_key: NetworkKey {
            key,
            sequence_number,
            frame_counter,
        },
        devices: vec![],
    };
    backup.validate()?;
    Ok((backup, firmware))
}

/// Gives a blank ESPZB NCP the network's coordinator address with LONG_ADDRESS_SET, which the
/// protocol's restore uses; another write changes it again. Returns whether the address had to
/// be written.
pub async fn adopt_address(config: &NetworkConfig, ieee: Hex<8>, expires: Instant) -> Result<bool> {
    ensure!(config.backend == "espzb", "unsupported ESPZB backend");
    tokio::time::timeout_at(expires, async {
        let session = Session::open(config, expires).await?;
        if session.ieee == ieee {
            return Ok(false);
        }
        ensure!(session.blank, "coordinator is not blank");
        ensure!(
            session.capabilities() & BACKUP_RESTORE != 0,
            "the ESPZB firmware cannot change its address"
        );
        session.get(0x20, little(ieee).to_vec()).await?;
        drop(session);
        let session = Session::open(config, expires).await?;
        ensure!(
            session.ieee == ieee,
            "the coordinator did not take the network's address"
        );
        Ok(true)
    })
    .await
    .context("ESPZB address deadline elapsed")?
}

/// What an ESPZB coordinator can take from a record, checked before anything is written.
pub fn writable(backup: &Backup) -> Result<()> {
    backup.validate()?;
    ensure!(
        backup.security_level == 5,
        "ESPZB coordinators run security level 5"
    );
    ensure!(
        backup.devices.is_empty(),
        "the ESPZB NCP takes no device records"
    );
    ensure!(
        backup.channel_mask == [backup.channel],
        "an ESPZB restore writes the channel alone as the primary channel set"
    );
    let extensions = &backup.stack_specific;
    if extensions.zstack.is_some() || extensions.ezsp.is_some() || extensions.zhs.is_some() {
        bail!("the record carries another radio type's security extension");
    }
    Ok(())
}

/// Writes `backup` to the blank NCP `config` names and returns its independent readback, which
/// reboots it. `authorize` is checked before the first write.
pub async fn write<F, Fut>(
    config: &NetworkConfig,
    backup: &Backup,
    expires: Instant,
    authorize: F,
) -> Result<Backup>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<()>>,
{
    ensure!(config.backend == "espzb", "unsupported ESPZB backend");
    writable(backup)?;
    tokio::time::timeout_at(expires, async {
        {
            let session = Session::open(config, expires).await?;
            ensure!(session.blank, "coordinator is not blank");
            ensure!(
                session.capabilities() & (BACKUP_RESTORE | KEY_SEQUENCE)
                    == BACKUP_RESTORE | KEY_SEQUENCE,
                "the ESPZB firmware cannot take a restore"
            );
            ensure!(
                session.ieee == backup.coordinator_ieee,
                "coordinator IEEE address differs from the backup"
            );
            authorize().await?;
            let ieee = little(backup.coordinator_ieee);
            let extended = little(backup.extended_pan_id);
            let pan_id = u16::from_be_bytes(backup.pan_id.0);
            for (id, data) in [
                (0xc, pan_id.to_le_bytes().to_vec()),
                (0xe, extended.to_vec()),
                (0x10, (1u32 << backup.channel).to_le_bytes().to_vec()),
                (0x12, vec![0; 4]),
                (0x26, ieee.to_vec()),
                (0xe21, vec![backup.network_key.sequence_number]),
                (0xe13, vec![0, 1, 0]),
                (0x24, vec![backup.nwk_update_id]),
                (
                    0x1a,
                    backup.network_key.frame_counter.to_le_bytes().to_vec(),
                ),
                (0x28, WELL_KNOWN_LINK_KEY.to_vec()),
            ] {
                session.get(id, data).await?;
            }
            session
                .get(0x18, backup.network_key.key.bytes().to_vec())
                .await?;
            ensure!(
                session.get(2, vec![]).await? == [0, 1],
                "coordinator became occupied during the restore"
            );
            session.get(4, vec![0, 32, 0, 0, 0, 0, 0]).await?;
            ensure!(
                session.settled().await? == [2, 0],
                "the restored network did not form"
            );
            let info = Zeroizing::new(session.get(0xe20, vec![]).await?);
            use subtle::ConstantTimeEq;
            ensure!(
                session.get(0x13, vec![]).await? == [backup.channel]
                    && pan(&session).await? == pan_id
                    && info.len() == 21
                    && bool::from(info[..16].ct_eq(backup.network_key.key.bytes()))
                    && info[16] == backup.network_key.sequence_number,
                "the restored network differs from the backup"
            );
            session.get(5, vec![0]).await?;
        }
        // The capture reads the live counter no earlier than this and reboots the NCP.
        let read_at = Instant::now();
        let (actual, _) = capture(config, &backup.identity(), expires).await?;
        if !crate::backup_radio::restored_matches(backup, &actual) {
            let counter = actual.network_key.frame_counter;
            return Err(
                anyhow::anyhow!("restored coordinator readback differs from the backup")
                    .context(crate::backup_radio::Readback::of(&actual, counter, read_at)),
            );
        }
        Ok(actual)
    })
    .await
    .context("ESPZB restore deadline elapsed")?
}

#[cfg(test)]
mod tests {
    use super::*;
    fn record(sequence: u8, mask: &str, level: u8) -> Backup {
        Backup::from_bytes(format!(r#"{{"metadata":{{"format":"zigpy/open-coordinator-backup","version":1,"source":"zeesm@test"}},
            "coordinator_ieee":"7cdfa1fffe5a31c0","pan_id":"1a62","extended_pan_id":"00124b000000c0db",
            "channel":15,"channel_mask":{mask},"security_level":{level},"nwk_update_id":0,
            "network_key":{{"key":"5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a","sequence_number":{sequence},"frame_counter":4096}},
            "devices":[]}}"#).as_bytes())
        .unwrap()
    }
    #[test]
    fn espzb_writer_takes_any_key_sequence_but_one_channel_and_level_five() {
        assert!(writable(&record(3, "[15]", 5)).is_ok());
        assert!(
            writable(&record(0, "[11,15]", 5))
                .unwrap_err()
                .to_string()
                .contains("channel")
        );
        assert!(
            writable(&record(0, "[15]", 0))
                .unwrap_err()
                .to_string()
                .contains("level 5")
        );
    }
}
