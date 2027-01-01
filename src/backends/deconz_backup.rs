//! deCONZ coordinator backup and restore through the serial protocol's network parameters
//! (dresden elektronik Serial Protocol V1.22): MAC address 0x01, PAN ID 0x05, network address
//! 0x07, NWK extended PAN ID 0x08, designed coordinator 0x09, channel mask 0x0A, APS extended
//! PAN ID 0x0B, trust-center address 0x0E, security mode 0x10, predefined PAN ID 0x15, network
//! key 0x18 (index 0), link key 0x19 (by partner address), current channel 0x1C, network update
//! ID 0x24 and NWK frame counter 0x27; a changed parameter takes effect when the network goes
//! offline and connects again. The parameter facts were checked against zigpy-deconz (7547a5e,
//! GPL-3.0, read only) and zigbee-herdsman's deCONZ adapter (4320ae9, MIT); the implementation
//! is original.
//!
//! A capture takes the network offline before it reads the frame counter, so the reading bounds
//! every counter the radio used; the next Start connects it again. The record carries no device
//! tables: the serial protocol exposes neither the firmware's neighbor and child tables nor
//! per-device link keys, so children rejoin with the network key after a restore, as after a
//! zigpy-deconz or zigbee-herdsman restore.
use super::deconz_formation::{CONNECTED, ENDPOINT, OFFLINE, Session, TC_LINK_KEY};
use crate::{
    config::NetworkConfig,
    coordinator_backup::{Backup, Hex, Key, Metadata, NetworkKey, StackSpecific},
    model::CoordinatorIdentity,
};
use age::secrecy::zeroize::Zeroizing;
use anyhow::{Context, Result, bail, ensure};
use tokio::time::Instant;

/// Added to the offline reading of the frame counter. The serial protocol does not say whether
/// parameter 0x27 reports the counter in use or the one the firmware last stored; 1,024 is the
/// allowance zeesm's other bounds keep for queued frames (zigbee-herdsman's deCONZ restore adds
/// 1,000).
pub const COUNTER_MARGIN: u32 = 1_024;
/// The network runs security level 5 (encryption with a 32-bit MIC) in security mode 3: no
/// master key, trust-center link key only.
const SECURITY_MODE: u8 = 3;

/// State of a radio as recovery admission needs it.
pub struct Inspection {
    pub coordinator_ieee: String,
    pub firmware: String,
    pub identity: Option<CoordinatorIdentity>,
    /// The firmware reports its NWK frame counter, which a restore must write.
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
        .map_err(|_| anyhow::anyhow!("invalid deCONZ address parameter"))?;
    bytes.reverse();
    Ok(Hex(bytes))
}
/// The configured APS extended PAN ID, or the network's own when the configuration leaves it to
/// the firmware (zero), as zigpy-deconz reads it; most significant byte first.
async fn extended(session: &Session) -> Result<Hex<8>> {
    let configured = session.value(0x0b, 8).await?;
    if configured != [0; 8] {
        return big(&configured);
    }
    big(&session.value(0x08, 8).await?)
}
async fn pan(session: &Session) -> Result<u16> {
    let raw = session.value(0x05, 2).await?;
    Ok(u16::from_le_bytes([raw[0], raw[1]]))
}
/// The NWK frame counter; firmware that does not report it cannot be backed up or restored.
async fn counter(session: &Session) -> Result<u32> {
    let raw = session
        .optional(0x27)
        .await?
        .context("the deCONZ firmware does not report its network frame counter")?;
    let raw: [u8; 4] = raw
        .try_into()
        .map_err(|_| anyhow::anyhow!("invalid deCONZ frame counter"))?;
    Ok(u32::from_le_bytes(raw))
}
fn identity(ieee: Hex<8>, extended: Hex<8>, pan_id: u16) -> CoordinatorIdentity {
    CoordinatorIdentity {
        coordinator_ieee: ieee.external(),
        extended_pan_id: extended.external(),
        pan_id,
    }
}

/// Reads the radio's state without changing it.
pub async fn inspect(config: &NetworkConfig, expires: Instant) -> Result<Inspection> {
    ensure!(config.backend == "deconz", "unsupported deCONZ backend");
    tokio::time::timeout_at(expires, async {
        let session = Session::open(config, expires).await?;
        let found = if session.blank {
            None
        } else {
            Some(identity(
                session.ieee,
                extended(&session).await?,
                pan(&session).await?,
            ))
        };
        let restorable = session.optional(0x27).await?.is_some_and(|v| v.len() == 4);
        Ok(Inspection {
            coordinator_ieee: session.ieee.external(),
            firmware: session.firmware.clone(),
            identity: found,
            restorable,
        })
    })
    .await
    .context("deCONZ inspection deadline elapsed")?
}

/// Captures the network the radio holds, which must be `expected`, and leaves it offline. The
/// returned record's network frame counter is the offline reading plus [`COUNTER_MARGIN`].
pub async fn capture_stopped(
    config: &NetworkConfig,
    expected: &CoordinatorIdentity,
    expires: Instant,
) -> Result<(Backup, String)> {
    ensure!(config.backend == "deconz", "unsupported deCONZ backend");
    tokio::time::timeout_at(expires, capture(config, expected, expires))
        .await
        .context("deCONZ backup deadline elapsed")?
}

