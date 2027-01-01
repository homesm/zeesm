//! Native fields that the portable coordinator format cannot represent.
use crate::coordinator_backup::{Backup, Hex, Key};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::io::Read;
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Alternate {
    pub key: Key,
    pub sequence: u8,
}
#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct LinkMetadata {
    pub index: u8,
    pub ieee: Hex<8>,
    pub context: Hex<18>,
    pub flags: u16,
}
#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Child {
    pub index: u8,
    pub ieee: Hex<8>,
    pub node_type: u8,
    pub address: u16,
    pub phy: u8,
    pub power: i8,
    pub timeout: u8,
    pub remaining_timeout: u32,
}
/// Exclusive upper bound on every outgoing counter the source could have used.
/// Established by the stopping session; absent bounds leave a checkpoint non-restorable.
#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Debug)]
#[serde(deny_unknown_fields)]
pub struct CounterBound {
    pub network: u32,
    pub aps: u32,
}
impl CounterBound {
    /// Each counter's higher limit of the two bounds.
    pub fn higher(self, other: Self) -> Self {
        Self {
            network: self.network.max(other.network),
            aps: self.aps.max(other.aps),
        }
    }
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Extra {
    pub protocol: u8,
    pub stack_version: u16,
    pub security_flags: u16,
    pub extended_security_flags: u16,
    pub trust_center_key: Key,
    pub aps_frame_counter: u32,
    pub alternate_network_key: Option<Alternate>,
    pub key_table_capacity: u16,
    pub child_table_capacity: u16,
    pub link_metadata: Vec<LinkMetadata>,
    pub children: Vec<Child>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub counter_bound: Option<CounterBound>,
    /// Devices whose Zigbee 4.0 authentication token the key table held but the capture left
    /// out: EZSP cannot import tokens, so no restore could write them back.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub authentication_tokens: Vec<Hex<8>>,
    /// The record was rewritten from another radio type's: a restore writes its keys at
    /// consecutive table slots and accepts the security flags the firmware adds itself.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub converted: bool,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Native {
    pub format: String,
    pub version: u8,
    pub coordinator: Backup,
    pub extra: Extra,
}
impl Native {
    pub fn read(input: &mut dyn std::io::Read) -> Result<Self> {
        use age::secrecy::{ExposeSecret, ExposeSecretMut, SecretBox};
        let mut bytes = SecretBox::new(Box::new(Vec::new()));
        input
            .take(crate::coordinator_backup::LIMIT as u64 + 1)
            .read_to_end(bytes.expose_secret_mut())?;
        ensure!(
            bytes.expose_secret().len() <= crate::coordinator_backup::LIMIT
                && crate::json_input::allowed(bytes.expose_secret()),
            "Ember security input exceeds bounds"
        );
        let result: Self = serde_json::from_slice(bytes.expose_secret())
            .map_err(|_| anyhow::anyhow!("invalid Ember security input"))?;
        result.validate()?;
        Ok(result)
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.format == "zeesm-ember-security" && self.version == 1,
            "unsupported Ember security format"
        );
        self.coordinator.validate()?;
        self.extra.validate(&self.coordinator)
    }
}
/// Key metadata bit for a partner that synchronizes APS frame counters (Zigbee 4.0), as
/// documented by zigbee-herdsman at 4320ae94 (MIT; no code copied).
const FRAME_COUNTER_SYNC: u16 = 0x0800;
impl Extra {
    /// A next network key the coordinator distributed but did not switch to. Devices switch only
    /// when the coordinator announces the switch or sends under the new key, which a restored
    /// coordinator never does, so a restore leaves it out: the pending update is cancelled and
    /// every device keeps the active key.
    pub fn alternate_dropped(&self) -> bool {
        self.alternate_network_key.is_some()
    }
    /// Devices a restore cannot bring back completely, in address order: those whose
    /// authentication token the capture left out, and those whose link key marks a partner
    /// that synchronizes APS frame counters. EZSP imports a link key with only its table
    /// index, EUI64 and key (importLinkKey 0x010E; importKey 0x0115 takes a context whose
    /// flags do not apply to imports), as documented by zigbee-herdsman at 4320ae94, so the
    /// key is restored without that flag. The flag of a key from dynamic link key negotiation
    /// (0x0400) is not written back either; it records how the key was made, and the restored
    /// key itself is unchanged.
    pub fn incomplete(&self) -> Vec<Hex<8>> {
        let mut devices = self
            .link_metadata
            .iter()
            .filter(|m| m.flags & FRAME_COUNTER_SYNC != 0)
            .map(|m| m.ieee)
            .chain(self.authentication_tokens.iter().copied())
            .collect::<Vec<_>>();
        devices.sort_by_key(|d| d.0);
        devices.dedup();
        devices
    }
    #[cfg_attr(not(feature = "radio-ezsp"), allow(dead_code))]
    pub(crate) fn preserved_by(&self, b: &Self) -> bool {
        let a = self;
        a.protocol == b.protocol
            && a.stack_version == b.stack_version
            && a.security_flags == b.security_flags
            && a.extended_security_flags == b.extended_security_flags
            && a.trust_center_key.same(&b.trust_center_key)
            && b.aps_frame_counter >= a.aps_frame_counter
            && a.key_table_capacity == b.key_table_capacity
            && a.child_table_capacity == b.child_table_capacity
            && a.link_metadata == b.link_metadata
            && a.authentication_tokens == b.authentication_tokens
            && match (&a.alternate_network_key, &b.alternate_network_key) {
                (Some(a), Some(b)) => a.sequence == b.sequence && a.key.same(&b.key),
                (None, None) => true,
                _ => false,
            }
            && a.children.len() == b.children.len()
            && a.children.iter().zip(&b.children).all(|(a, b)| {
                a.index == b.index
                    && a.ieee == b.ieee
                    && a.node_type == b.node_type
                    && a.address == b.address
                    && a.phy == b.phy
                    && a.power == b.power
                    && a.timeout == b.timeout
            })
    }

