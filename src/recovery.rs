//! Private coordinator checkpoints and durable restore intent. No plaintext API representation.
use crate::{
    backup_radio::SecretBytes,
    coordinator_backup::Backup,
    model::{Inventory, Network, Operation},
};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
pub const METADATA_LIMIT: usize = 4096;
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Metadata {
    pub network_id: Uuid,
    pub coordinator_id: Uuid,
    pub backend: String,
    pub firmware: String,
    pub captured_at: String,
    pub sha256: String,
    /// Cleared durably before ordinary radio ownership can use additional counters.
    pub restorable: bool,
}
pub fn digest_valid(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|v| v.is_ascii_digit() || (b'a'..=b'f').contains(&v))
}
impl Metadata {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            !self.network_id.is_nil()
                && !self.coordinator_id.is_nil()
                && matches!(
                    self.backend.as_str(),
                    "emulator" | "znp" | "ezsp" | "ember" | "espzb" | "deconz" | "xbee" | "zhs"
                )
                && !self.firmware.is_empty()
                && self.firmware.len() <= 128
                && !self.firmware.chars().any(char::is_control)
                && self.captured_at.len() <= 64
                && chrono::DateTime::parse_from_rfc3339(&self.captured_at).is_ok()
                && digest_valid(&self.sha256),
            "invalid private checkpoint metadata"
        );
        Ok(())
    }
}
pub struct Checkpoint {
    pub metadata: Metadata,
    pub security: Backup,
    pub native: Option<Box<crate::backup_native_ember::Extra>>,
}
impl Checkpoint {
    /// Occupied entries of an Ember coordinator's link-key table at capture.
    pub(crate) fn key_table(&self) -> Option<crate::model::KeyTable> {
        self.native.as_ref().map(|n| crate::model::KeyTable {
            used: (n.link_metadata.len() + n.authentication_tokens.len()) as u16,
            size: n.key_table_capacity,
            captured_at: self.metadata.captured_at.clone(),
        })
    }
    /// The security counters and key facts the checkpoint recorded, without key material.
    pub(crate) fn security_state(&self) -> crate::model::SecurityState {
        let b = &self.security;
        crate::model::SecurityState {
            captured_at: self.metadata.captured_at.clone(),
            network_key_sequence: b.network_key.sequence_number,
            nwk_frame_counter: b.network_key.frame_counter,
            aps_frame_counter: self.native.as_ref().map(|n| n.aps_frame_counter),
            hashed_trust_center_link_key: matches!(
                self.metadata.backend.as_str(),
                "ezsp" | "ember"
            )
            .then(|| {
                b.stack_specific
                    .ezsp
                    .as_ref()
                    .is_some_and(|e| e.hashed_tclk.is_some())
            }),
            device_link_keys: b.devices.iter().filter(|d| d.link_key.is_some()).count() as u16,
        }
    }
    pub(crate) fn allocation_cost(&self) -> usize {
        let b = &self.security;
        let m = &self.metadata;
        std::mem::size_of::<Self>()
            + m.backend.capacity()
            + m.firmware.capacity()
            + m.captured_at.capacity()
            + m.sha256.capacity()
            + b.metadata.format.capacity()
            + b.metadata.source.capacity()
            + b.channel_mask.capacity()
            + b.devices.capacity() * std::mem::size_of::<crate::coordinator_backup::Device>()
            + 64 * (b.devices.len() + 4)
            + self.native.as_ref().map_or(0, |n| {
                std::mem::size_of_val(n.as_ref())
                    + n.link_metadata.capacity()
                        * std::mem::size_of::<crate::backup_native_ember::LinkMetadata>()
                    + n.children.capacity()
                        * std::mem::size_of::<crate::backup_native_ember::Child>()
                    + 128
            })
    }