async fn capture(
    config: &NetworkConfig,
    expected: &CoordinatorIdentity,
    expires: Instant,
) -> Result<(Backup, String)> {
    let session = Session::open(config, expires).await?;
    ensure!(!session.blank, "the coordinator holds no network");
    ensure!(
        session
            .ieee
            .external()
            .eq_ignore_ascii_case(&expected.coordinator_ieee),
        "backup coordinator identity changed"
    );
    ensure!(
        session.value(0x09, 1).await? == [1] && session.value(0x07, 2).await? == [0, 0],
        "radio is not its network's coordinator"
    );
    // Firmware may stop reporting the current channel once the network is offline.
    let running = session.settled().await? == CONNECTED;
    let reported = if running {
        Some(session.value(0x1c, 1).await?[0])
    } else {
        None
    };
    session.change_state(OFFLINE).await?;
    let first = counter(&session).await?;
    let pan_id = pan(&session).await?;
    let extended_pan_id = extended(&session).await?;
    ensure!(
        identity(session.ieee, extended_pan_id, pan_id) == *expected,
        "backup contents disagree with coordinator identity"
    );
    let channel = match reported {
        Some(channel) => channel,
        None => {
            let channel = session.value(0x1c, 1).await?[0];
            if (11..=26).contains(&channel) {
                channel
            } else {
                // zeesm's creation and restore write the channel alone as the channel mask.
                let raw = session.value(0x0a, 4).await?;
                let mask = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
                ensure!(
                    mask.count_ones() == 1,
                    "the offline coordinator reports no channel"
                );
                mask.trailing_zeros() as u8
            }
        }
    };
    ensure!((11..=26).contains(&channel), "invalid deCONZ channel");
    let nwk_update_id = session.value(0x24, 1).await?[0];
    let trust_center = session.value(0x0e, 8).await?;
    ensure!(
        trust_center == little(session.ieee),
        "the coordinator is not its network's trust center"
    );
    let link = Zeroizing::new(session.indexed(0x19, &trust_center).await?);
    ensure!(
        link.len() == 24 && link[..8] == trust_center[..],
        "invalid deCONZ trust-center link key"
    );
    // Other trust-center link keys have no place in the portable record.
    ensure!(
        link[8..] == TC_LINK_KEY[..],
        "the coordinator uses a trust-center link key other than the well-known one"
    );
    let key = Zeroizing::new(session.indexed(0x18, &[0]).await?);
    ensure!(key.len() == 17 && key[0] == 0, "invalid deCONZ network key");
    if !session.fixed_security_mode() {
        ensure!(
            session.value(0x10, 1).await? == [SECURITY_MODE],
            "the coordinator runs an unsupported security mode"
        );
    }
    let second = counter(&session).await?;
    ensure!(
        first == second,
        "the frame counter moved while the network was offline"
    );
    let frame_counter = first
        .checked_add(COUNTER_MARGIN)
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
        coordinator_ieee: session.ieee,
        pan_id: Hex(pan_id.to_be_bytes()),
        extended_pan_id,
        channel,
        // A deCONZ coordinator keeps its channel; the restore writes the channel alone.
        channel_mask: vec![channel],
        security_level: 5,
        nwk_update_id,
        network_key: NetworkKey {
            key: Key::from_bytes(&key[1..])?,
            // The serial protocol reads and writes the key at index 0 only, the firmware's
            // sequence 0.
            sequence_number: 0,
            frame_counter,
        },
        devices: vec![],
    };
    backup.validate()?;
    Ok((backup, session.firmware.clone()))
}

/// Gives a blank deCONZ radio the network's coordinator address through its MAC address
/// parameter, which zigpy-deconz and zigbee-herdsman also write when they restore a backup;
/// another write changes it again. Returns whether the address had to be written.
pub async fn adopt_address(config: &NetworkConfig, ieee: Hex<8>, expires: Instant) -> Result<bool> {
    ensure!(config.backend == "deconz", "unsupported deCONZ backend");
    tokio::time::timeout_at(expires, async {
        let session = Session::open(config, expires).await?;
        if session.ieee == ieee {
            return Ok(false);
        }
        ensure!(session.blank, "coordinator is not blank");
        session.set(0x01, &little(ieee)).await?;
        drop(session);
        let session = Session::open(config, expires).await?;
        ensure!(
            session.ieee == ieee,
            "the coordinator did not take the network's address"
        );
        Ok(true)
    })
    .await
    .context("deCONZ address deadline elapsed")?
}

/// What a deCONZ coordinator can take from a record, checked before anything is written.
pub fn writable(backup: &Backup) -> Result<()> {
    backup.validate()?;
    ensure!(
        backup.security_level == 5,
        "deCONZ coordinators run security level 5"
    );
    ensure!(
        backup.network_key.sequence_number == 0,
        "deCONZ firmware holds the network key at sequence 0 only"
    );
    ensure!(
        backup.devices.is_empty(),
        "deCONZ firmware takes no device records"
    );
    ensure!(
        backup.channel_mask == [backup.channel],
        "a deCONZ restore writes the channel alone as the channel mask"
    );
    let extensions = &backup.stack_specific;
    if extensions.zstack.is_some() || extensions.ezsp.is_some() || extensions.zhs.is_some() {
        bail!("the record carries another radio type's security extension");
    }
    Ok(())
}