    pub fn validate(&self, backup: &Backup) -> Result<()> {
        use std::collections::BTreeSet;
        ensure!(
            [13, 14, 16, 17, 18, 19].contains(&self.protocol)
                && self.key_table_capacity <= 256
                && self.child_table_capacity <= 256
                && self.link_metadata.len() <= self.key_table_capacity as usize
                && self.children.len() <= self.child_table_capacity as usize
                // EmberZNet 8.0 also reports 0x0060 after a standard centralized formation
                // (physical EFR32 evidence); restore re-forms with the same initial flags.
                && self.security_flags & !0x00f4 == 0
                && self.security_flags & 0x10 != 0
                && self.extended_security_flags & !0x1373 == 0,
            "unsupported Ember security state or table capacity (EZSP {}, security {:#06x}, extended {:#06x}, key table {}, child table {})",
            self.protocol,
            self.security_flags,
            self.extended_security_flags,
            self.key_table_capacity,
            self.child_table_capacity
        );
        if let Some(bound) = self.counter_bound {
            ensure!(
                bound.network > backup.network_key.frame_counter
                    && bound.network < u32::MAX
                    && bound.aps > self.aps_frame_counter
                    && bound.aps < u32::MAX
                    && backup
                        .devices
                        .iter()
                        .filter_map(|d| d.link_key.as_ref())
                        .all(|k| bound.aps > k.tx_counter),
                "Ember counter bound does not exceed captured counters"
            );
        }
        let hashed = self.security_flags & 0x84 == 0x84;
        ensure!(
            backup.stack_specific.zstack.is_none()
                && backup.stack_specific.ezsp.as_ref().is_some_and(|v| {
                    match (&v.hashed_tclk, hashed) {
                        (Some(k), true) => k.same(&self.trust_center_key),
                        (None, false) => true,
                        _ => false,
                    }
                }),
            "Ember trust-center representation mismatch"
        );
        if let Some(alt) = &self.alternate_network_key {
            ensure!(
                alt.sequence != backup.network_key.sequence_number,
                "ambiguous alternate network key sequence"
            );
        }
        let mut slots = BTreeSet::new();
        let mut peers = BTreeSet::new();
        for item in &self.link_metadata {
            ensure!(
                u16::from(item.index) < self.key_table_capacity
                    && slots.insert(item.index)
                    && peers.insert(item.ieee)
                    && item.ieee.valid_identity()
                    && item.context.0[0] == 4
                    && item.context.0[1] == item.index
                    && item.context.0[2..4] == [0, 0]
                    && item.context.0[12] == 0
                    && item.context.0[4..12].iter().copied().rev().eq(item.ieee.0)
                    && item.flags & 0x000e == 0x000e
                    // Counters, partner, authorized, sleepy partner and key data, plus
                    // Zigbee 4.0 keys derived by dynamic link key negotiation (0x0400) and
                    // partners that synchronize APS frame counters (0x0800).
                    && item.flags & !0x0d3e == 0,
                "unsupported Ember link-key metadata"
            );
            ensure!(
                backup
                    .devices
                    .iter()
                    .any(|d| d.ieee_address == item.ieee && d.link_key.is_some()),
                "Ember link-key record missing"
            );
        }
        ensure!(
            backup
                .devices
                .iter()
                .filter(|d| d.link_key.is_some())
                .count()
                == self.link_metadata.len(),
            "Ember link-key inventory mismatch"
        );
        slots.clear();
        peers.clear();
        for child in &self.children {
            ensure!(
                u16::from(child.index) < self.child_table_capacity
                    && slots.insert(child.index)
                    && peers.insert(child.ieee)
                    && child.ieee.valid_identity()
                    && (3..=4).contains(&child.node_type)
                    && child.address < 0xfff8
                    && child.address != 0
                    && child.phy == 0
                    && backup.devices.iter().any(|d| d.ieee_address == child.ieee
                        && d.is_child
                        && d.nwk_address == Some(Hex(child.address.to_be_bytes()))),
                "invalid Ember child record"
            );
        }
        ensure!(
            backup.devices.iter().filter(|d| d.is_child).count() == self.children.len(),
            "Ember child inventory mismatch"
        );
        peers.clear();
        ensure!(
            self.link_metadata.len() + self.authentication_tokens.len()
                <= self.key_table_capacity as usize
                && self
                    .authentication_tokens
                    .iter()
                    .all(|d| d.valid_identity() && peers.insert(*d)),
            "invalid Ember authentication token record"
        );
        Ok(())
    }
    pub fn write(&self, coordinator: &Backup, output: &mut dyn std::io::Write) -> Result<()> {
        self.validate(coordinator)?;
        #[derive(Serialize)]
        struct View<'a> {
            format: &'static str,
            version: u8,
            coordinator: &'a Backup,
            extra: &'a Extra,
        }
        serde_json::to_writer(
            output,
            &View {
                format: "zeesm-ember-security",
                version: 1,
                coordinator,
                extra: self,
            },
        )?;
        Ok(())
    }
}