    pub fn encoded(&mut self) -> Result<SecretBytes> {
        use sha2::{Digest, Sha256};
        self.security.validate()?;
        let mut bytes = SecretBytes::default();
        match &self.native {
            Some(native) => {
                ensure!(
                    matches!(self.metadata.backend.as_str(), "ezsp" | "ember")
                        && self.metadata.firmware
                            == format!("EZSP/{}/{:04x}", native.protocol, native.stack_version),
                    "native checkpoint backend or firmware mismatch"
                );
                native.write(&self.security, &mut bytes)?;
            }
            None => {
                ensure!(
                    !matches!(self.metadata.backend.as_str(), "ezsp" | "ember"),
                    "native checkpoint companion missing"
                );
                serde_json::to_writer(&mut bytes, &self.security)?;
            }
        }
        self.metadata.sha256 = hex::encode(Sha256::digest(bytes.bytes()));
        self.metadata.validate()?;
        Ok(bytes)
    }
    pub fn matches_network(&self, network: &Network) -> bool {
        self.mismatch(network).is_none()
    }
    /// Whether this checkpoint, the network's latest, shows that a copy of the network on its
    /// assigned radio (the registered radio `radio`, driven by `backend`) is older than the
    /// network: the checkpoint is of the network as it is now and was taken with another radio
    /// type or, for a radio that holds its network itself, on another registered radio. Every
    /// completed move saves the destination's readback as the checkpoint, and every Stop
    /// captures the radio the network ran on, so such a copy predates a move away and its
    /// counters are behind the ones the network used since. A host-stack network's only record
    /// is on this host, whichever radio co-processor serves it.
    pub fn outdates(&self, network: &Network, backend: &str, radio: Uuid) -> bool {
        if self.metadata.network_id != network.id
            || network.coordinator_identity.as_ref() != Some(&self.security.identity())
        {
            return false;
        }
        let family = crate::coordinator_migration::family;
        family(&self.metadata.backend) != family(backend)
            || backend != "zhs" && self.metadata.coordinator_id != radio
    }
    /// The first field that differs from the network, for diagnostics without key material.
    pub fn mismatch(&self, network: &Network) -> Option<&'static str> {
        if self.metadata.network_id != network.id {
            Some("network_id")
        } else if self.metadata.backend != network.backend {
            Some("backend")
        } else if self.metadata.coordinator_id
            != network
                .identity_coordinator_id
                .or(network.coordinator_id)
                .unwrap_or(network.id)
        {
            Some("coordinator_id")
        } else if network.channel != self.security.channel {
            Some("channel")
        } else if !self.security.matches_application(network) {
            Some("coordinator_identity")
        } else {
            None
        }
    }
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Intent {
    pub operation_id: Uuid,
    pub source: Metadata,
    pub target_coordinator_id: Uuid,
    pub target_backend: String,
    pub target_fingerprint: String,
    pub created_at: String,
    /// The target radio's own address when it takes over without the source coordinator's
    /// address; the restored state then answers with this address instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_coordinator_ieee: Option<String>,
    /// Outgoing counters that attempts of this restore used or may have used under the network
    /// key; absent until the first attempt authorizes its writes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempts: Option<Attempts>,
}
/// Added to the counters of an attempt whose radio was not measured after it stopped, beyond
/// one counter per started millisecond since the attempt began: the 1,024 queued frames of the
/// measured rule, one 4,096-frame block an EmberZNet counter token resumes above a written
/// floor after a reset, and the 2,500-frame margin of firmware that saves counters periodically.
pub const UNMEASURED_ALLOWANCE: u64 = 1024 + 4096 + 2500;
/// What the attempts of an unfinished restore spent under the network key. Every later attempt
/// of the restore, and a move that replaces it, writes its outgoing counters at or above
/// [`Attempts::floor`], so no counter an earlier attempt used is used again under the same key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Attempts {
    /// Exclusive NWK and APS limits above every outgoing counter an attempt started from, read
    /// back, or found once its radio's network was stopped.
    pub counters: crate::backup_native_ember::CounterBound,
    /// When the latest attempt authorized its first radio write, while no measurement after
    /// its radio stopped bounds what it sent: from `counters`, the radio may have transmitted
    /// until a later inspection found it stopped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub running_since: Option<String>,
}
impl Attempts {
    /// `earlier` with an attempt's `counters` added, each limit kept at the higher value, and
    /// `running_since` the latest attempt's.
    pub fn with(
        earlier: Option<&Self>,
        counters: crate::backup_native_ember::CounterBound,
        running_since: Option<String>,
    ) -> Self {
        Self {
            counters: earlier.map_or(counters, |e| e.counters.higher(counters)),
            running_since,
        }
    }
    /// The lowest outgoing counters the next attempt may use at `now`, once an inspection found
    /// the radio stopped: `counters`, plus, while the latest attempt is unmeasured, one counter
    /// per started millisecond since it began and [`UNMEASURED_ALLOWANCE`]. A clock behind that
    /// start gives no elapsed time (`restore_clock_behind`); limits at the end of the counter
    /// range give no floor (`counter_range_exhausted`).
    pub fn floor(
        &self,
        now: chrono::DateTime<chrono::Utc>,
    ) -> std::result::Result<crate::backup_native_ember::CounterBound, &'static str> {
        let Some(since) = &self.running_since else {
            return Ok(self.counters);
        };
        let since = chrono::DateTime::parse_from_rfc3339(since)
            .map_err(|_| "restore_attempt_invalid")?
            .with_timezone(&chrono::Utc);
        let elapsed = u64::try_from(now.signed_duration_since(since).num_milliseconds())
            .map_err(|_| "restore_clock_behind")?;
        // A secured 2.4 GHz frame needs more than a millisecond of airtime.
        let margin = elapsed
            .checked_add(1)
            .and_then(|v| v.checked_add(UNMEASURED_ALLOWANCE))
            .ok_or("counter_range_exhausted")?;
        let raise = |value: u32| {
            u64::from(value)
                .checked_add(margin)
                .and_then(|v| u32::try_from(v).ok())
                .filter(|v| *v < u32::MAX)
                .ok_or("counter_range_exhausted")
        };
        Ok(crate::backup_native_ember::CounterBound {
            network: raise(self.counters.network)?,
            aps: raise(self.counters.aps)?,
        })
    }
    fn valid(&self) -> bool {
        self.counters.network < u32::MAX
            && self.counters.aps < u32::MAX
            && self
                .running_since
                .as_deref()
                .is_none_or(|t| t.len() <= 64 && chrono::DateTime::parse_from_rfc3339(t).is_ok())
    }
}
/// Parses the external `0x...` coordinator address form.
pub fn ieee(value: &str) -> Option<crate::coordinator_backup::Hex<8>> {
    let mut bytes = [0; 8];
    hex::decode_to_slice(value.strip_prefix("0x")?, &mut bytes).ok()?;
    let address = crate::coordinator_backup::Hex(bytes);
    address.valid_identity().then_some(address)
}
impl Intent {
    pub fn validate(&self) -> Result<()> {
        self.source.validate()?;
        ensure!(
            !self.operation_id.is_nil()
                && !self.target_coordinator_id.is_nil()
                && matches!(
                    self.target_backend.as_str(),
                    "emulator" | "znp" | "ezsp" | "ember" | "espzb" | "deconz" | "xbee" | "zhs"
                )
                && digest_valid(&self.target_fingerprint)
                && self.created_at.len() <= 64
                && chrono::DateTime::parse_from_rfc3339(&self.created_at).is_ok()
                && self
                    .target_coordinator_ieee
                    .as_deref()
                    .is_none_or(|v| v.len() == 18 && ieee(v).is_some())
                && self.attempts.as_ref().is_none_or(Attempts::valid),
            "invalid restore intent"
        );
        Ok(())
    }
}
pub struct Pending {
    pub intent: Intent,
    pub security: Backup,
    pub native: Option<Box<crate::backup_native_ember::Extra>>,
}
pub enum Change {
    Snapshot {
        expected: i64,
        value: Box<Checkpoint>,
        operation: Box<Operation>,
    },
    Checkpoint {
        expected: i64,
        value: Box<Checkpoint>,
    },
    Read {
        network: Uuid,
        previous: bool,
    },
    Invalidate {
        network: Uuid,
    },
    BeginSaved {
        expected: i64,
        intent: Box<Intent>,
        operation: Box<Operation>,
    },
    Begin {
        expected: i64,
        intent: Box<Intent>,
        security: Box<Backup>,
        native: Option<Box<crate::backup_native_ember::Extra>>,
        operation: Box<Operation>,
    },
    Pending {
        network: Uuid,
    },
    /// What the attempts of the unfinished restore of `operation` spent ([`Attempts`]), saved
    /// with its pinned intent before an attempt writes and after it fails. Its limits never go
    /// below the ones saved.
    Attempt {
        network: Uuid,
        operation: Uuid,
        attempts: Attempts,
    },
    /// An unfinished restore whose radio holds nothing of it is replaced by a newly reviewed
    /// one: the pending intent of `previous` is removed and its receipt `superseded` saved as
    /// ended, with the new intent and its running receipt, in one transaction.
    Replace {
        expected: i64,
        previous: Uuid,
        intent: Box<Intent>,
        security: Box<Backup>,
        native: Option<Box<crate::backup_native_ember::Extra>>,
        operation: Box<Operation>,
        superseded: Box<Operation>,
    },
    Finish {
        operation: Box<Operation>,
        reconciliation: Option<Box<Operation>>,
        checkpoint: Box<Checkpoint>,
        inventory: Box<Inventory>,
    },
    /// A recovery whose writer failed before its first radio write ends: the intent it
    /// journaled is removed and its failed receipt saved, in one transaction.
    Release {
        operation: Box<Operation>,
    },
}
impl Change {
    pub fn read_only(&self) -> bool {
        matches!(self, Self::Read { .. } | Self::Pending { .. })
    }
}
pub enum Outcome {
    None,
    Checkpoint(Option<Box<Checkpoint>>),
    Pending(Option<Box<Pending>>),
    Finished(Box<Inventory>),
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const NETWORK: Uuid = Uuid::from_u128(1);
    /// The radio the network is assigned to and another registered radio.
    const ASSIGNED: Uuid = Uuid::from_u128(2);
    const OTHER: Uuid = Uuid::from_u128(3);

