//! Bounded Open Coordinator Backup v1 wire records. Parsing is not restore authority.
//! Protocol reference: https://github.com/zigpy/open-coordinator-backup
//! Original implementation; no upstream application implementation is imported.
use age::secrecy::{ExposeSecret, ExposeSecretMut, SecretBox, SecretString};
use anyhow::{Result, ensure};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use std::{collections::BTreeSet, fmt, io::Read};

pub const LIMIT: usize = 4 * 1024 * 1024;

/// Network/address fields use the portable format's most-significant-byte order.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub struct Hex<const N: usize>(pub [u8; N]);
impl<const N: usize> Serialize for Hex<N> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&hex::encode(self.0))
    }
}
impl<'de, const N: usize> Deserialize<'de> for Hex<N> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Visitor<const N: usize>;
        impl<const N: usize> de::Visitor<'_> for Visitor<N> {
            type Value = Hex<N>;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                write!(f, "exactly {} hexadecimal bytes", N)
            }
            fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
                let mut bytes = [0; N];
                hex::decode_to_slice(value, &mut bytes)
                    .map_err(|_| E::custom("invalid coordinator address"))?;
                Ok(Hex(bytes))
            }
        }
        d.deserialize_str(Visitor::<N>)
    }
}
impl Hex<8> {
    pub fn valid_identity(&self) -> bool {
        self.0 != [0; 8] && self.0 != [255; 8]
    }
    pub fn external(&self) -> String {
        format!("0x{}", hex::encode(self.0))
    }
}
/// No Debug implementation: key bytes are exposed only explicitly to radio/crypto code.
/// Owned key and serialization scratch storage are cleared when dropped.
pub struct Key(SecretBox<[u8; 16]>);
impl Key {
    pub fn from_bytes(value: &[u8]) -> Result<Self> {
        ensure!(value.len() == 16, "invalid coordinator key length");
        let mut key = SecretBox::new(Box::new([0; 16]));
        key.expose_secret_mut().copy_from_slice(value);
        Ok(Self(key))
    }
    pub fn generate() -> Self {
        use rand::RngCore;
        let mut key = SecretBox::new(Box::new([0; 16]));
        rand::rng().fill_bytes(key.expose_secret_mut());
        Self(key)
    }
    pub fn bytes(&self) -> &[u8; 16] {
        self.0.expose_secret()
    }
    pub fn same(&self, other: &Self) -> bool {
        use subtle::ConstantTimeEq;
        bool::from(self.bytes().ct_eq(other.bytes()))
    }
}
impl Serialize for Key {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let text = SecretString::from(hex::encode(self.bytes()));
        s.serialize_str(text.expose_secret())
    }
}
impl<'de> Deserialize<'de> for Key {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl de::Visitor<'_> for Visitor {
            type Value = Key;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a 128-bit hexadecimal coordinator key")
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Key, E> {
                let mut key = SecretBox::new(Box::new([0; 16]));
                hex::decode_to_slice(v, key.expose_secret_mut())
                    .map_err(|_| E::custom("invalid coordinator key"))?;
                Ok(Key(key))
            }
        }
        d.deserialize_str(Visitor)
    }
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Metadata {
    pub format: String,
    pub version: u8,
    pub source: String,
    /// Portable v1 defines this as non-critical originating-application metadata.
    /// Ignore it without retaining arbitrary secrets or treating it as authority.
    #[serde(default, skip_serializing)]
    pub internal: Option<de::IgnoredAny>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NetworkKey {
    pub key: Key,
    pub sequence_number: u8,
    pub frame_counter: u32,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinkKey {
    pub key: Key,
    pub rx_counter: u32,
    pub tx_counter: u32,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Device {
    pub ieee_address: Hex<8>,
    pub nwk_address: Option<Hex<2>>,
    #[serde(default = "child")]
    pub is_child: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link_key: Option<LinkKey>,
}
fn child() -> bool {
    true
}
#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StackSpecific {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zstack: Option<Zstack>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ezsp: Option<Ezsp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zhs: Option<Box<Zhs>>,
}
/// ZigbeeHostStack state the portable fields cannot carry. The portable network frame
/// counter and every link-key transmit counter are the host's durable reservation, which
/// bounds every counter it used: NWK and APS security share one counter.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Zhs {
    /// The Trust Center link key devices join with.
    pub tc_link_key: Key,
    /// The APS counter the next start uses, past every APS counter used before.
    pub aps_next: u8,
    /// The radio co-processor the network was moved to, when not the one whose address it
    /// uses as its coordinator address.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub radio: Option<Hex<8>>,
    /// A channel change whose announcements may have started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_change: Option<ZhsChannelChange>,
    /// A PAN identifier change whose announcements may have started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pan_change: Option<ZhsPanChange>,
    /// A network key update recorded before the new key left the host; the portable network
    /// key is still the active one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_update: Option<ZhsKeyUpdate>,
    /// The network key the active one replaced, still accepted from devices that have not
    /// switched yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_key: Option<ZhsPreviousKey>,
    /// One entry for every portable device record.
    pub devices: Vec<ZhsDevice>,
}
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ZhsChannelChange {
    pub channel: u8,
    pub update_id: u8,
}
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ZhsPanChange {
    pub pan_id: u16,
    pub update_id: u8,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ZhsKeyUpdate {
    pub key: Key,
    pub sequence_number: u8,
    /// Every device was sent the key; the switch may have been announced.
    pub switching: bool,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ZhsPreviousKey {
    pub key: Key,
    pub sequence_number: u8,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ZhsDevice {
    pub ieee_address: Hex<8>,
    /// IEEE 802.15.4 capability information from the device's association or announcement.
    pub capability: u8,
    /// The device's link key came from Zigbee 4.0 key negotiation.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub negotiated: bool,
    /// The device's Zigbee 4.0 authentication token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authentication_token: Option<Key>,
    /// The last NWK frame counter accepted from the device.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incoming_counter: Option<u32>,
    /// The last NWK frame counter accepted under the key being distributed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_key_counter: Option<u32>,
    /// The last NWK frame counter accepted under the previous network key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_key_counter: Option<u32>,
    /// The End Device Timeout Request value of an end-device child of the coordinator.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<u8>,
    /// A Zigbee Direct Virtual Device, which receives a Basic Authorization Key instead of the
    /// network key.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub virtual_device: bool,
}
impl Zhs {
    fn validate(&self, backup: &Backup) -> Result<()> {
        let portable: BTreeSet<_> = backup.devices.iter().map(|d| d.ieee_address).collect();
        let mut listed = BTreeSet::new();
        ensure!(
            self.devices.len() == backup.devices.len()
                && self
                    .devices
                    .iter()
                    .all(|d| portable.contains(&d.ieee_address) && listed.insert(d.ieee_address)),
            "host stack device records disagree with the portable devices"
        );
        // The host addresses a device by its short address. One the network was moved with
        // but its source never addressed (an EmberZNet router) is held until it is heard: it
        // is no child of the coordinator and has sent no frame, so it has no frame counter,
        // end-device timeout or virtual role.
        let unaddressed: BTreeSet<_> = backup
            .devices
            .iter()
            .filter(|d| d.nwk_address.is_none())
            .map(|d| d.ieee_address)
            .collect();
        ensure!(
            backup
                .devices
                .iter()
                .all(|d| d.nwk_address.is_some() || !d.is_child)
                && self
                    .devices
                    .iter()
                    .filter(|d| unaddressed.contains(&d.ieee_address))
                    .all(|d| {
                        d.incoming_counter.is_none()
                            && d.next_key_counter.is_none()
                            && d.previous_key_counter.is_none()
                            && d.timeout.is_none()
                            && !d.virtual_device
                    }),
            "a host stack device without its network address is a child or has records of one heard"
        );
        ensure!(
            self.radio
                .is_none_or(|r| r.valid_identity() && r != backup.coordinator_ieee)
                && self.channel_change.is_none_or(|c| {
                    (11..=26).contains(&c.channel) && c.channel != backup.channel
                }),
            "invalid host stack radio or channel change"
        );
        let sequence = backup.network_key.sequence_number;
        let pan = u16::from_be_bytes(backup.pan_id.0);
        ensure!(
            self.pan_change
                .is_none_or(|c| c.pan_id != pan && c.pan_id != 0xffff)
                && self
                    .key_update
                    .as_ref()
                    .is_none_or(|u| u.sequence_number == sequence.wrapping_add(1))
                && self
                    .previous_key
                    .as_ref()
                    .is_none_or(|p| p.sequence_number == sequence.wrapping_sub(1)),
            "invalid host stack PAN identifier change or network key update"
        );
        // One change of the network at a time; counters under a key the record does not
        // hold are contradictory.
        ensure!(
            [
                self.channel_change.is_some(),
                self.pan_change.is_some(),
                self.key_update.is_some()
            ]
            .into_iter()
            .filter(|c| *c)
            .count()
                <= 1
                && !(self.key_update.is_some() && self.previous_key.is_some())
                && self.devices.iter().all(|d| {
                    (d.next_key_counter.is_none() || self.key_update.is_some())
                        && (d.previous_key_counter.is_none() || self.previous_key.is_some())
                        && d.timeout.is_none_or(|t| t <= 14)
                }),
            "contradictory host stack network changes"
        );
        Ok(())
    }
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Zstack {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tclk_seed: Option<Key>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ezsp {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hashed_tclk: Option<Key>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Backup {
    pub metadata: Metadata,
    #[serde(default)]
    pub stack_specific: StackSpecific,
    pub coordinator_ieee: Hex<8>,
    pub pan_id: Hex<2>,
    pub extended_pan_id: Hex<8>,
    pub channel: u8,
    pub channel_mask: Vec<u8>,
    pub security_level: u8,
    pub nwk_update_id: u8,
    pub network_key: NetworkKey,
    pub devices: Vec<Device>,
}
impl Backup {
    /// The input buffer is cleared on return, including failed parse paths.
    /// Public errors deliberately exclude parser excerpts and key material.
    pub fn read(input: &mut dyn Read) -> Result<Self> {
        let mut bytes = SecretBox::new(Box::new(Vec::new()));
        input
            .take(LIMIT as u64 + 1)
            .read_to_end(bytes.expose_secret_mut())
            .map_err(|_| anyhow::anyhow!("coordinator backup input failed"))?;
        Self::from_bytes(bytes.expose_secret())
    }
    pub(crate) fn from_bytes(bytes: &[u8]) -> Result<Self> {
        ensure!(
            bytes.len() <= LIMIT && crate::json_input::allowed(bytes),
            "coordinator backup size/nesting exceeds bound"
        );
        let backup: Self = serde_json::from_slice(bytes)
            .map_err(|_| anyhow::anyhow!("invalid or unsupported coordinator backup records"))?;
        backup.validate()?;
        Ok(backup)
    }
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.metadata.format == "zigpy/open-coordinator-backup"
                && self.metadata.version == 1
                && self.metadata.source.len() <= 256
                && self
                    .metadata
                    .source
                    .split_once('@')
                    .is_some_and(|(name, version)| !name.is_empty() && !version.is_empty())
                && !self.metadata.source.chars().any(char::is_control),
            "invalid coordinator backup provenance"
        );
        ensure!(
            self.coordinator_ieee.valid_identity()
                && self.extended_pan_id.valid_identity()
                && self.pan_id.0 != [255; 2]
                && (11..=26).contains(&self.channel)
                && self.security_level <= 7
                && (1..=16).contains(&self.channel_mask.len())
                && self.channel_mask.iter().all(|c| (11..=26).contains(c))
                && self.channel_mask.contains(&self.channel)
                && self.channel_mask.iter().collect::<BTreeSet<_>>().len()
                    == self.channel_mask.len(),
            "invalid coordinator network fields"
        );
        ensure!(
            self.devices.len() <= 1000,
            "coordinator backup exceeds device capacity"
        );
        let mut ieee = BTreeSet::new();
        for device in &self.devices {
            ensure!(
                device.ieee_address.valid_identity()
                    && device.ieee_address != self.coordinator_ieee
                    && ieee.insert(device.ieee_address)
                    && device
                        .nwk_address
                        .is_none_or(|v| (1..=0xfff7).contains(&u16::from_be_bytes(v.0))),
                "invalid or duplicate coordinator device identity"
            );
        }
        // Historic short addresses can collide after address churn. They are hints,
        // never authoritative identity or an excuse to discard a device's link key.
        if let Some(zhs) = &self.stack_specific.zhs {
            ensure!(
                self.stack_specific.zstack.is_none() && self.stack_specific.ezsp.is_none(),
                "foreign coordinator security extension"
            );
            zhs.validate(self)?;
        }
        Ok(())
    }
    pub fn identity(&self) -> crate::model::CoordinatorIdentity {
        crate::model::CoordinatorIdentity {
            coordinator_ieee: self.coordinator_ieee.external(),
            extended_pan_id: self.extended_pan_id.external(),
            pan_id: u16::from_be_bytes(self.pan_id.0),
        }
    }
    pub fn matches_application(&self, network: &crate::model::Network) -> bool {
        network.channel == self.channel
            && network.coordinator_identity.as_ref().is_some_and(|n| {
                n.coordinator_ieee
                    .eq_ignore_ascii_case(&self.coordinator_ieee.external())
                    && n.extended_pan_id
                        .eq_ignore_ascii_case(&self.extended_pan_id.external())
                    && n.pan_id == u16::from_be_bytes(self.pan_id.0)
            })
    }
}
