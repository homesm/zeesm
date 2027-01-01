//! Freeze native stream snapshots as bounded encoded pages at one actor cursor.
use super::*;
use std::sync::Arc;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

const PAGE_BYTES: usize = 240 * 1024;
const PAGE_WORKING_BYTES: usize = 2 * 1024 * 1024;
pub(crate) struct Page {
    pub bytes: Box<[u8]>,
    _bytes: OwnedSemaphorePermit,
}
/// Frozen pages and the process-wide slot they hold; equivalent subscriptions share them.
pub(crate) struct Shared {
    pub(crate) pages: Vec<Page>,
    _slot: OwnedSemaphorePermit,
}
pub struct Frozen {
    pub(crate) at: Cursor,
    pub(crate) shared: Arc<Shared>,
}
/// Snapshots are equivalent when they are frozen at the same cursor for the same visibility
/// (administrator, network and device grants) and the same filter.
fn equivalence(
    at: &Cursor,
    policy: &crate::permissions::Policy,
    filter: &crate::stream_filter::Filter,
) -> ApiResult<String> {
    let mut networks = policy.networks.clone();
    networks.sort();
    let mut resources = policy.resources.clone();
    resources.sort();
    let filter = serde_json::to_string(filter).map_err(|_| ApiError::unavailable())?;
    Ok(format!(
        "{}|{}|{networks:?}|{resources:?}|{filter}",
        at.seq, policy.admin
    ))
}
struct Builder {
    pool: Arc<Semaphore>,
    at: Value,
    page: Value,
    bytes: usize,
    working_bytes: usize,
    pages: Vec<Page>,
}
fn empty(at: &Value) -> Value {
    json!({"mode":"snapshot","at":at,"networks":[],"resources":[],"groups":[],"bindings":[],"scenes":[],"state":{},"actions":{},"seen":{}})
}
fn oversized() -> ApiError {
    ApiError::new(
        500,
        "representation_limit",
        "snapshot item exceeds the response budget",
    )
}
impl Builder {
    fn new(at: &Cursor, pool: Arc<Semaphore>) -> Self {
        let at = json!(at);
        Self {
            page: empty(&at),
            at,
            pool,
            bytes: 1024,
            working_bytes: 1024,
            pages: vec![],
        }
    }
    fn add(
        &mut self,
        collection: &str,
        key: Option<&String>,
        value: &impl serde::Serialize,
    ) -> ApiResult<()> {
        // Bound a single item's wire representation before allocating a JSON tree.
        let encoded = pages::encode(value)?;
        let size = encoded.len()
            + key.map_or(1, |key| {
                serde_json::to_vec(key).map_or(usize::MAX / 2, |v| v.len() + 2)
            });
        if size > PAGE_BYTES - 1024 {
            return Err(oversized());
        }
        let value: Value = serde_json::from_slice(&encoded).map_err(|_| ApiError::unavailable())?;
        let cost = scheduling::value_cost(&value) + key.map_or(128, |k| k.len() + 128);
        if cost > PAGE_WORKING_BYTES - 1024 {
            return Err(oversized());
        }
        if self.bytes + size > PAGE_BYTES || self.working_bytes + cost > PAGE_WORKING_BYTES {
            self.flush()?;
        }
        match key {
            Some(key) => {
                self.page[collection]
                    .as_object_mut()
                    .unwrap()
                    .insert(key.clone(), value);
            }
            None => self.page[collection].as_array_mut().unwrap().push(value),
        }
        self.bytes += size;
        self.working_bytes += cost;
        Ok(())
    }
    fn flush(&mut self) -> ApiResult<()> {
        let bytes = pages::encode(&self.page)?;
        if bytes.len() > PAGE_BYTES {
            return Err(oversized());
        }
        // Include the page handle and vector growth allowance, not just payload bytes.
        let charge = bytes.len() + 2 * std::mem::size_of::<Page>();
        let permit = self
            .pool
            .clone()
            .try_acquire_many_owned(charge as u32)
            .map_err(|_| {
                ApiError::new(429, "resource_limit", "stream snapshot byte budget reached")
            })?;
        self.pages.push(Page {
            bytes,
            _bytes: permit,
        });
        self.page = empty(&self.at);
        self.bytes = 1024;
        self.working_bytes = 1024;
        Ok(())
    }
    fn finish(mut self, at: Cursor, slot: OwnedSemaphorePermit) -> ApiResult<Frozen> {
        self.flush()?;
        Ok(Frozen {
            at,
            shared: Arc::new(Shared {
                pages: self.pages,
                _slot: slot,
            }),
        })
    }
}
/// Add one inventory's devices, groups, bindings and scenes that the principal and filter
/// allow; with `components`, also collect the components whose state the snapshot carries.
fn add_records(
    output: &mut Builder,
    inventory: &Inventory,
    policy: &crate::permissions::Policy,
    filter: &crate::stream_filter::Filter,
    mut components: Option<&mut std::collections::BTreeSet<String>>,
) -> ApiResult<()> {
    if filter.includes("state") || filter.inventory_kind("resource") {
        for resource in inventory
            .resources
            .values()
            .filter(|r| policy.resource(r) && filter.resource(r))
        {
            if filter.inventory_kind("resource") {
                let mut selected = resource.clone();
                selected.components.retain(|c| filter.component(c.id));
                output.add("resources", None, &selected)?;
            }
            if filter.includes("state")
                && let Some(components) = components.as_deref_mut()
            {
                components.extend(
                    resource
                        .components
                        .iter()
                        .filter(|c| filter.component(c.id))
                        .map(|c| c.id.to_string()),
                );
            }
        }
    }
    let target = |kind: &str, id: Uuid| Target {
        kind: kind.into(),
        id: id.to_string(),
    };
    for group in inventory.groups.values().filter(|g| {
        filter.inventory_kind("group")
            && policy.group(inventory, g)
            && filter.target(inventory, &target("group", g.id))
    }) {
        output.add("groups", None, group)?;
    }
    for binding in inventory.bindings.values().filter(|b| {
        filter.inventory_kind("binding")
            && b.status != "removed"
            && policy.binding(inventory, b)
            && filter.target(inventory, &target("binding", b.id))
    }) {
        output.add("bindings", None, binding)?;
    }
    for scene in inventory.scenes.values().filter(|s| {
        filter.inventory_kind("scene")
            && s.status != "removed"
            && policy.scene(inventory, s)
            && filter.target(inventory, &target("scene", s.id))
    }) {
        output.add("scenes", None, scene)?;
    }
    Ok(())
}
impl Actor {
    /// A snapshot equivalent to the one requested that another subscription still delivers:
    /// shared without freezing the inventory again or taking a second slot.
    pub(super) fn shared_stream_snapshot(
        &mut self,
        principal: &str,
        filter: &crate::stream_filter::Filter,
    ) -> ApiResult<Option<Frozen>> {
        let policy = self.policy(principal)?;
        policy.require("read")?;
        filter.validate(&self.inventory, &policy)?;
        let at = self.cursor();
        let key = equivalence(&at, &policy, filter)?;
        self.shared_snapshots
            .retain(|(_, shared)| shared.strong_count() > 0);
        Ok(self
            .shared_snapshots
            .iter()
            .find(|(held, _)| *held == key)
            .and_then(|(_, shared)| shared.upgrade())
            .map(|shared| Frozen { at, shared }))
    }
    /// `saved` holds the saved networks the snapshot shows and the records they own, read
    /// from storage for this snapshot; they stay out of memory otherwise.
    pub(super) fn freeze_stream_snapshot(
        &mut self,
        principal: &str,
        filter: &crate::stream_filter::Filter,
        saved: super::saving::SavedSnapshot,
    ) -> ApiResult<Frozen> {
        let frozen = self.freeze(principal, filter, saved)?;
        let key = equivalence(&frozen.at, &self.policy(principal)?, filter)?;
        // At most the two slots' snapshots are alive to be shared.
        self.shared_snapshots
            .retain(|(_, shared)| shared.strong_count() > 0);
        self.shared_snapshots
            .push((key, Arc::downgrade(&frozen.shared)));
        Ok(frozen)
    }
    fn freeze(
        &self,
        principal: &str,
        filter: &crate::stream_filter::Filter,
        saved: super::saving::SavedSnapshot,
    ) -> ApiResult<Frozen> {
        let policy = self.policy(principal)?;
        policy.require("read")?;
        filter.validate(&self.inventory, &policy)?;
        let slot = self
            .snapshot_quota
            .clone()
            .try_acquire_owned()
            .map_err(|_| ApiError::new(429, "resource_limit", "snapshot quota reached"))?;
        let at = self.cursor();
        let mut output = Builder::new(&at, self.outbound_bytes.clone());
        for network in
            self.inventory.networks.values().filter(|n| {
                filter.includes("network") && policy.network(n.id) && filter.network(n.id)
            })
        {
            output.add("networks", None, network)?;
        }
        for network in &saved.networks {
            output.add("networks", None, network)?;
        }
        let mut components = std::collections::BTreeSet::new();
        add_records(
            &mut output,
            &self.inventory,
            &policy,
            filter,
            Some(&mut components),
        )?;
        // A saved network's devices have no live state; their last values load with it.
        for part in &saved.parts {
            add_records(&mut output, part, &policy, filter, None)?;
        }
        for (path, value) in self.inventory.state.iter().filter(|(path, _)| {
            path.split_once('/')
                .is_some_and(|(id, _)| components.contains(id))
        }) {
            output.add("state", Some(path), value)?;
        }
        // Reading subscriptions also receive when each of their devices was last heard (any
        // frame, also one that carried no reading) and that frame's last-hop reception.
        if filter.includes("state") {
            for resource in self
                .inventory
                .resources
                .values()
                .filter(|r| policy.resource(r) && filter.resource(r))
            {
                if let Some(heard) = self.heard(resource.id) {
                    let seen = json!({
                        "at": crate::device_signal::heard_at(heard.at.elapsed()),
                        "lqi": heard.link.lqi,
                        "rssi": heard.link.rssi,
                        "quality": crate::device_signal::quality(heard.link),
                    });
                    output.add("seen", Some(&resource.id.to_string()), &seen)?;
                }
            }
        }
        // Event subscriptions also receive each component's latest action, keyed by component.
        if filter.includes("event") {
            for (id, action) in self
                .last_actions
                .iter()
                .map(|(id, action)| (id.to_string(), action))
                .filter(|(id, _)| components.contains(id))
            {
                output.add("actions", Some(&id), action)?;
            }
        }
        output.finish(at, slot)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn snapshot_pages_charge_shared_bytes_and_release_on_send_failure_or_abandoned_result() {
        let pool = Arc::new(Semaphore::new(4096));
        let slots = Arc::new(Semaphore::new(2));
        let at = Cursor {
            epoch: Uuid::new_v4(),
            seq: "42".into(),
        };
        let mut builder = Builder::new(&at, pool.clone());
        builder
            .add("resources", None, &json!({"name":"雪\"".repeat(300)}))
            .unwrap();
        let frozen = builder
            .finish(at.clone(), slots.clone().try_acquire_owned().unwrap())
            .unwrap();
        let bytes = frozen
            .shared
            .pages
            .iter()
            .map(|p| p.bytes.len() + 2 * std::mem::size_of::<Page>())
            .sum::<usize>();
        assert_eq!(pool.available_permits(), 4096 - bytes);
        let page: Value = serde_json::from_slice(&frozen.shared.pages[0].bytes).unwrap();
        assert_eq!(page["at"], json!(at));
        assert_eq!(page["resources"][0]["name"], "雪\"".repeat(300));
        let mut saturated = Builder::new(&at, pool.clone());
        saturated
            .add("resources", None, &json!({"name":"x".repeat(3000)}))
            .unwrap();
        assert!(
            matches!(saturated.finish(at.clone(),slots.clone().try_acquire_owned().unwrap()),Err(error) if error.code=="resource_limit")
        );
        assert_eq!(slots.available_permits(), 1);
        assert_eq!(pool.available_permits(), 4096 - bytes);
        drop(frozen);
        assert_eq!(pool.available_permits(), 4096);
        assert_eq!(slots.available_permits(), 2);
        let mut invalid = Builder::new(&at, pool.clone());
        assert!(
            invalid
                .add("resources", None, &json!("x".repeat(PAGE_BYTES)))
                .is_err()
        );
        assert_eq!(pool.available_permits(), 4096);
    }
}