    fn network() -> Network {
        serde_json::from_value(json!({"id":NETWORK,"name":"Moved","backend":"znp","state":"stopped","revision":"1","channel":15,
            "coordinator_id":ASSIGNED,"coordinator_identity":{"coordinator_ieee":"0x00124b0000000001","extended_pan_id":"0x00124b0000000002","pan_id":6754}})).unwrap()
    }
    fn checkpoint(backend: &str, radio: Uuid, coordinator: &str) -> Checkpoint {
        Checkpoint {
            metadata: Metadata {
                network_id: NETWORK,
                coordinator_id: radio,
                backend: backend.into(),
                firmware: "test@1".into(),
                captured_at: crate::model::now(),
                sha256: String::new(),
                restorable: true,
            },
            security: serde_json::from_value(json!({"metadata":{"format":"zigpy/open-coordinator-backup","version":1,"source":"zeesm-test@1"},
                "coordinator_ieee":coordinator,"pan_id":"1a62","extended_pan_id":"00124b0000000002","channel":15,"channel_mask":[15],"security_level":5,"nwk_update_id":0,
                "network_key":{"key":"00112233445566778899aabbccddeeff","sequence_number":0,"frame_counter":5000},"devices":[]})).unwrap(),
            native: None,
        }
    }

    #[test]
    fn a_checkpoint_from_another_radio_type_or_radio_outdates_the_assigned_radios_copy() {
        let n = network();
        let latest = |backend, radio| checkpoint(backend, radio, "00124b0000000001");
        // Taken on the assigned radio with its driver family: the copy there is the network.
        assert!(!latest("znp", ASSIGNED).outdates(&n, "znp", ASSIGNED));
        assert!(!latest("ember", ASSIGNED).outdates(&n, "ezsp", ASSIGNED));
        // Another radio type: the network moved away from this radio and back in its settings.
        for (from, to) in [
            ("znp", "zhs"),
            ("zhs", "znp"),
            ("ezsp", "znp"),
            ("znp", "ember"),
            ("deconz", "espzb"),
            ("espzb", "deconz"),
            ("zhs", "deconz"),
        ] {
            assert!(
                latest(from, ASSIGNED).outdates(&n, to, ASSIGNED),
                "{from} to {to}"
            );
            assert!(
                latest(from, OTHER).outdates(&n, to, ASSIGNED),
                "{from} to {to}"
            );
        }
        // The same type on another radio, which took the network's address in a move.
        for backend in ["znp", "ember", "deconz", "espzb"] {
            assert!(
                latest(backend, OTHER).outdates(&n, backend, ASSIGNED),
                "{backend}"
            );
            assert!(
                !latest(backend, OTHER).outdates(&n, backend, OTHER),
                "{backend}"
            );
        }
        // The host keeps a host-stack network's only record, whichever radio co-processor serves
        // it.
        assert!(!latest("zhs", OTHER).outdates(&n, "zhs", ASSIGNED));
        // A checkpoint of the network's earlier identity, or of another network, says nothing
        // about the network as it is.
        assert!(!checkpoint("zhs", OTHER, "00124b00000000ff").outdates(&n, "znp", ASSIGNED));
        let mut elsewhere = latest("zhs", OTHER);
        elsewhere.metadata.network_id = OTHER;
        assert!(!elsewhere.outdates(&n, "znp", ASSIGNED));
        let mut unidentified = network();
        unidentified.coordinator_identity = None;
        assert!(!latest("zhs", OTHER).outdates(&unidentified, "znp", ASSIGNED));
    }

