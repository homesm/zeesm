//! The runtime summary's memory parts: what the gateway's main stores hold, measured when a
//! client asks and reused for [`REFRESH`], so clients that poll do not repeat the count.
//! Inventory and operation sizes come from [`crate::held_bytes`]; the replay ring, log lines and
//! SQLite report what they hold. `other_bytes` is the rest of the gateway data figure the same
//! response reports: radio workers, connectors, the runtime, allocator rounding and what the
//! parts leave out.
use super::*;
use crate::held_bytes::{Held, Seen};

const REFRESH: std::time::Duration = std::time::Duration::from_secs(30);

pub(super) struct Measured {
    at: std::time::Instant,
    measured_at: String,
    parts: [(&'static str, u64); 8],
}

impl Actor {
    /// The parts, and the rest of `data_bytes` (the response's gateway data figure, absent in a
    /// program that does not count its allocations).
    pub(super) fn memory_parts(&mut self, data_bytes: Option<u64>) -> ApiResult<Value> {
        if self
            .memory_parts
            .as_ref()
            .is_none_or(|measured| measured.at.elapsed() >= REFRESH)
        {
            let parts = self.measure_parts().map_err(|error| {
                ApiError::new(500, "internal", format!("memory parts: {error:#}"))
            })?;
            self.memory_parts = Some(Measured {
                at: std::time::Instant::now(),
                measured_at: now(),
                parts,
            });
        }
        let measured = self.memory_parts.as_ref().expect("measured above");
        let counted: u64 = measured.parts.iter().map(|(_, bytes)| *bytes).sum();
        Ok(json!({
            "measured_at": measured.measured_at,
            "parts": measured.parts.iter().map(|(name, bytes)| ((*name).to_owned(), json!(bytes))).collect::<serde_json::Map<_, _>>(),
            // Parts measured up to 30 seconds earlier can exceed a total that fell since.
            "other_bytes": data_bytes.map(|data| data.saturating_sub(counted)),
        }))
    }
    fn measure_parts(&self) -> anyhow::Result<[(&'static str, u64); 8]> {
        // One measurement for all parts: an allocation several parts share counts once.
        let seen = &mut Seen::default();
        let i = &self.inventory;
        let devices = i.networks.held(seen)
            + i.resources.held(seen)
            + i.removed_resources.held(seen)
            + i.descriptors.held(seen)
            + i.profile_assignments.held(seen)
            + i.device_setup.held(seen)
            + i.reportings.held(seen)
            + i.replacements.held(seen)
            + i.ota_schedules.held(seen);
        let readings = i.state.held(seen);
        let network_map = i.topology.held(seen);
        let groups = i.groups.held(seen)
            + i.removed_groups.held(seen)
            + i.group_intents.held(seen)
            + i.bindings.held(seen)
            + i.binding_intents.held(seen)
            + i.scenes.held(seen)
            + i.scene_intents.held(seen);
        let operations = self.operations.held(seen);
        let bytes = |value: usize| value as u64;
        Ok([
            ("devices", bytes(devices)),
            ("readings", bytes(readings)),
            ("network_map", bytes(network_map)),
            ("groups_scenes_bindings", bytes(groups)),
            ("operations", bytes(operations)),
            ("event_replay", bytes(self.replay.held())),
            ("logs", bytes(crate::logging::ring::usage().bytes)),
            ("database", crate::heap::sqlite_bytes()?),
        ])
    }
}