/// An IEEE address as the API writes it.
pub fn ieee_text(address: &Hex<8>) -> String {
    format!("0x{}", hex::encode(address.0))
}

/// Blank-radio restore readback semantics. Importing a link key resets its receive counter,
/// a target may expose larger tables and the stack rebuilds child radio metadata, so these
/// are not compared. Archive consistency checks stay exact through [`Extra::preserved_by`].
/// [`restored_by`] for a restore onto other EmberZNet firmware: the network, keys, counters
/// and devices must match, while what the firmware itself reports may differ. Protocol and
/// stack version are the target's; of the security flags only the trust center key's hashing
/// (0x84) must carry over, the extended flags written must all read back (the firmware may
/// add its own), and children may sit at other table slots.
pub fn restored_onto_other_firmware(
    a: &Backup,
    x: &Extra,
    floor: CounterBound,
    b: &Backup,
    e: &Extra,
) -> bool {
    other_firmware_difference(a, x, floor, b, e).is_none()
}
/// The first part of a restore onto other firmware that did not read back as written, for
/// logs; `None` when [`restored_onto_other_firmware`] holds.
pub fn other_firmware_difference(
    a: &Backup,
    x: &Extra,
    floor: CounterBound,
    b: &Backup,
    e: &Extra,
) -> Option<&'static str> {
    let checks: [(bool, &'static str); 13] = [
        (a.identity() == b.identity(), "network identity"),
        (
            a.channel == b.channel && a.channel_mask == b.channel_mask,
            "channel",
        ),
        (a.security_level == b.security_level, "security level"),
        (a.nwk_update_id == b.nwk_update_id, "network update ID"),
        (
            a.network_key.sequence_number == b.network_key.sequence_number
                && a.network_key.key.same(&b.network_key.key),
            "network key",
        ),
        (
            b.network_key.frame_counter >= floor.network,
            "network frame counter",
        ),
        (e.aps_frame_counter >= floor.aps, "APS frame counter"),
        (
            e.trust_center_key.same(&x.trust_center_key),
            "trust center key",
        ),
        (
            e.security_flags & 0x84 == x.security_flags & 0x84,
            "trust center key hashing",
        ),
        (
            e.extended_security_flags & x.extended_security_flags == x.extended_security_flags,
            "extended security flags",
        ),
        (e.alternate_network_key.is_none(), "alternate network key"),
        (
            a.devices.len() == b.devices.len()
                && a.devices.iter().all(|d| {
                    b.devices.iter().any(|v| {
                        v.ieee_address == d.ieee_address
                            && v.is_child == d.is_child
                            && v.nwk_address == d.nwk_address
                            && match (&d.link_key, &v.link_key) {
                                (None, None) => true,
                                (Some(k), Some(r)) => {
                                    k.key.same(&r.key) && r.tx_counter >= floor.aps
                                }
                                _ => false,
                            }
                    })
                }),
            "devices and link keys",
        ),
        (
            x.children.len() == e.children.len()
                && x.children.iter().all(|c| {
                    e.children.iter().any(|v| {
                        c.ieee == v.ieee && c.address == v.address && c.node_type == v.node_type
                    })
                }),
            "children",
        ),
    ];
    checks.iter().find(|(ok, _)| !ok).map(|(_, part)| *part)
}
pub fn restored_by(a: &Backup, x: &Extra, floor: CounterBound, b: &Backup, e: &Extra) -> bool {
    a.identity() == b.identity()
        && a.channel == b.channel
        && a.channel_mask == b.channel_mask
        && a.security_level == b.security_level
        && a.nwk_update_id == b.nwk_update_id
        && a.network_key.sequence_number == b.network_key.sequence_number
        && a.network_key.key.same(&b.network_key.key)
        && b.network_key.frame_counter >= floor.network
        && e.aps_frame_counter >= floor.aps
        && e.protocol == x.protocol
        && e.stack_version == x.stack_version
        && e.trust_center_key.same(&x.trust_center_key)
        && e.extended_security_flags == x.extended_security_flags
        && e.security_flags == x.security_flags
        && e.alternate_network_key.is_none()
        && a.devices.len() == b.devices.len()
        && a.devices.iter().all(|d| {
            b.devices.iter().any(|v| {
                v.ieee_address == d.ieee_address
                    && v.is_child == d.is_child
                    && v.nwk_address == d.nwk_address
                    && match (&d.link_key, &v.link_key) {
                        (None, None) => true,
                        (Some(k), Some(r)) => k.key.same(&r.key) && r.tx_counter >= floor.aps,
                        _ => false,
                    }
            })
        })
        && x.children.len() == e.children.len()
        && x.children.iter().all(|c| {
            e.children.iter().any(|v| {
                c.index == v.index
                    && c.ieee == v.ieee
                    && c.address == v.address
                    && c.node_type == v.node_type
            })
        })
}
