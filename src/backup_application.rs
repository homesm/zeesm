//! Logical per-network backup records. Host credentials and transient observations
//! have no record representation and therefore cannot enter this stream.
use crate::model::*;
use anyhow::{Context, Result, ensure};
use serde::de::DeserializeOwned;
use std::{
    collections::BTreeSet,
    io::{Read, Write},
};
use uuid::Uuid;
const RECORD_BYTES: usize = 256 * 1024;
const RECORDS: usize = 8192;
const TOTAL_BYTES: usize = 128 * 1024 * 1024;

pub struct Snapshot {
    pub inventory: Inventory,
}
impl Snapshot {
    pub fn capture(source: &Inventory, network: Uuid) -> Result<Self> {
        let value = source
            .networks
            .get(&network)
            .context("backup network missing")?;
        ensure!(
            value.state == "stopped" && value.lifecycle_operation.is_none(),
            "backup requires a stopped network"
        );
        ensure!(
            !source
                .group_intents
                .values()
                .any(|i| i.group.network_id == network)
                && !source
                    .binding_intents
                    .values()
                    .any(|i| i.binding.network_id == network)
                && !source
                    .scene_intents
                    .values()
                    .any(|i| i.scene.network_id == network),
            "pending management intent needs reconciliation before backup"
        );
        let resources = source
            .resources
            .iter()
            .filter(|(_, r)| r.network_id == network)
            .map(|(id, r)| (*id, r.clone()))
            .collect::<std::collections::BTreeMap<_, _>>();
        let result = Self {
            inventory: Inventory {
                catalog_revision: source.catalog_revision.clone(),
                networks: std::iter::once((network, value.clone())).collect(),
                descriptors: source
                    .descriptors
                    .iter()
                    .filter(|(id, _)| resources.contains_key(id))
                    .map(|(id, v)| (*id, v.clone()))
                    .collect(),
                // Setup is re-applied after restore: bindings target the restored coordinator.
                device_setup: Default::default(),
                profile_assignments: source
                    .profile_assignments
                    .iter()
                    .filter(|(id, _)| resources.contains_key(id))
                    .map(|(id, v)| (*id, v.clone()))
                    .collect(),
                resources: resources.into_iter().collect(),
                removed_resources: source
                    .removed_resources
                    .iter()
                    .filter(|(_, r)| r.resource.network_id == network)
                    .map(|(id, v)| (*id, v.clone()))
                    .collect(),
                groups: source
                    .groups
                    .iter()
                    .filter(|(_, r)| r.network_id == network)
                    .map(|(id, v)| (*id, v.clone()))
                    .collect(),
                removed_groups: source
                    .removed_groups
                    .iter()
                    .filter(|(_, r)| r.group.network_id == network)
                    .map(|(id, v)| (*id, v.clone()))
                    .collect(),
                bindings: source
                    .bindings
                    .iter()
                    .filter(|(_, r)| r.network_id == network)
                    .map(|(id, v)| (*id, v.clone()))
                    .collect(),
                scenes: source
                    .scenes
                    .iter()
                    .filter(|(_, r)| r.network_id == network)
                    .map(|(id, v)| (*id, v.clone()))
                    .collect(),
                ..Default::default()
            },
        };
        let result = Self {
            inventory: result.into_candidate()?,
        };
        Ok(result)
    }
    pub fn validate(&self) -> Result<()> {
        let i = &self.inventory;
        ensure!(
            i.networks.len() == 1
                && i.resources.len() <= 1000
                && i.removed_resources.len() <= 1000
                && i.groups.len() + i.removed_groups.len() <= 256
                && i.bindings.len() <= 512
                && i.scenes.len() <= 256
                && i.managed_credentials.is_empty()
                && i.browser_password.is_none()
                && i.revoked_principals.is_empty()
                && i.bridge_requests.is_empty()
                && i.state.is_empty()
                && i.topology.is_empty()
                && i.group_intents.is_empty()
                && i.binding_intents.is_empty()
                && i.scene_intents.is_empty()
                && i.replacements.is_empty(),
            "backup application bounds/exclusions violated"
        );
        let (&network, n) = i.networks.first_key_value().unwrap();
        ensure!(
            network == n.id
                && !network.is_nil()
                && (11..=26).contains(&n.channel)
                && matches!(
                    n.backend.as_str(),
                    "emulator" | "ezsp" | "ember" | "espzb" | "znp" | "deconz" | "xbee" | "zhs"
                )
                && valid_revision(&n.revision)
                && !n.name.trim().is_empty()
                && n.name.len() <= 512
                && n.coordinator_identity
                    .as_ref()
                    .is_some_and(|id| crate::topology::ieee(&id.coordinator_ieee)
                        && crate::topology::ieee(&id.extended_pan_id)),
            "invalid backup network identity"
        );
        let mut components = BTreeSet::new();
        let mut ieee_addresses = BTreeSet::new();
        let mut identifiers = BTreeSet::from([network]);
        for (&id, r) in i
            .resources
            .iter()
            .chain(i.removed_resources.iter().map(|(id, r)| (id, &r.resource)))
        {
            ensure!(
                id == r.id
                    && !id.is_nil()
                    && r.network_id == network
                    && identifiers.insert(id)
                    && valid_revision(&r.revision)
                    && !r.name.is_empty()
                    && r.name.len() <= 512
                    && r.manufacturer.len() <= 512
                    && r.model.len() <= 512
                    && r.profile_id.len() <= 512
                    && r.components.len() <= 32
                    && r.external_ids.ieee().is_some_and(crate::topology::ieee),
                "invalid backup device record"
            );
            ensure!(
                ieee_addresses.insert(r.external_ids.ieee().unwrap().to_ascii_lowercase()),
                "duplicate backup IEEE identity"
            );
            let mut keys = BTreeSet::new();
            for c in &r.components {
                ensure!(
                    !c.id.is_nil()
                        && identifiers.insert(c.id)
                        && keys.insert(c.key.as_str())
                        && components.insert(c.id)
                        && (1..=240).contains(&c.endpoint)
                        && !c.key.is_empty()
                        && c.key.len() <= 512
                        && c.capabilities.len() <= 64,
                    "invalid backup component identity"
                );
            }
        }
        for (id, r) in &i.removed_resources {
            ensure!(
                *id == r.id
                    && timestamp(&r.removed_at)
                    && r.descriptor
                        .as_ref()
                        .is_none_or(|d| d.validate() && r.resource.external_ids.ieee_is(&d.ieee))
                    && r.assignment
                        .as_ref()
                        .is_none_or(|p| !p.is_empty() && p.len() <= 512),
                "invalid removed device record"
            );
        }
        for (id, d) in &i.descriptors {
            ensure!(
                i.resources
                    .get(id)
                    .is_some_and(|r| r.external_ids.ieee_is(&d.ieee))
                    && d.validate(),
                "invalid backup descriptor ownership"
            );
        }
        for (id, p) in &i.profile_assignments {
            ensure!(
                i.resources.contains_key(id) && !p.is_empty() && p.len() <= 512,
                "invalid backup profile assignment"
            );
        }
        let mut group_ids = BTreeSet::new();
        let mut zigbee_groups = BTreeSet::new();
        for g in i.groups.values() {
            ensure!(
                zigbee_groups.insert(g.zigbee_group_id),
                "duplicate active Zigbee group ID"
            );
        }
        for g in i.removed_groups.values() {
            ensure!(timestamp(&g.removed_at), "invalid removed group timestamp");
        }
        for (id, g) in i
            .groups
            .iter()
            .chain(i.removed_groups.iter().map(|(id, r)| (id, &r.group)))
        {
            ensure!(
                *id == g.id
                    && !id.is_nil()
                    && g.network_id == network
                    && identifiers.insert(*id)
                    && group_ids.insert(*id)
                    && valid_revision(&g.revision)
                    && !g.name.trim().is_empty()
                    && g.name.len() <= 128
                    && (1..=0xfff7).contains(&g.zigbee_group_id)
                    && g.members.len() <= 32
                    && g.members.len() + g.pending_removals.len() <= 32
                    && unique(g.members.iter().chain(&g.pending_removals).copied())
                    && g.confirmed_members.len() <= 32
                    && g.members
                        .iter()
                        .chain(&g.pending_removals)
                        .all(|id| components.contains(id)),
                "invalid backup group"
            );
        }
        for (id, b) in &i.bindings {
            ensure!(
                *id == b.id
                    && !id.is_nil()
                    && b.removed_at.as_ref().is_none_or(|t| timestamp(t))
                    && (b.status != "removed" || b.removed_at.is_some())
                    && b.network_id == network
                    && identifiers.insert(*id)
                    && valid_revision(&b.revision)
                    && components.contains(&b.source),
                "invalid backup binding"
            );
            let destination = b.destination.id.parse::<Uuid>()?;
            ensure!(
                match b.destination.kind.as_str() {
                    "component" => destination != b.source && components.contains(&destination),
                    "group" => group_ids.contains(&destination),
                    "network" => destination == network,
                    _ => false,
                },
                "invalid backup binding destination"
            );
        }
        let mut device_scenes = BTreeSet::new();
        for (id, s) in &i.scenes {
            ensure!(
                *id == s.id
                    && !id.is_nil()
                    && s.removed_at.as_ref().is_none_or(|t| timestamp(t))
                    && (s.status != "removed" || s.removed_at.is_some())
                    && s.network_id == network
                    && identifiers.insert(*id)
                    && valid_revision(&s.revision)
                    && !s.name.trim().is_empty()
                    && s.name.len() <= 128
                    && s.targets.len() + s.pending_removals.len() <= 32
                    && unique(
                        s.targets
                            .iter()
                            .chain(&s.pending_removals)
                            .map(|v| v.component_id)
                    )
                    && s.target_revisions.len() <= 32
                    && s.target_revisions
                        .iter()
                        .all(|(id, revision)| components.contains(id) && valid_revision(revision))
                    && s.targets
                        .iter()
                        .chain(&s.pending_removals)
                        .all(|v| components.contains(&v.component_id))
                    && s.group_id.is_none_or(|id| group_ids.contains(&id)),
                "invalid backup scene"
            );
            ensure!(
                match s.execution.as_str() {
                    "host" => s.group_id.is_none() && s.zigbee_scene_id.is_none(),
                    "device" =>
                        s.group_id.is_some()
                            && s.zigbee_scene_id.is_some()
                            && (s.status == "removed"
                                || device_scenes.insert((s.group_id, s.zigbee_scene_id))),
                    _ => false,
                },
                "invalid backup scene execution/key"
            );
            for target in s.targets.iter().chain(&s.pending_removals) {
                let values = serde_json::to_value(&target.values)?;
                let (action, arguments, _) = crate::scene_values::command(&values)
                    .map_err(|_| anyhow::anyhow!("invalid backup scene values"))?;
                let request = OperationRequest {
                    request_id: Uuid::nil(),
                    admit_before: now(),
                    target: Target {
                        kind: "component".into(),
                        id: target.component_id.to_string(),
                    },
                    action: action.into(),
                    arguments,
                    timeout_ms: 30000,
                    expected_revision: None,
                    confirm_within_ms: None,
                };
                // Validate stored values against the shared command schema. The
                // installed catalog must independently validate saved capabilities
                // and physical endpoint/group compatibility before activation.
                crate::actions::validate(&request)
                    .map_err(|_| anyhow::anyhow!("invalid backup scene values"))?;
                let expected_keys: &[&str] = match action {
                    "switch.set" => &["on"],
                    "level.set" => &["level"],
                    "color.xy.set" => &["color_x", "color_y"],
                    "color.hs.set" => &["hue", "saturation"],
                    "color.temperature.set" => &["color_temperature_mired"],
                    _ => unreachable!(),
                };
                ensure!(
                    target.values.len() == expected_keys.len()
                        && expected_keys.iter().all(|k| target.values.contains_key(*k)),
                    "invalid backup scene properties"
                );
            }
        }
        Ok(())
    }
    /// Restore callers receive unavailable, unconfirmed candidates, never live evidence.
    pub fn into_candidate(mut self) -> Result<Inventory> {
        self.validate()?;
        for n in self.inventory.networks.values_mut() {
            n.state = "stopped".into();
            n.desired_state = "stopped".into();
            n.autostart = false;
            n.capabilities = None;
            n.diagnostic = None;
            n.error = None;
            n.progress = None;
            n.lifecycle_operation = None;
            n.close_pairing();
            n.coordinator_id = None;
            n.coordinator_name = None;
            n.identity_coordinator_id = None;
        }
        for r in self.inventory.resources.values_mut().chain(
            self.inventory
                .removed_resources
                .values_mut()
                .map(|r| &mut r.resource),
        ) {
            r.availability = "unavailable".into();
        }
        for g in self.inventory.groups.values_mut().chain(
            self.inventory
                .removed_groups
                .values_mut()
                .map(|g| &mut g.group),
        ) {
            g.confirmed_members.clear();
            g.observed_revision = None;
            g.outcomes.clear();
            g.status = "unknown".into();
        }
        for b in self.inventory.bindings.values_mut() {
            b.observed_revision = None;
            if b.status != "removed" {
                b.status = "unknown".into();
            }
        }
        for s in self.inventory.scenes.values_mut() {
            s.observed_revision = None;
            s.outcomes.clear();
            if s.status != "removed" {
                s.status = "unknown".into();
            }
        }
        Ok(self.inventory)
    }
    pub fn write(&self, output: &mut dyn Write) -> Result<()> {
        self.validate()?;
        let i = &self.inventory;
        let count = 2
            + i.resources.len()
            + i.removed_resources.len()
            + i.descriptors.len()
            + i.profile_assignments.len()
            + i.groups.len()
            + i.removed_groups.len()
            + i.bindings.len()
            + i.scenes.len();
        ensure!(count <= RECORDS, "backup record count exceeds bound");
        // CBOR [1, [[tag, bstr(record)], ...]]. One bounded scratch record is reused.
        output.write_all(&[0x82, 1, 0x9a])?;
        output.write_all(&(count as u32).to_be_bytes())?;
        let mut scratch = Buffer(vec![]);
        let mut total = 7usize;
        let mut emit = |tag: u8, encode: &dyn Fn(&mut Buffer) -> Result<()>| -> Result<()> {
            scratch.0.clear();
            encode(&mut scratch)?;
            total += 7 + scratch.0.len();
            ensure!(
                total <= TOTAL_BYTES,
                "backup application exceeds byte bound"
            );
            output.write_all(&[0x82, tag, 0x5a])?;
            output.write_all(&(scratch.0.len() as u32).to_be_bytes())?;
            output.write_all(&scratch.0)?;
            Ok(())
        };
        emit(0, &|w| {
            Ok(ciborium::into_writer(
                i.networks.first_key_value().unwrap().1,
                w,
            )?)
        })?;
        emit(1, &|w| Ok(ciborium::into_writer(&i.catalog_revision, w)?))?;
        macro_rules! values {
            ($tag:expr,$items:expr) => {
                for value in $items.values() {
                    emit($tag, &|w| Ok(ciborium::into_writer(value, w)?))?;
                }
            };
        }
        values!(2, i.resources);
        values!(3, i.removed_resources);
        for value in &i.descriptors {
            emit(4, &|w| Ok(ciborium::into_writer(&value, w)?))?;
        }
        for value in &i.profile_assignments {
            emit(5, &|w| Ok(ciborium::into_writer(&value, w)?))?;
        }
        values!(6, i.groups);
        values!(7, i.removed_groups);
        values!(8, i.bindings);
        values!(9, i.scenes);
        Ok(())
    }
    pub fn read(input: &mut dyn Read) -> Result<Self> {
        let mut prefix = [0; 3];
        input.read_exact(&mut prefix)?;
        ensure!(
            prefix == [0x82, 1, 0x9a],
            "unsupported application record stream"
        );
        let mut word = [0; 4];
        input.read_exact(&mut word)?;
        let count = u32::from_be_bytes(word) as usize;
        ensure!(
            (2..=RECORDS).contains(&count),
            "backup record count exceeds bound"
        );
        let mut i = Inventory::default();
        let mut buffer = vec![];
        let mut total = 7usize;
        let mut last = 0;
        for index in 0..count {
            input.read_exact(&mut prefix)?;
            let tag = prefix[1];
            ensure!(
                prefix[0] == 0x82
                    && prefix[2] == 0x5a
                    && tag <= 9
                    && tag >= last
                    && (index >= 2 || tag == index as u8)
                    && (index < 2 || tag >= 2),
                "invalid backup record ordering/type"
            );
            last = tag;
            input.read_exact(&mut word)?;
            let length = u32::from_be_bytes(word) as usize;
            total = total
                .checked_add(7 + length)
                .context("backup length overflow")?;
            ensure!(
                length > 0 && length <= RECORD_BYTES && total <= TOTAL_BYTES,
                "backup record exceeds byte bound"
            );
            buffer.resize(length, 0);
            input.read_exact(&mut buffer)?;
            inspect(&buffer)?;
            macro_rules! insert {
                ($map:expr,$ty:ty,$key:expr) => {{
                    let value: $ty = decode(&buffer)?;
                    let key = $key(&value);
                    ensure!(
                        $map.insert(key, value).is_none(),
                        "duplicate backup identity"
                    );
                }};
            }
            match tag {
                0 => insert!(i.networks, Network, |v: &Network| v.id),
                1 => i.catalog_revision = decode(&buffer)?,
                2 => insert!(i.resources, Resource, |v: &Resource| v.id),
                3 => insert!(
                    i.removed_resources,
                    RemovedResource,
                    |v: &RemovedResource| v.id
                ),
                4 => {
                    let (id, v): (Uuid, crate::radio::Descriptor) = decode(&buffer)?;
                    ensure!(
                        i.descriptors.insert(id, v).is_none(),
                        "duplicate descriptor"
                    );
                }
                5 => {
                    let (id, v): (Uuid, String) = decode(&buffer)?;
                    ensure!(
                        i.profile_assignments.insert(id, v).is_none(),
                        "duplicate assignment"
                    );
                }
                6 => insert!(i.groups, Group, |v: &Group| v.id),
                7 => insert!(i.removed_groups, RemovedGroup, |v: &RemovedGroup| v
                    .group
                    .id),
                8 => insert!(
                    i.bindings,
                    crate::bindings::Binding,
                    |v: &crate::bindings::Binding| v.id
                ),
                9 => insert!(
                    i.scenes,
                    crate::scenes::Scene,
                    |v: &crate::scenes::Scene| v.id
                ),
                _ => unreachable!(),
            }
        }
        ensure!(input.read(&mut [0])? == 0, "unexpected application trailer");
        let result = Self { inventory: i };
        result.validate()?;
        Ok(result)
    }
}
fn unique(ids: impl Iterator<Item = Uuid>) -> bool {
    let mut seen = BTreeSet::new();
    ids.into_iter().all(|id| seen.insert(id))
}
fn valid_revision(s: &str) -> bool {
    !s.is_empty() && s.len() <= 20 && s.parse::<u64>().is_ok_and(|n| n > 0 && n.to_string() == s)
}
fn timestamp(s: &str) -> bool {
    s.len() <= 40 && chrono::DateTime::parse_from_rfc3339(s).is_ok()
}
struct Buffer(Vec<u8>);
impl Write for Buffer {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        if b.len() > RECORD_BYTES - self.0.len() {
            return Err(std::io::Error::other("backup record exceeds byte bound"));
        }
        self.0.extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    Ok(ciborium::from_reader(bytes)?)
}
fn inspect(mut bytes: &[u8]) -> Result<()> {
    fn item(bytes: &mut &[u8], depth: usize, nodes: &mut usize) -> Result<()> {
        ensure!(
            depth <= 32 && *nodes < 32768,
            "backup CBOR structure exceeds bound"
        );
        *nodes += 1;
        let (&head, tail) = bytes.split_first().context("truncated backup CBOR")?;
        *bytes = tail;
        let additional = head & 31;
        let arg = match additional {
            0..=23 => additional as u64,
            24..=27 => {
                let width = 1usize << (additional - 24);
                ensure!(bytes.len() >= width, "truncated CBOR argument");
                let value = bytes[..width]
                    .iter()
                    .fold(0u64, |v, b| (v << 8) | *b as u64);
                *bytes = &bytes[width..];
                value
            }
            _ => anyhow::bail!("indefinite backup CBOR unsupported"),
        };
        match head >> 5 {
            0 | 1 => {}
            2 | 3 => {
                ensure!(
                    arg <= 4096 && arg <= bytes.len() as u64,
                    "backup CBOR string exceeds bound"
                );
                *bytes = &bytes[arg as usize..];
            }
            4 | 5 => {
                ensure!(arg <= 256, "backup CBOR container exceeds bound");
                let n = arg as usize * if head >> 5 == 5 { 2 } else { 1 };
                ensure!(n <= bytes.len(), "truncated CBOR container");
                for _ in 0..n {
                    item(bytes, depth + 1, nodes)?;
                }
            }
            7 if matches!(additional, 20..=22) => {}
            7 if additional == 25 => ensure!(arg & 0x7c00 != 0x7c00, "non-finite backup number"),
            7 if additional == 26 => ensure!(
                f32::from_bits(arg as u32).is_finite(),
                "non-finite backup number"
            ),
            7 if additional == 27 => {
                ensure!(f64::from_bits(arg).is_finite(), "non-finite backup number")
            }
            _ => anyhow::bail!("unsupported backup CBOR representation"),
        }
        Ok(())
    }
    item(&mut bytes, 0, &mut 0)?;
    ensure!(bytes.is_empty(), "trailing backup CBOR bytes");
    Ok(())
}
