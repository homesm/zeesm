//! The on-demand network checkup: the actor gathers what it already holds about one
//! network's devices within the caller's grants, and the shared rules turn it into advice.
use super::*;
use crate::permissions::Policy;

impl Actor {
    pub(super) fn network_checkup(&self, policy: &Policy, id: Option<String>) -> ApiResult<Value> {
        let network = id
            .ok_or_else(|| ApiError::invalid("network ID required"))?
            .parse::<Uuid>()
            .map_err(|_| ApiError::invalid("invalid network ID"))?;
        if !policy.network(network) {
            return Err(ApiError::new(
                403,
                "permission_denied",
                "network outside grants",
            ));
        }
        let n = self
            .inventory
            .networks
            .get(&network)
            .ok_or_else(|| ApiError::new(404, "not_found", "network not found"))?;
        // A resource-scoped caller is checked over its own devices only; map advice needs
        // the whole network, as reading the map does.
        let whole_network = policy.resources.is_empty();
        let devices = self
            .inventory
            .resources
            .values()
            .filter(|r| r.network_id == network && policy.resource(r))
            .map(|r| crate::network_checkup::Device {
                id: r.id,
                name: &r.name,
                ieee: r.external_ids.ieee(),
                availability: &r.availability,
                battery: r
                    .components
                    .iter()
                    .any(|c| c.capabilities.iter().any(|v| v["id"] == "zeesm.battery")),
                link: self.heard(r.id).map(|heard| heard.link),
                offline_count: self.offline_count(r.id),
            })
            .collect();
        let map = self.inventory.topology.get(&network).map(|map| &**map);
        let input = crate::network_checkup::Input {
            network,
            network_state: &n.state,
            whole_network,
            devices,
            map: map.filter(|_| whole_network),
            now: Utc::now(),
        };
        Ok(crate::network_checkup::check(&input))
    }
}
