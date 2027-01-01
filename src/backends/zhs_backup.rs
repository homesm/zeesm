//! zhs coordinator backup and restore. The host holds the whole network, so a capture is the
//! host's durable record in the portable coordinator format plus its `zhs` extension, and a
//! restore writes that record for this network on this host. The radio co-processor holds
//! no network; it is only identified, to know which radio serves the network.
//!
//! Counter rule: the host reserves outgoing counters durably before using any, so the
//! record's reservation bounds every NWK and APS frame counter the network used. A capture
//! taken while the network is stopped is therefore an exact bound and needs no margin; a
//! restore writes it unchanged and the next start reserves above it.
use super::{
    zhs::{Setup, connect},
    zhs_state::{self, Record},
};
use crate::{
    backup_radio::Inspection,
    config::NetworkConfig,
    coordinator_backup::{
        Backup, Device as Portable, Hex, Key, LinkKey, Metadata, NetworkKey, StackSpecific, Zhs,
        ZhsChannelChange, ZhsDevice, ZhsKeyUpdate, ZhsPanChange, ZhsPreviousKey,
    },
    model::CoordinatorIdentity,
};
use anyhow::{Context, Result, bail, ensure};
use std::collections::BTreeMap;
use tokio::time::Instant;
use zigbee_host_stack::{
    ChannelChange, Device, KeyUpdate, Network, PanChange, PreviousKey, State, Unaddressed, rcp,
};

/// Zigbee security level 5: encryption and a 32-bit message integrity code.
const SECURITY_LEVEL: u8 = 5;
/// Devices a restored record may hold: the portable format's own bound.
const DEVICES: usize = 1000;

fn text(value: u64) -> String {
    format!("0x{value:016x}")
}
fn key(bytes: &[u8; 16]) -> Result<Key> {
    Key::from_bytes(bytes)
}