    fn bound(network: u32, aps: u32) -> crate::backup_native_ember::CounterBound {
        crate::backup_native_ember::CounterBound { network, aps }
    }

    #[test]
    fn a_retry_floor_covers_measured_attempts_and_the_time_an_unmeasured_one_may_have_run() {
        let at = |text: &str| {
            chrono::DateTime::parse_from_rfc3339(text)
                .unwrap()
                .with_timezone(&chrono::Utc)
        };
        let now = at("2026-10-17T12:00:10.000Z");
        // A measured attempt: its limits are the floor, whenever the retry runs.
        let measured = Attempts {
            counters: bound(1_021_427_714, 1_021_427_713),
            running_since: None,
        };
        assert_eq!(
            measured.floor(now).unwrap(),
            bound(1_021_427_714, 1_021_427_713)
        );
        // Unmeasured, it began 10 s before the retry: one counter per started millisecond and
        // the allowance for queued frames, a token block and periodic saving.
        let running = Attempts {
            counters: bound(249_371, 249_380),
            running_since: Some("2026-10-17T12:00:00.000Z".into()),
        };
        let margin = 10_001 + UNMEASURED_ALLOWANCE as u32;
        assert_eq!(
            running.floor(now).unwrap(),
            bound(249_371 + margin, 249_380 + margin)
        );
        // A later retry adds the time since too.
        assert_eq!(
            running.floor(at("2026-10-17T12:01:00.000Z")).unwrap(),
            bound(249_371 + margin + 50_000, 249_380 + margin + 50_000)
        );
        // A clock behind the attempt's start, and a floor past the counter range, give none.
        assert_eq!(
            running.floor(at("2026-10-17T11:59:59.000Z")),
            Err("restore_clock_behind")
        );
        let late = Attempts {
            counters: bound(u32::MAX - 100, 5),
            running_since: Some("2026-10-17T12:00:00.000Z".into()),
        };
        assert_eq!(late.floor(now), Err("counter_range_exhausted"));
        // Adding an attempt never lowers a limit; the latest attempt's start replaces the
        // earlier one, and a measured attempt clears it.
        let added = Attempts::with(
            Some(&running),
            bound(300_000, 100),
            Some("2026-10-17T12:00:05.000Z".into()),
        );
        assert_eq!(added.counters, bound(300_000, 249_380));
        assert_eq!(
            added.running_since.as_deref(),
            Some("2026-10-17T12:00:05.000Z")
        );
        let stopped = Attempts::with(Some(&added), bound(310_000, 310_000), None);
        assert_eq!(stopped.floor(now).unwrap(), bound(310_000, 310_000));
    }

    #[test]
    fn an_intent_refuses_attempt_limits_at_the_end_of_the_range_or_an_invalid_start() {
        let mut source = checkpoint("ezsp", ASSIGNED, "00124b0000000001").metadata;
        source.sha256 = "a".repeat(64);
        let intent = |attempts| Intent {
            operation_id: Uuid::from_u128(9),
            source: source.clone(),
            target_coordinator_id: ASSIGNED,
            target_backend: "ember".into(),
            target_fingerprint: "b".repeat(64),
            created_at: crate::model::now(),
            target_coordinator_ieee: None,
            attempts,
        };
        assert!(intent(None).validate().is_ok());
        let valid = Attempts {
            counters: bound(5, 6),
            running_since: Some(crate::model::now()),
        };
        assert!(intent(Some(valid.clone())).validate().is_ok());
        for invalid in [
            Attempts {
                counters: bound(u32::MAX, 6),
                ..valid.clone()
            },
            Attempts {
                counters: bound(5, u32::MAX),
                ..valid.clone()
            },
            Attempts {
                running_since: Some("yesterday".into()),
                ..valid.clone()
            },
        ] {
            assert!(intent(Some(invalid)).validate().is_err());
        }
    }
}
