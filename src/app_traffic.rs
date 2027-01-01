//! Traffic statistics in the actor: a network holds a table only while its
//! `traffic_statistics` setting is on; radio events feed it, and the network's traffic record
//! (`GET /api/v1/networks/{id}/traffic`) reads it within the caller's grants.
use super::*;
use crate::permissions::Policy;
use std::{collections::BTreeSet, time::Instant};

/// Node descriptor logical type of a router.
const ROUTER: u8 = 1;

impl Actor {
    /// Make the tables follow the configuration: a network switched on starts a fresh window,
    /// and a network switched off or removed drops its table, whose memory then goes back to
    /// the operating system.
    pub(super) fn traffic_configure(&mut self) {
        let wanted: BTreeSet<Uuid> = self
            .config
            .networks
            .iter()
            .filter(|n| n.traffic_statistics)
            .map(|n| n.id)
            .collect();
        let before = self.traffic.len();
        self.traffic.retain(|network, _| {
            let keep = wanted.contains(network);
            if !keep {
                tracing::info!(%network, "traffic statistics stopped");
            }
            keep
        });
        let released = self.traffic.len() < before;
        for network in wanted {
            if self.traffic.contains_key(&network) {
                continue;
            }
            let devices = self
                .inventory
                .resources
                .values()
                .filter(|r| r.network_id == network)
                .map(|r| r.id);
            let table = crate::traffic::Table::new(devices, Instant::now(), Utc::now());
            let bytes = table.memory_bytes();
            self.traffic.insert(network, table);
            tracing::info!(%network, bytes, "traffic statistics started");
        }
        if released {
            // The map of tables keeps its own buckets after removals; free them as well.
            self.traffic.shrink_to_fit();
            drop(tokio::task::spawn_blocking(|| {
                if let Err(error) = crate::heap::release_free_pages() {
                    tracing::warn!(%error, "freed memory was not returned to the system");
                }
            }));
        }
    }

    /// One received frame of reports; an emulator batch carries several devices' frames, one
    /// run of reports per device.
    pub(super) fn traffic_reports(
        &mut self,
        network: Uuid,
        reports: &[radio::Report],
        link: radio::Link,
    ) {
        let Some(table) = self.traffic.get_mut(&network) else {
            return;
        };
        let now = Instant::now();
        let mut start = 0;
        while let Some(first) = reports.get(start) {
            let end = reports[start..]
                .iter()
                .position(|r| r.ieee != first.ieee)
                .map_or(reports.len(), |n| start + n);
            if let Some(id) = self.radio_index.get(&(network, first.ieee.clone())) {
                table.reports(*id, now, link.lqi, &reports[start..end]);
            }
            start = end;
        }
    }
    pub(super) fn traffic_command(&mut self, network: Uuid, ieee: &str, link: radio::Link) {
        let Some(table) = self.traffic.get_mut(&network) else {
            return;
        };
        if let Some(id) = self.radio_index.get(&(network, ieee.to_owned())) {
            table.command(*id, Instant::now(), link.lqi);
        }
    }
    pub(super) fn traffic_undelivered(
        &mut self,
        network: Uuid,
        ieee: String,
        cause: radio::Undelivered,
    ) {
        let Some(table) = self.traffic.get_mut(&network) else {
            return;
        };
        if let Some(id) = self.radio_index.get(&(network, ieee)) {
            table.undelivered(*id, cause);
        }
    }
    pub(super) fn traffic_time_requested(&mut self, network: Uuid, ieee: String) {
        let Some(table) = self.traffic.get_mut(&network) else {
            return;
        };
        if let Some(id) = self.radio_index.get(&(network, ieee)) {
            table.time_requested(*id);
        }
    }
    pub(super) fn traffic_input_lost(&mut self, network: Uuid) {
        if let Some(table) = self.traffic.get_mut(&network) {
            table.input_lost();
        }
    }
    pub(super) fn traffic_link_lost(&mut self, network: Uuid) {
        if let Some(table) = self.traffic.get_mut(&network) {
            table.link_lost();
        }
    }

    pub(super) fn network_traffic(&self, policy: &Policy, id: Option<String>) -> ApiResult<Value> {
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
        if !self.inventory.networks.contains_key(&network) {
            return Err(ApiError::new(404, "not_found", "network not found"));
        }
        // A resource-scoped caller sees its own devices only; network-wide counters and the
        // route-request estimate need the whole network, as the map does.
        let whole_network = policy.resources.is_empty();
        let on_network = || {
            self.inventory
                .resources
                .values()
                .filter(move |r| r.network_id == network)
        };
        let devices = on_network()
            .filter(|r| policy.resource(r))
            .map(|r| crate::traffic::Visible {
                id: r.id,
                name: &r.name,
            })
            .collect();
        let routers = on_network()
            .filter(|r| {
                self.inventory
                    .descriptors
                    .get(&r.id)
                    .and_then(|d| d.node)
                    .is_some_and(|n| n.logical_type == ROUTER)
            })
            .count();
        Ok(crate::traffic::analyze(&crate::traffic::Input {
            network,
            table: self.traffic.get(&network),
            whole_network,
            devices,
            routers,
            now: Instant::now(),
        }))
    }
}