/// Writes `backup` to the blank coordinator `config` names and returns its independent
/// readback, which leaves the network offline. `authorize` is checked before the first write.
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
    ensure!(config.backend == "deconz", "unsupported deCONZ backend");
    writable(backup)?;
    tokio::time::timeout_at(expires, async {
        {
            let session = Session::open(config, expires).await?;
            ensure!(session.blank, "coordinator is not blank");
            ensure!(
                session.ieee == backup.coordinator_ieee,
                "coordinator IEEE address differs from the backup"
            );
            counter(&session).await?;
            authorize().await?;
            // The counter goes first: firmware that refuses it leaves the radio as it was.
            session
                .set(0x27, &backup.network_key.frame_counter.to_le_bytes())
                .await?;
            let ieee = little(backup.coordinator_ieee);
            let extended = little(backup.extended_pan_id);
            let mut link_key = Zeroizing::new(ieee.to_vec());
            link_key.extend(TC_LINK_KEY);
            let mut writes = vec![
                (0x09, vec![1]),
                (0x07, vec![0, 0]),
                (0x0a, (1u32 << backup.channel).to_le_bytes().to_vec()),
                (0x15, vec![1]),
                (0x0b, extended.to_vec()),
                (0x24, vec![backup.nwk_update_id]),
                (0x0e, ieee.to_vec()),
            ];
            if !session.fixed_security_mode() {
                writes.push((0x10, vec![SECURITY_MODE]));
            }
            for (id, data) in writes {
                session.set(id, &data).await?;
            }
            session.set(0x19, &link_key).await?;
            let mut key = Zeroizing::new(vec![0]);
            key.extend(backup.network_key.key.bytes());
            session.set(0x18, &key).await?;
            if session
                .indexed(0x13, &[0])
                .await
                .ok()
                .is_none_or(|e| e.len() < 4 || e[..4] != ENDPOINT[..4])
            {
                session.set(0x13, &ENDPOINT).await?;
            }
            ensure!(
                session.settled().await? == OFFLINE,
                "coordinator became occupied during the restore"
            );
            // Until the PAN ID is written the radio stays blank, so an interrupted restore can
            // be written again.
            let pan_id = u16::from_be_bytes(backup.pan_id.0);
            session.set(0x05, &pan_id.to_le_bytes()).await?;
            // The written parameters take effect when the network connects.
            session.change_state(CONNECTED).await?;
            ensure!(
                session.value(0x1c, 1).await? == [backup.channel] && pan(&session).await? == pan_id,
                "the restored network did not start on the backup's channel and PAN ID"
            );
        }
        // The capture takes the network offline and reads its counter no earlier than this.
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
    .context("deCONZ restore deadline elapsed")?
}

#[cfg(test)]
mod tests {
    use super::*;
    fn record() -> Backup {
        Backup::from_bytes(
            br#"{"metadata":{"format":"zigpy/open-coordinator-backup","version":1,"source":"zeesm@test"},
            "coordinator_ieee":"00124b000000c0db","pan_id":"1a62","extended_pan_id":"00124b000000c0db",
            "channel":15,"channel_mask":[15],"security_level":5,"nwk_update_id":0,
            "network_key":{"key":"5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a","sequence_number":0,"frame_counter":4096},
            "devices":[]}"#,
        )
        .unwrap()
    }
    #[test]
    fn deconz_writer_takes_only_records_its_parameters_can_hold() {
        assert!(writable(&record()).is_ok());
        let mut sequence = record();
        sequence.network_key.sequence_number = 1;
        assert!(
            writable(&sequence)
                .unwrap_err()
                .to_string()
                .contains("sequence 0")
        );
        let mut mask = record();
        mask.channel_mask = vec![11, 15];
        assert!(writable(&mask).unwrap_err().to_string().contains("channel"));
        let mut level = record();
        level.security_level = 0;
        assert!(
            writable(&level)
                .unwrap_err()
                .to_string()
                .contains("level 5")
        );
        let mut devices = record();
        devices.devices = Backup::from_bytes(
            br#"{"metadata":{"format":"zigpy/open-coordinator-backup","version":1,"source":"zeesm@test"},
            "coordinator_ieee":"00124b000000c0db","pan_id":"1a62","extended_pan_id":"00124b000000c0db",
            "channel":15,"channel_mask":[15],"security_level":5,"nwk_update_id":0,
            "network_key":{"key":"5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a","sequence_number":0,"frame_counter":4096},
            "devices":[{"ieee_address":"00124b0000000001","nwk_address":"1234","is_child":false}]}"#,
        )
        .unwrap()
        .devices;
        assert!(
            writable(&devices)
                .unwrap_err()
                .to_string()
                .contains("device records")
        );
    }
}