/// The record in the portable coordinator format with its host-stack extension.
pub fn portable(record: &Record) -> Result<Backup> {
    let state = &record.state;
    let n = &state.network;
    let link_key = |k: Option<[u8; 16]>| {
        k.map(|k| -> Result<LinkKey> {
            Ok(LinkKey {
                key: key(&k)?,
                // The host checks no APS frame counter per key; NWK freshness is in the
                // extension.
                rx_counter: 0,
                tx_counter: state.counter_reserved,
            })
        })
        .transpose()
    };
    let mut devices = state
        .devices
        .iter()
        .map(|d| {
            Ok(Portable {
                ieee_address: Hex(d.ieee.to_be_bytes()),
                nwk_address: Some(Hex(d.short.to_be_bytes())),
                is_child: d.child,
                link_key: link_key(d.link_key)?,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    // A device held without its address goes out without one, as it came in.
    for u in &state.unaddressed {
        devices.push(Portable {
            ieee_address: Hex(u.ieee.to_be_bytes()),
            nwk_address: None,
            is_child: false,
            link_key: link_key(u.link_key)?,
        });
    }
    let mut details = state
        .devices
        .iter()
        .map(|d| {
            Ok(ZhsDevice {
                ieee_address: Hex(d.ieee.to_be_bytes()),
                capability: d.capability,
                negotiated: d.negotiated,
                authentication_token: d.token.as_ref().map(key).transpose()?,
                incoming_counter: state.incoming.get(&d.ieee).copied(),
                next_key_counter: state
                    .key_update
                    .as_ref()
                    .and_then(|u| u.incoming.get(&d.ieee).copied()),
                previous_key_counter: state
                    .previous_key
                    .as_ref()
                    .and_then(|p| p.incoming.get(&d.ieee).copied()),
                timeout: d.timeout,
                virtual_device: d.virtual_device,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    for u in &state.unaddressed {
        details.push(ZhsDevice {
            ieee_address: Hex(u.ieee.to_be_bytes()),
            capability: u.capability,
            negotiated: u.negotiated,
            authentication_token: u.token.as_ref().map(key).transpose()?,
            incoming_counter: None,
            next_key_counter: None,
            previous_key_counter: None,
            timeout: None,
            virtual_device: false,
        });
    }
    let extension = Zhs {
        tc_link_key: key(&n.tc_link_key)?,
        aps_next: state.aps_next,
        radio: record.radio.map(|r| Hex(r.to_be_bytes())),
        channel_change: state.channel_change.map(|c| ZhsChannelChange {
            channel: c.channel,
            update_id: c.update_id,
        }),
        pan_change: state.pan_change.map(|c| ZhsPanChange {
            pan_id: c.pan_id,
            update_id: c.update_id,
        }),
        key_update: state
            .key_update
            .as_ref()
            .map(|u| -> Result<ZhsKeyUpdate> {
                Ok(ZhsKeyUpdate {
                    key: key(&u.key)?,
                    sequence_number: u.sequence,
                    switching: u.switching,
                })
            })
            .transpose()?,
        previous_key: state
            .previous_key
            .as_ref()
            .map(|p| -> Result<ZhsPreviousKey> {
                Ok(ZhsPreviousKey {
                    key: key(&p.key)?,
                    sequence_number: p.sequence,
                })
            })
            .transpose()?,
        devices: details,
    };
    let backup = Backup {
        metadata: Metadata {
            format: "zigpy/open-coordinator-backup".into(),
            version: 1,
            source: format!("zeesm@{}", env!("CARGO_PKG_VERSION")),
            internal: None,
        },
        stack_specific: StackSpecific {
            zstack: None,
            ezsp: None,
            zhs: Some(Box::new(extension)),
        },
        coordinator_ieee: Hex(n.ieee.to_be_bytes()),
        pan_id: Hex(n.pan_id.to_be_bytes()),
        extended_pan_id: Hex(n.extended_pan_id.to_be_bytes()),
        channel: n.channel,
        channel_mask: vec![n.channel],
        security_level: SECURITY_LEVEL,
        nwk_update_id: n.update_id,
        network_key: NetworkKey {
            key: key(&n.network_key)?,
            sequence_number: n.key_sequence,
            frame_counter: state.counter_reserved,
        },
        devices,
    };
    backup.validate()?;
    Ok(backup)
}

/// The record a restore writes for a network served by the radio co-processor `radio`.
/// Every outgoing counter starts at the highest counter the backup records, so nothing used
/// before it is used again.
pub fn record(backup: &Backup, radio: u64) -> Result<Record> {
    backup.validate()?;
    let extension = backup
        .stack_specific
        .zhs
        .as_ref()
        .context("the backup holds no host-stack records")?;
    ensure!(
        backup.security_level == SECURITY_LEVEL && backup.devices.len() <= DEVICES,
        "the backup's security level or device count is not supported by the host stack"
    );
    let details: BTreeMap<_, _> = extension
        .devices
        .iter()
        .map(|d| (d.ieee_address, d))
        .collect();
    let mut counter = backup.network_key.frame_counter;
    let mut devices = Vec::with_capacity(backup.devices.len());
    let mut unaddressed = vec![];
    let mut incoming = BTreeMap::new();
    let mut next_incoming = BTreeMap::new();
    let mut previous_incoming = BTreeMap::new();
    for portable in &backup.devices {
        let detail = details
            .get(&portable.ieee_address)
            .context("a device lacks its host-stack record")?;
        let ieee = u64::from_be_bytes(portable.ieee_address.0);
        if let Some(link) = &portable.link_key {
            counter = counter.max(link.tx_counter);
        }
        let Some(short) = portable.nwk_address.map(|a| u16::from_be_bytes(a.0)) else {
            // The network holds a device the source recorded without its address and gives it
            // the address it is next heard from (Zhs::validate allows no child, frame counter,
            // timeout or virtual role for it).
            unaddressed.push(Unaddressed {
                ieee,
                capability: detail.capability,
                link_key: portable.link_key.as_ref().map(|l| *l.key.bytes()),
                negotiated: detail.negotiated,
                token: detail.authentication_token.as_ref().map(|k| *k.bytes()),
            });
            continue;
        };
        if let Some(value) = detail.incoming_counter {
            incoming.insert(ieee, value);
        }
        if let Some(value) = detail.next_key_counter {
            next_incoming.insert(ieee, value);
        }
        if let Some(value) = detail.previous_key_counter {
            previous_incoming.insert(ieee, value);
        }
        devices.push(Device {
            ieee,
            short,
            capability: detail.capability,
            link_key: portable.link_key.as_ref().map(|l| *l.key.bytes()),
            negotiated: detail.negotiated,
            token: detail.authentication_token.as_ref().map(|k| *k.bytes()),
            child: portable.is_child,
            timeout: detail.timeout,
            virtual_device: detail.virtual_device,
        });
    }
    let network = Network {
        ieee: u64::from_be_bytes(backup.coordinator_ieee.0),
        channel: backup.channel,
        pan_id: u16::from_be_bytes(backup.pan_id.0),
        extended_pan_id: u64::from_be_bytes(backup.extended_pan_id.0),
        network_key: *backup.network_key.key.bytes(),
        key_sequence: backup.network_key.sequence_number,
        tc_link_key: *extension.tc_link_key.bytes(),
        update_id: backup.nwk_update_id,
    };
    ensure!(
        ![0, u64::MAX].contains(&radio),
        "invalid radio co-processor address"
    );
    let record = Record {
        radio: (radio != network.ieee).then_some(radio),
        state: State {
            network,
            counter_reserved: counter,
            aps_next: extension.aps_next,
            devices,
            unaddressed,
            incoming,
            // Backups carry NWK frame counters only: a restored coordinator starts the APS
            // ones afresh.
            aps_incoming: BTreeMap::new(),
            channel_change: extension.channel_change.map(|c| ChannelChange {
                channel: c.channel,
                update_id: c.update_id,
            }),
            pan_change: extension.pan_change.map(|c| PanChange {
                pan_id: c.pan_id,
                update_id: c.update_id,
            }),
            key_update: extension.key_update.as_ref().map(|u| KeyUpdate {
                key: *u.key.bytes(),
                sequence: u.sequence_number,
                switching: u.switching,
                incoming: next_incoming,
            }),
            previous_key: extension.previous_key.as_ref().map(|p| PreviousKey {
                key: *p.key.bytes(),
                sequence: p.sequence_number,
                incoming: previous_incoming,
            }),
            // A restored record was written by no running engine.
            running: false,
        },
    };
    // The same checks the state file gets when the network starts.
    zhs_state::decode(&zhs_state::encode(&record)?, DEVICES)?;
    Ok(record)
}

/// The host-stack records match: what `restored_matches` checks beyond the portable fields.
/// Counters may only have grown.
pub fn extension_matches(expected: &Zhs, actual: &Zhs) -> bool {
    let actual_devices: BTreeMap<_, _> =
        actual.devices.iter().map(|d| (d.ieee_address, d)).collect();
    let same = |a: Option<&Key>, b: Option<&Key>| match (a, b) {
        (Some(a), Some(b)) => a.same(b),
        (None, None) => true,
        _ => false,
    };
    let grown = |expected: Option<u32>, actual: Option<u32>| match (expected, actual) {
        (Some(e), Some(a)) => a >= e,
        (None, _) => true,
        (Some(_), None) => false,
    };
    expected.tc_link_key.same(&actual.tc_link_key)
        && expected.aps_next == actual.aps_next
        && expected.channel_change == actual.channel_change
        && expected.pan_change == actual.pan_change
        && match (&expected.key_update, &actual.key_update) {
            (Some(e), Some(a)) => {
                e.key.same(&a.key)
                    && e.sequence_number == a.sequence_number
                    && e.switching == a.switching
            }
            (None, None) => true,
            _ => false,
        }
        && match (&expected.previous_key, &actual.previous_key) {
            (Some(e), Some(a)) => e.key.same(&a.key) && e.sequence_number == a.sequence_number,
            (None, None) => true,
            _ => false,
        }
        && expected.devices.len() == actual.devices.len()
        && expected.devices.iter().all(|d| {
            actual_devices.get(&d.ieee_address).is_some_and(|a| {
                a.capability == d.capability
                    && a.negotiated == d.negotiated
                    && a.timeout == d.timeout
                    && a.virtual_device == d.virtual_device
                    && same(
                        d.authentication_token.as_ref(),
                        a.authentication_token.as_ref(),
                    )
                    && grown(d.incoming_counter, a.incoming_counter)
                    && grown(d.next_key_counter, a.next_key_counter)
                    && grown(d.previous_key_counter, a.previous_key_counter)
            })
        })
}

/// The radio co-processor's identity, read on a short exclusive connection.
async fn identify(config: &NetworkConfig) -> Result<super::zhs::Identity> {
    let (mut reader, mut writer) = connect(config).await?;
    let mut driver = rcp::Driver::default();
    Setup {
        reader: &mut reader,
        writer: &mut writer,
        driver: &mut driver,
        buffer: [0; 512],
        events: vec![],
    }
    .identify()
    .await
}
async fn read(config: &NetworkConfig) -> Result<Option<Record>> {
    let path = zhs_state::path(config.id)?;
    tokio::task::spawn_blocking(move || zhs_state::read(&path, DEVICES)).await?
}
fn identity(record: &Record) -> CoordinatorIdentity {
    CoordinatorIdentity {
        coordinator_ieee: text(record.state.network.ieee),
        extended_pan_id: text(record.state.network.extended_pan_id),
        pan_id: record.state.network.pan_id,
    }
}

/// Capture a stopped network: the radio co-processor answers, and the host's record for the
/// network is read as it was last written.
pub async fn capture_stopped(
    config: &NetworkConfig,
    expected: &CoordinatorIdentity,
    deadline: Instant,
) -> Result<(Backup, String)> {
    tokio::time::timeout_at(deadline, async {
        let radio = identify(config).await?;
        let record = read(config)
            .await?
            .context("the network has no state on this host")?;
        ensure!(
            &identity(&record) == expected,
            "the host's network state disagrees with the network's identity"
        );
        Ok((portable(&record)?, radio.firmware))
    })
    .await
    .context("coordinator capture deadline elapsed")?
}

/// Capture a running network from its engine. Counters keep moving, so the result never
/// authorizes a restore by itself.
pub async fn capture_live(
    lease: &super::zhs::Lease,
    expected: &CoordinatorIdentity,
    network: &crate::model::Network,
    deadline: Instant,
) -> Result<crate::backup_radio::ExportCapture> {
    let record = lease.snapshot(deadline).await?;
    ensure!(
        &identity(&record) == expected,
        "the running network's state disagrees with the network's identity"
    );
    Ok(crate::backup_radio::ExportCapture {
        security: portable(&record)?,
        firmware: network
            .firmware
            .clone()
            .context("the running network reports no radio firmware")?,
        native: None,
    })
}

/// Read-only inspection: which radio co-processor answers, and whether this host holds the
/// network. A host without the record is blank; an unreadable record is an error, never blank.
pub async fn inspect(config: &NetworkConfig, deadline: Instant) -> Result<Inspection> {
    tokio::time::timeout_at(deadline, async {
        let radio = identify(config).await?;
        let record = read(config).await?;
        Ok(Inspection {
            revision: uuid::Uuid::new_v4(),
            network_id: record.as_ref().map(|_| config.id),
            coordinator_ieee: text(radio.hardware),
            identity: record.as_ref().map(identity),
            firmware: radio.firmware,
            security_restore: true,
            radio: record.as_ref().map(|r| text(r.radio())),
        })
    })
    .await
    .context("coordinator inspection deadline elapsed")?
}

/// Write the backup as this network's record for the inspected radio co-processor, then
/// read it back. The caller decided that this radio may serve the network. An existing record
/// is never replaced.
pub async fn restore<F, Fut>(
    config: &NetworkConfig,
    observed: &Inspection,
    backup: &Backup,
    deadline: Instant,
    authorize: F,
) -> Result<Backup>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<()>>,
{
    tokio::time::timeout_at(deadline, async {
        let radio = identify(config).await?;
        ensure!(
            text(radio.hardware) == observed.coordinator_ieee && observed.network_id.is_none(),
            "coordinator state changed before restore"
        );
        let record = record(backup, radio.hardware)?;
        authorize().await?;
        let path = zhs_state::path(config.id)?;
        let written = record.clone();
        let stored = tokio::task::spawn_blocking(move || -> Result<Record> {
            if zhs_state::read(&path, DEVICES)?.is_some() {
                bail!("network state appeared during the restore");
            }
            zhs_state::write(&path, &written)?;
            zhs_state::read(&path, DEVICES)?.context("network state was not written")
        })
        .await??;
        ensure!(stored == record, "restored network state readback mismatch");
        let actual = portable(&stored)?;
        ensure!(
            crate::backup_radio::restored_matches(backup, &actual),
            "restored network state differs from the backup"
        );
        Ok(actual)
    })
    .await
    .context("coordinator restore deadline elapsed")?
}

/// Move a stopped network whose record this host holds to the inspected radio co-processor:
/// only the record's radio changes, written atomically and read back.
pub async fn adopt(
    config: &NetworkConfig,
    observed: &Inspection,
    expected: &CoordinatorIdentity,
    deadline: Instant,
) -> Result<Backup> {
    tokio::time::timeout_at(deadline, async {
        let radio = identify(config).await?;
        ensure!(
            text(radio.hardware) == observed.coordinator_ieee,
            "a different radio co-processor answered"
        );
        let path = zhs_state::path(config.id)?;
        let hardware = radio.hardware;
        let expected = expected.clone();
        let stored = tokio::task::spawn_blocking(move || -> Result<Record> {
            let mut record = zhs_state::read(&path, DEVICES)?
                .context("the network has no state on this host")?;
            ensure!(
                identity(&record) == expected,
                "the host's network state disagrees with the network's identity"
            );
            record.radio = (hardware != record.state.network.ieee).then_some(hardware);
            zhs_state::write(&path, &record)?;
            zhs_state::read(&path, DEVICES)?.context("network state was not written")
        })
        .await??;
        ensure!(stored.radio() == hardware, "radio readback mismatch");
        portable(&stored)
    })
    .await
    .context("coordinator move deadline elapsed")?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Record {
        let device = |ieee: u64, short: u16| Device {
            ieee,
            short,
            capability: 0x8e,
            link_key: None,
            negotiated: false,
            token: None,
            child: true,
            timeout: None,
            virtual_device: false,
        };
        let mut negotiated = device(0x00124b00aabbccdd, 0x4f21);
        negotiated.link_key = Some([3; 16]);
        negotiated.negotiated = true;
        negotiated.token = Some([4; 16]);
        negotiated.child = false;
        Record {
            state: State {
                network: Network {
                    ieee: 0x00124b0000000001,
                    channel: 15,
                    pan_id: 0x1a62,
                    extended_pan_id: 0xdddddddddddddddd,
                    network_key: [9; 16],
                    key_sequence: 2,
                    tc_link_key: *b"ZigBeeAlliance09",
                    update_id: 3,
                },
                counter_reserved: 12_288,
                aps_next: 200,
                devices: vec![negotiated, device(0x00124b0011223344, 0x1234)],
                unaddressed: vec![],
                incoming: BTreeMap::from([(0x00124b00aabbccdd, 900)]),
                aps_incoming: BTreeMap::new(),
                channel_change: None,
                pan_change: None,
                key_update: None,
                previous_key: None,
                running: false,
            },
            radio: Some(0x00124b00000000ff),
        }
    }
    /// The sample with the sleeping child's timeout, a PAN identifier change and the
    /// previous network key still accepted.
    fn changing() -> Record {
        let mut record = sample();
        record.state.devices[1].timeout = Some(3);
        record.state.devices[1].capability = 0x80;
        record.state.pan_change = Some(PanChange {
            pan_id: 0x0123,
            update_id: 4,
        });
        record.state.previous_key = Some(PreviousKey {
            key: [6; 16],
            sequence: 1,
            incoming: BTreeMap::from([(0x00124b0011223344, 50)]),
        });
        record
    }

    #[test]
    fn network_changes_in_progress_survive_a_backup_and_its_readback_checks_them() {
        let changed = changing();
        let backup = portable(&changed).unwrap();
        // The portable key is the active one; the previous one travels in the extension.
        assert_eq!(backup.network_key.sequence_number, 2);
        let extension = backup.stack_specific.zhs.as_ref().unwrap();
        assert_eq!(extension.previous_key.as_ref().unwrap().sequence_number, 1);
        assert_eq!(extension.devices[1].previous_key_counter, Some(50));
        assert_eq!(extension.devices[1].timeout, Some(3));
        let parsed = Backup::from_bytes(&serde_json::to_vec(&backup).unwrap()).unwrap();
        assert_eq!(record_for(&parsed, 0x00124b00000000ff), changed);
        // A key update in progress instead.
        let mut update = sample();
        update.state.key_update = Some(KeyUpdate {
            key: [7; 16],
            sequence: 3,
            switching: false,
            incoming: BTreeMap::from([(0x00124b00aabbccdd, 2)]),
        });
        let backup = portable(&update).unwrap();
        assert_eq!(
            backup.stack_specific.zhs.as_ref().unwrap().devices[0].next_key_counter,
            Some(2)
        );
        assert_eq!(record_for(&backup, 0x00124b00000000ff), update);
        // The readback must hold the same changes, with counters that only grew.
        let backup = portable(&changed).unwrap();
        let changes: [fn(&mut Record); 5] = [
            |r: &mut Record| r.state.pan_change = None,
            |r: &mut Record| r.state.previous_key = None,
            |r: &mut Record| {
                if let Some(p) = &mut r.state.previous_key {
                    p.key = [5; 16];
                }
            },
            |r: &mut Record| {
                if let Some(p) = &mut r.state.previous_key {
                    p.incoming.insert(0x00124b0011223344, 49);
                }
            },
            |r: &mut Record| r.state.devices[1].timeout = Some(4),
        ];
        for change in changes {
            let mut changed = changing();
            change(&mut changed);
            assert!(
                !crate::backup_radio::restored_matches(&backup, &portable(&changed).unwrap()),
                "{changed:?}"
            );
        }
        // Contradictory records are refused before anything is written.
        let refused = |change: &dyn Fn(&mut serde_json::Value)| {
            let mut value = serde_json::to_value(&backup).unwrap();
            change(&mut value);
            Backup::from_bytes(&serde_json::to_vec(&value).unwrap())
                .and_then(|b| record(&b, 0x00124b00000000ff))
                .is_err()
        };
        assert!(refused(&|v| {
            v["stack_specific"]["zhs"]["previous_key"]["sequence_number"] = 0.into();
        }));
        assert!(refused(&|v| {
            v["stack_specific"]["zhs"]["channel_change"] =
                serde_json::json!({"channel":20,"update_id":4});
        }));
        assert!(refused(&|v| {
            v["stack_specific"]["zhs"]["devices"][0]["next_key_counter"] = 1.into();
        }));
        assert!(refused(&|v| {
            v["stack_specific"]["zhs"]["pan_change"]["pan_id"] = 0x1a62.into();
        }));
    }

    #[test]
    fn a_record_and_its_backup_carry_the_same_network() {
        let record = sample();
        let backup = portable(&record).unwrap();
        // Portable fields: the reservation bounds the NWK and every link-key counter.
        assert_eq!(backup.network_key.frame_counter, 12_288);
        assert_eq!(backup.nwk_update_id, 3);
        assert_eq!(backup.channel_mask, vec![15]);
        assert_eq!(backup.coordinator_ieee.external(), "0x00124b0000000001");
        let keyed = &backup.devices[0];
        assert_eq!(keyed.link_key.as_ref().unwrap().tx_counter, 12_288);
        assert_eq!(keyed.link_key.as_ref().unwrap().rx_counter, 0);
        assert!(!keyed.is_child);
        assert!(backup.devices[1].link_key.is_none());
        let extension = backup.stack_specific.zhs.as_ref().unwrap();
        assert_eq!(extension.devices[0].incoming_counter, Some(900));
        assert_eq!(extension.devices[1].incoming_counter, None);
        // The backup restored for the radio the network was moved to is the same record.
        assert_eq!(record_for(&backup, 0x00124b00000000ff), record);
        // On the radio whose address the network uses, no move is recorded.
        let mut original = record.clone();
        original.radio = None;
        assert_eq!(record_for(&backup, 0x00124b0000000001), original);
        // Through JSON, as archives and checkpoints store it.
        let parsed = Backup::from_bytes(&serde_json::to_vec(&backup).unwrap()).unwrap();
        assert!(crate::backup_radio::restored_matches(&backup, &parsed));
        assert_eq!(record_for(&parsed, 0x00124b00000000ff), record);
    }
    fn record_for(backup: &Backup, radio: u64) -> Record {
        record(backup, radio).unwrap()
    }

    #[test]
    fn restores_start_above_every_recorded_counter_and_refuse_incomplete_records() {
        let backup = portable(&sample()).unwrap();
        let mut value = serde_json::to_value(&backup).unwrap();
        // A link key that used a higher counter than the network key raises the start.
        value["devices"][0]["link_key"]["tx_counter"] = 20_000.into();
        let raised = Backup::from_bytes(&serde_json::to_vec(&value).unwrap()).unwrap();
        assert_eq!(record_for(&raised, 1).state.counter_reserved, 20_000);
        let refused = |change: &dyn Fn(&mut serde_json::Value)| {
            let mut value = serde_json::to_value(&backup).unwrap();
            change(&mut value);
            Backup::from_bytes(&serde_json::to_vec(&value).unwrap())
                .and_then(|b| record(&b, 0x00124b00000000ff))
                .is_err()
        };
        // Without the extension nothing can be restored.
        assert!(refused(&|v| {
            v["stack_specific"].as_object_mut().unwrap().remove("zhs");
        }));
        // A portable device without its host-stack record, or the other way round.
        assert!(refused(&|v| {
            v["stack_specific"]["zhs"]["devices"]
                .as_array_mut()
                .unwrap()
                .pop();
        }));
        assert!(refused(&|v| {
            v["devices"].as_array_mut().unwrap().pop();
        }));
        // A child without its network address (only routers the source never addressed are
        // held without one), an unsupported security level, a foreign extension beside this
        // one, an unknown field.
        assert!(refused(
            &|v| v["devices"][1]["nwk_address"] = serde_json::Value::Null
        ));
        assert!(refused(&|v| v["security_level"] = 6.into()));
        assert!(refused(&|v| {
            v["stack_specific"]["ezsp"] = serde_json::json!({});
        }));
        assert!(refused(&|v| v["stack_specific"]["zhs"]["spare"] = 1.into()));
        // The coordinator's own address cannot be recorded as another radio.
        assert!(refused(&|v| {
            v["stack_specific"]["zhs"]["radio"] = "00124b0000000001".into();
        }));
        assert!(record(&backup, 0).is_err());
    }

    #[test]
    fn a_router_held_without_its_address_travels_with_its_link_key() {
        let mut held = sample();
        held.state.unaddressed = vec![Unaddressed {
            ieee: 0x00124b00eeff0011,
            capability: 0x8e,
            link_key: Some([6; 16]),
            negotiated: false,
            token: None,
        }];
        let backup = portable(&held).unwrap();
        let router = backup
            .devices
            .iter()
            .find(|d| d.ieee_address.0 == 0x00124b00eeff0011u64.to_be_bytes())
            .unwrap();
        assert_eq!(router.nwk_address, None);
        assert!(!router.is_child);
        assert!(
            router
                .link_key
                .as_ref()
                .unwrap()
                .key
                .same(&key(&[6; 16]).unwrap())
        );
        assert_eq!(router.link_key.as_ref().unwrap().tx_counter, 12_288);
        // Through JSON it comes back as the same held device, and the readback matches.
        let parsed = Backup::from_bytes(&serde_json::to_vec(&backup).unwrap()).unwrap();
        assert!(crate::backup_radio::restored_matches(&backup, &parsed));
        assert_eq!(record_for(&parsed, 0x00124b00000000ff), held);
        // Held, it is no child and has sent nothing: a counter, timeout or virtual role is
        // contradictory.
        let index = backup
            .devices
            .iter()
            .position(|d| d.nwk_address.is_none())
            .unwrap();
        let refused = |change: &dyn Fn(&mut serde_json::Value)| {
            let mut value = serde_json::to_value(&backup).unwrap();
            change(&mut value);
            Backup::from_bytes(&serde_json::to_vec(&value).unwrap())
                .and_then(|b| record(&b, 0x00124b00000000ff))
                .is_err()
        };
        assert!(!refused(&|_| {}));
        assert!(refused(&|v| v["devices"][index]["is_child"] = true.into()));
        let detail = |field: &'static str, value: serde_json::Value| {
            move |v: &mut serde_json::Value| {
                v["stack_specific"]["zhs"]["devices"][index][field] = value.clone();
            }
        };
        assert!(refused(&detail("incoming_counter", 1.into())));
        assert!(refused(&detail("timeout", 2.into())));
        assert!(refused(&detail("virtual_device", true.into())));
    }

    #[test]
    fn readback_comparison_needs_equal_records_and_counters_that_only_grow() {
        let backup = portable(&sample()).unwrap();
        let mut later = sample();
        later.state.counter_reserved += 4096;
        later.state.incoming.insert(0x00124b00aabbccdd, 950);
        assert!(crate::backup_radio::restored_matches(
            &backup,
            &portable(&later).unwrap()
        ));
        let changes: [fn(&mut Record); 9] = [
            |r: &mut Record| r.state.counter_reserved -= 1,
            |r: &mut Record| {
                r.state.incoming.insert(0x00124b00aabbccdd, 899);
            },
            |r: &mut Record| {
                r.state.incoming.remove(&0x00124b00aabbccdd);
            },
            |r: &mut Record| r.state.aps_next += 1,
            |r: &mut Record| r.state.devices[0].token = Some([5; 16]),
            |r: &mut Record| r.state.devices[0].negotiated = false,
            |r: &mut Record| r.state.devices[1].capability = 0x80,
            |r: &mut Record| r.state.network.tc_link_key = [1; 16],
            |r: &mut Record| r.state.network.network_key = [1; 16],
        ];
        for change in changes {
            let mut changed = sample();
            change(&mut changed);
            assert!(
                !crate::backup_radio::restored_matches(&backup, &portable(&changed).unwrap()),
                "{changed:?}"
            );
        }
    }
}
