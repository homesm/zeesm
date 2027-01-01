//! Shared immutable decoding plans. Device observations and identity stay outside the plan.
use super::{Mapping, Profile};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    io::Write,
    ops::Deref,
    sync::{Arc, Mutex, OnceLock, Weak},
};

const INDEX_ENTRIES: usize = 256;
#[derive(Clone)]
pub struct Plan(Arc<Prepared>);
pub struct Prepared {
    pub profile: Profile,
    mappings: BTreeMap<(u8, u16, u16), usize>,
    /// Manufacturer attributes without an endpoint of their own and Tuya datapoints, by
    /// (cluster, attribute): zigbee-herdsman-converters decodes them whichever endpoint sends
    /// them, so a report from an endpoint that maps none of them still reaches its component.
    anywhere: BTreeMap<(u16, u16), usize>,
    events: BTreeMap<(u8, u16), usize>,
    /// Events on manufacturer clusters (0xFC00 and up), which devices send from endpoints
    /// that do not list the cluster: the lowest endpoint's mapping by cluster.
    events_anywhere: BTreeMap<u16, usize>,
    /// Attributes the device's manufacturer table reads that another mapping owns, and the
    /// standard attributes the table reads its own way (`crate::vendor::standard`), by
    /// (cluster, attribute); with the table's component and capability.
    beside: BTreeMap<(u16, u16), ()>,
    table: Option<(String, String)>,
}
impl Deref for Plan {
    type Target = Prepared;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}
