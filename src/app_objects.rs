//! Select and authorize one record before constructing its public representation.
use super::*;
impl Actor {
    pub(super) fn object(
        &self,
        _principal: &str,
        policy: &crate::permissions::Policy,
        collection: &str,
        id: &str,
    ) -> ApiResult<Value> {
        let uuid = id
            .parse::<Uuid>()
            .ok()
            .filter(|value| value.to_string() == id);
        let value = match collection {
            "networks" => uuid.and_then(|id| self.inventory.networks.get(&id))
                .filter(|n| policy.network(n.id)).map(|value| json!(value)),
            "resources" => uuid.and_then(|id| self.inventory.resources.get(&id))
                .filter(|r| policy.resource(r)).map(|value| json!(value)),
            "removed_devices" => uuid.and_then(|id| self.inventory.removed_resources.get(&id))
                .filter(|r| policy.resource(&r.resource)).map(|value| json!(value)),
            "groups" => uuid.and_then(|id| self.inventory.groups.get(&id))
                .filter(|g| policy.group(&self.inventory, g)).map(|value| json!(value)),
            "bindings" => uuid.and_then(|id| self.inventory.bindings.get(&id))
                .filter(|b| b.status != "removed" && policy.binding(&self.inventory, b)).map(|value| json!(value)),
            "scenes" => uuid.and_then(|id| self.inventory.scenes.get(&id))
                .filter(|s| s.status != "removed" && policy.scene(&self.inventory, s)).map(|value| json!(value)),

            "profiles" => self.catalog.summaries().find(|profile| profile.0 == id)
                .map(|(id,version,_)| json!({"id":id,"version":version,"support":"physical compatibility unverified","trust":self.catalog_trust.as_str()}))
                .or_else(|| self.local_profiles.get(id).filter(|p| p.error.is_none())
                    .map(|p| json!({"id":p.id,"version":p.version,"support":"physical compatibility unverified","trust":"local"}))),
            _ => return Err(ApiError::new(404, "not_found", "collection not found")),
        };
        value.ok_or_else(|| ApiError::new(404, "not_found", "object not found"))
    }
}
