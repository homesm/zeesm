//! Timestamped neighbor observations. These are not proofs of complete routes.
use crate::model::*;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::{ops::Deref, sync::Arc};
use uuid::Uuid;

pub const MAX_NEIGHBORS_PER_PAGE: usize = 32;
pub const MAX_PAGES: usize = 4096;
#[derive(Clone, Debug, Serialize, Deserialize, crate::held_bytes::Held)]
#[serde(deny_unknown_fields)]
pub struct Neighbor {
    pub ieee: String,
    pub address: u16,
    pub device_type: u8,
    pub relationship: u8,
    pub depth: u8,
    pub lqi: u8,
}
#[derive(Clone, Debug, Serialize, Deserialize, crate::held_bytes::Held)]
#[serde(deny_unknown_fields)]
pub struct Page {
    pub source_ieee: String,
    pub source_address: u16,
    pub observed_at: String,
    pub start_index: u8,
    pub total: u8,
    pub neighbors: Vec<Neighbor>,
    pub error: Option<String>,
}
pub fn ieee(value: &str) -> bool {
    value.len() == 18
        && value.starts_with("0x")
        && u64::from_str_radix(&value[2..], 16).is_ok_and(|n| n != 0 && n != u64::MAX)
}
/// What a neighbor-table entry's relationship code (Zigbee Mgmt_Lqi_rsp) says the neighbor is
/// to the device that reported it.
pub fn relationship(code: u8) -> Option<&'static str> {
    [
        "parent",
        "child",
        "sibling",
        "none",
        "previous_child",
        "unauthenticated_child",
    ]
    .get(usize::from(code))
    .copied()
}
/// Neighbor-table device type values (Zigbee Mgmt_Lqi_rsp).
pub const ROUTER: u8 = 1;
pub const END_DEVICE: u8 = 2;
/// The device type the map first recorded for an IEEE address, in page order.
pub fn role(map: &Data, ieee: &str) -> Option<u8> {
    map.pages
        .iter()
        .flat_map(|p| &p.neighbors)
        .find(|n| n.ieee.eq_ignore_ascii_case(ieee))
        .map(|n| n.device_type)
}
/// Whether a device reports a battery, which means it cannot route for others.
pub fn battery_powered(resource: &Resource) -> bool {
    resource
        .components
        .iter()
        .any(|c| c.capabilities.iter().any(|v| v["id"] == "zeesm.battery"))
}
impl Page {
    pub fn valid(&self) -> bool {
        ieee(&self.source_ieee)
            && self.source_address < 0xfff8
            && self.observed_at.len() <= 40
            && chrono::DateTime::parse_from_rfc3339(&self.observed_at).is_ok()
            && self.neighbors.len() <= MAX_NEIGHBORS_PER_PAGE
            && self.start_index as usize + self.neighbors.len() <= self.total as usize
            && self.error.as_deref().is_none_or(|s| {
                matches!(
                    s,
                    "unreachable" | "inconsistent_table" | "unsupported" | "deadline"
                )
            })
            && self.neighbors.iter().all(|n| {
                ieee(&n.ieee) && n.address < 0xfff8 && n.device_type <= 3 && n.relationship <= 7
            })
    }
    pub fn owned_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.source_ieee.capacity()
            + self.observed_at.capacity()
            + self.error.as_ref().map_or(0, String::capacity)
            + self.neighbors.capacity() * std::mem::size_of::<Neighbor>()
            + self
                .neighbors
                .iter()
                .map(|n| n.ieee.capacity())
                .sum::<usize>()
    }
}
#[derive(Debug, Serialize, Deserialize, crate::held_bytes::Held)]
pub struct Data {
    pub operation_id: Uuid,
    pub epoch: Uuid,
    pub started_at: String,
    pub completed_at: String,
    pub truncated: bool,
    pub pages: Vec<Page>,
}
impl Data {
    pub fn valid(&self) -> bool {
        self.pages.len() <= MAX_PAGES
            && self.pages.iter().all(Page::valid)
            && self
                .pages
                .iter()
                .map(|p| p.owned_bytes() + std::mem::size_of::<Page>())
                .sum::<usize>()
                <= 1024 * 1024
            && self.started_at.len() <= 40
            && self.completed_at.len() <= 40
            && chrono::DateTime::parse_from_rfc3339(&self.started_at).is_ok()
            && chrono::DateTime::parse_from_rfc3339(&self.completed_at).is_ok()
    }
}
/// Immutable observations share ownership through inventory checkpoints and configuration edits.
#[derive(Clone, Debug, crate::held_bytes::Held)]
pub struct Snapshot(Arc<Data>);
impl From<Data> for Snapshot {
    fn from(data: Data) -> Self {
        Self(Arc::new(data))
    }
}
impl Deref for Snapshot {
    type Target = Data;
    fn deref(&self) -> &Data {
        &self.0
    }
}
impl Serialize for Snapshot {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.0.as_ref().serialize(s)
    }
}
impl<'de> Deserialize<'de> for Snapshot {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let data = Data::deserialize(d)?;
        if !data.valid() {
            return Err(serde::de::Error::custom("invalid retained topology"));
        }
        Ok(data.into())
    }
}
pub struct Scan {
    pub data: Data,
    bytes: usize,
    pub invalid: bool,
}
impl Scan {
    pub fn new(op: &Operation, epoch: Uuid) -> Self {
        Self {
            data: Data {
                operation_id: op.operation_id,
                epoch,
                started_at: op.created_at.clone(),
                completed_at: String::new(),
                truncated: false,
                pages: vec![],
            },
            bytes: 0,
            invalid: false,
        }
    }
    pub fn append(&mut self, mut page: Page) {
        if !page.valid() {
            self.invalid = true;
            return;
        }
        page.observed_at = now();
        // Charge twice the occupied page slots to cover geometric Vec capacity.
        let cost = page.owned_bytes() + std::mem::size_of::<Page>();
        if self.bytes + cost > 1024 * 1024 || self.data.pages.len() >= MAX_PAGES {
            self.data.truncated = true;
            return;
        }
        self.bytes += cost;
        self.data.pages.push(page);
    }
}