impl Plan {
    pub fn allocation_identity(&self) -> usize {
        Arc::as_ptr(&self.0) as usize
    }
    pub fn owned_bytes(&self) -> usize {
        self.profile.owned_bytes()
            + 1024
            + (self.0.mappings.len() + self.0.anywhere.len()) * 64
            + (self.0.events.len() + self.0.events_anywhere.len() + self.0.beside.len()) * 64
    }
    /// The manufacturer table's component and table, when the table also reads this
    /// attribute beside the mapping that owns it or reads it as a standard property.
    pub(super) fn beside(
        &self,
        cluster: u16,
        attribute: u16,
    ) -> Option<(&str, crate::vendor::Vendor)> {
        if !self.0.beside.contains_key(&(cluster, attribute)) {
            return None;
        }
        let (component, capability) = self.0.table.as_ref()?;
        Some((component, crate::vendor::by_capability(capability)?))
    }
    pub(super) fn new(profile: &Profile) -> Self {
        static POOL: OnceLock<Mutex<Pool>> = OnceLock::new();
        Self(
            POOL.get_or_init(|| Mutex::new(Pool::default()))
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .share(profile),
        )
    }
    pub fn mappings(&self) -> impl Iterator<Item = &Mapping> {
        self.0
            .mappings
            .values()
            .map(|&index| &self.profile.mappings[index])
    }
    pub(super) fn mapping(&self, key: (u8, u16, u16)) -> Option<&Mapping> {
        // A specific attribute mapping wins, the endpoint's own before one accepted from any
        // endpoint; otherwise a cluster-wide mapping, likewise.
        let all = crate::zcl_types::ALL_ATTRIBUTES;
        self.0
            .mappings
            .get(&key)
            .or_else(|| self.0.anywhere.get(&(key.1, key.2)))
            .or_else(|| self.0.mappings.get(&(key.0, key.1, all)))
            .or_else(|| self.0.anywhere.get(&(key.1, all)))
            .map(|&index| &self.profile.mappings[index])
    }
    /// The event mapping for an attribute report from this endpoint: its own, or one accepted
    /// from any endpoint (manufacturer clusters, single Lumi buttons) unless the endpoint maps
    /// that standard cluster itself.
    fn event_mapping(&self, endpoint: u8, cluster: u16) -> Option<&crate::device_events::Mapping> {
        self.0
            .events
            .get(&(endpoint, cluster))
            .or_else(|| {
                let index = self.0.events_anywhere.get(&cluster)?;
                (cluster >= 0xfc00
                    || self
                        .0
                        .mappings
                        .range((endpoint, cluster, 0)..=(endpoint, cluster, u16::MAX))
                        .next()
                        .is_none())
                .then_some(index)
            })
            .map(|&index| &self.profile.events[index])
    }
    /// The component key, the mapping's primitive and the decoded event of a command.
    pub fn event(
        &self,
        input: &crate::device_events::ClusterCommand,
    ) -> Result<(&str, &str, serde_json::Value), u8> {
        let mapping = &self.profile.events[*self
            .0
            .events
            .get(&(input.endpoint, input.cluster))
            .ok_or(0x81)?];
        crate::device_events::decode(mapping, input).map(|value| {
            (
                mapping.component.as_str(),
                mapping.primitive.as_str(),
                value,
            )
        })
    }
    /// A button action reported as an attribute value (Lumi Multistate Input), if this
    /// report carries one: the component key, its endpoint, the action and the mapping's
    /// primitive. Such reports are events, never observations.
    pub fn attribute_event(
        &self,
        report: &crate::radio::Report,
    ) -> Option<(&str, u8, serde_json::Value, &str)> {
        let mapping = self.event_mapping(report.endpoint, report.cluster)?;
        use crate::vendor_lumi::{
            ACTION_PRIMITIVE, CUBE_PRIMITIVE, CUBE_T1_PRIMITIVE, PRESENT_VALUE, ROTATION_PRIMITIVE,
        };
        let primitive = mapping.primitive.as_str();
        if matches!(
            primitive,
            ACTION_PRIMITIVE | CUBE_PRIMITIVE | CUBE_T1_PRIMITIVE | ROTATION_PRIMITIVE
        ) && report.attribute != PRESENT_VALUE
        {
            return None;
        }
        let (action, extra) = match primitive {
            crate::vendor_lumi::VIBRATION_ZONE_PRIMITIVE
            | crate::vendor_lumi::VIBRATION_INPUT_PRIMITIVE
            | crate::vendor_lumi::VIBRATION_MOVEMENT_PRIMITIVE
            | crate::vendor_lumi::VIBRATION_ANALOG_PRIMITIVE
            | crate::vendor_lumi::STATIC_PRIMITIVE
            | crate::vendor_lumi::SLIDER_PRIMITIVE => (
                crate::vendor_lumi::vibration(primitive, report.attribute, &report.value)?,
                Default::default(),
            ),
            ACTION_PRIMITIVE => (
                crate::vendor_lumi::action(report.value.as_f64()?)?,
                Default::default(),
            ),
            CUBE_PRIMITIVE | CUBE_T1_PRIMITIVE => {
                crate::vendor_lumi::cube_gesture(primitive, report.value.as_f64()?)?
            }
            ROTATION_PRIMITIVE => crate::vendor_lumi::cube_rotation(report.value.as_f64()?)?,
            crate::vendor_lumi::REGION_PRIMITIVE => {
                crate::vendor_lumi::region_event(report.attribute, &report.value)?
            }
            crate::vendor_lumi::ATTRIBUTE_ACTION_PRIMITIVE => {
                crate::vendor_lumi::attribute_action(report.attribute, &report.value)?
            }
            crate::vendor_lumi::LOCK_PRIMITIVE | crate::vendor_lumi::LOCK_NUMERIC_PRIMITIVE => {
                crate::vendor_lumi::lock_event(primitive, report.attribute, &report.value)?
            }
            crate::vendor_buttons::KONKE_PRIMITIVE
            | crate::vendor_buttons::BINARY_INPUT_PRIMITIVE
            | crate::vendor_buttons::THIRD_REALITY_PRIMITIVE
            | crate::vendor_buttons::SLACKY_PRIMITIVE
            | crate::vendor_buttons::DNCKAT_PRIMITIVE
            | crate::vendor_buttons::SCENE_WRITE_PRIMITIVE => (
                crate::vendor_buttons::attribute_action(
                    primitive,
                    report.attribute,
                    &report.value,
                )?,
                Default::default(),
            ),
            p if crate::vendor_presses::family(p).is_some() => (
                crate::vendor_presses::attribute_action(
                    p,
                    report.endpoint,
                    report.attribute,
                    &report.value,
                )?,
                Default::default(),
            ),
            _ => (
                crate::vendor_lumi::onoff_action(primitive, report.attribute, &report.value)?,
                Default::default(),
            ),
        };
        mapping.actions.iter().any(|a| a == action).then(|| {
            let mut parameters = extra;
            parameters.insert("action".into(), action.into());
            (
                mapping.component.as_str(),
                mapping.endpoint,
                serde_json::Value::Object(parameters),
                primitive,
            )
        })
    }
}
#[derive(Default)]
struct Pool(BTreeMap<[u8; 32], Weak<Prepared>>);
struct HashWriter(Sha256);
impl Write for HashWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.update(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
impl Pool {
    fn share(&mut self, profile: &Profile) -> Arc<Prepared> {
        let mut hash = HashWriter(Sha256::new());
        serde_json::to_writer(&mut hash, profile).expect("profile fields are JSON-representable");
        let key: [u8; 32] = hash.0.finalize().into();
        if let Some(existing) = self.0.get(&key).and_then(Weak::upgrade)
            && existing.profile == *profile
        {
            return existing;
        }
        if self.0.len() >= INDEX_ENTRIES {
            self.0.retain(|_, entry| entry.strong_count() > 0);
            if self.0.len() >= INDEX_ENTRIES {
                self.0.pop_first();
            }
        }
        let events: BTreeMap<_, _> = profile
            .events
            .iter()
            .enumerate()
            .map(|(index, m)| {
                (
                    (
                        m.endpoint,
                        crate::device_events::family(&m.primitive)
                            .expect("validated event primitive")
                            .0,
                    ),
                    index,
                )
            })
            .collect();
        let mappings: BTreeMap<_, _> = profile
            .mappings
            .iter()
            .enumerate()
            .map(|(index, m)| ((m.endpoint, m.cluster, m.attribute), index))
            .collect();
        // In key order, so the lowest endpoint's mapping serves the others.
        let mut anywhere = BTreeMap::new();
        for (&(_, cluster, attribute), &index) in &mappings {
            let m = &profile.mappings[index];
            let unpinned = if m.primitive == crate::vendor::PRIMITIVE {
                crate::vendor::by_capability(&m.capability)
                    .is_some_and(|v| v.unpinned(cluster, attribute))
            } else {
                matches!(
                    m.primitive.as_str(),
                    crate::tuya::PRIMITIVE | crate::vendor_lumi::POWER_PRIMITIVE
                )
            };
            if unpinned {
                anywhere.entry((cluster, attribute)).or_insert(index);
            }
        }
        // Attributes the manufacturer table reads that its component does not map (another
        // mapping owns them), and standard attributes it reads its own way.
        let mut beside = BTreeMap::new();
        let table = profile.components.iter().find_map(|c| {
            c.capabilities
                .iter()
                .find(|id| crate::vendor::by_capability(id).is_some())
                .map(|id| (c.key.clone(), id.clone()))
        });
        if let Some((component, capability)) = &table
            && let Some(vendor) = crate::vendor::by_capability(capability)
        {
            let own = |a: &crate::vendor::Attribute| {
                profile.mappings.iter().any(|m| {
                    m.component == *component
                        && (m.cluster, m.attribute) == (a.cluster, a.attribute)
                })
            };
            for a in vendor
                .attributes()
                .iter()
                .filter(|a| crate::vendor::readable(a))
                .filter(|a| crate::vendor::standard(a) || !own(a))
            {
                beside.insert((a.cluster, a.attribute), ());
            }
        }
        let table = (!beside.is_empty()).then_some(table).flatten();
        let mut events_anywhere = BTreeMap::new();
        for (&(_, cluster), &index) in &events {
            if cluster >= 0xfc00 {
                events_anywhere.entry(cluster).or_insert(index);
            }
        }
        // A Lumi, Konke, Third Reality or Slacky-DIY remote or switch with one button takes its
        // presses from any endpoint.
        for primitive in [
            crate::vendor_lumi::ACTION_PRIMITIVE,
            crate::vendor_lumi::ONOFF_ACTION_PRIMITIVE,
            crate::vendor_lumi::ONOFF_CLICKS_PRIMITIVE,
            crate::vendor_buttons::KONKE_PRIMITIVE,
            crate::vendor_buttons::THIRD_REALITY_PRIMITIVE,
            crate::vendor_buttons::SLACKY_PRIMITIVE,
        ] {
            let mut found = events
                .iter()
                .filter(|(_, i)| profile.events[**i].primitive == primitive);
            if let (Some((&(_, cluster), &index)), None) = (found.next(), found.next()) {
                events_anywhere.entry(cluster).or_insert(index);
            }
        }
        let prepared = Arc::new(Prepared {
            profile: profile.clone(),
            mappings,
            anywhere,
            events,
            events_anywhere,
            beside,
            table,
        });
        self.0.insert(key, Arc::downgrade(&prepared));
        prepared
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn shared_plans_keep_distinct_rules_old_generations_and_no_unused_strong_ownership() {
        let mut pool = Pool::default();
        let mut profile =
            Profile::parse(include_str!("../profiles/standard-temperature.toml")).unwrap();
        let first = pool.share(&profile);
        let second = pool.share(&profile);
        assert!(Arc::ptr_eq(&first, &second));
        let old = Plan(first.clone());
        let report = crate::radio::Report {
            ieee: "0x00124b0000000001".into(),
            endpoint: 1,
            cluster: 1026,
            attribute: 0,
            value: json!(2150),
        };
        assert_eq!(old.decode(&report).unwrap().2, json!(21.5));
        profile.mappings[0].numerator = Some(2);
        profile.mappings[0].denominator = Some(1);
        let changed = pool.share(&profile);
        assert!(!Arc::ptr_eq(&first, &changed));
        assert_eq!(
            Plan(changed.clone()).decode(&report).unwrap().2,
            json!(43.0)
        );
        assert_eq!(old.decode(&report).unwrap().2, json!(21.5));
        assert!(std::ptr::eq(
            old.mappings().next().unwrap(),
            &old.profile.mappings[0]
        ));
        let weak = Arc::downgrade(&first);
        drop(first);
        drop(second);
        drop(old);
        assert!(weak.upgrade().is_none());
        let held = (0..INDEX_ENTRIES + 20)
            .map(|index| {
                let mut other = profile.clone();
                other.id = format!("test.{index}");
                pool.share(&other)
            })
            .collect::<Vec<_>>();
        assert_eq!(pool.0.len(), INDEX_ENTRIES);
        assert_eq!(held[0].profile.id, "test.0");
        drop(held);
        profile.id = "fixture.replacement".into();
        pool.share(&profile);
        assert!(pool.0.len() <= 2);
    }
}
