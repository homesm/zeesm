use super::*;
impl Actor {
    /// Admit step `step` of an MQTT management request. A device request's steps resolve
    /// against the current inventory; `{"done": true}` means no step is left, and
    /// `{"skipped": true}` a step that cannot run (an unbind of a binding zeesm has no record
    /// of). An admitted step's reply carries the `detail` its resolution named.
    pub(super) async fn mqtt_management(
        &mut self,
        principal: &str,
        network: Uuid,
        request: crate::mqtt_management::Request,
        key: Option<String>,
        payload_hash: String,
        step: u16,
    ) -> ApiResult<Value> {
        use crate::mqtt_management::Request;
        if principal != "mqtt"
            || !self.config.mqtt.enabled
            || !self.config.networks.iter().any(|n| n.id == network)
        {
            return Err(ApiError::new(
                403,
                "permission_denied",
                "internal connector operation",
            ));
        }
        if request.destructive() && !self.config.mqtt.destructive_requests {
            return Err(crate::mqtt_management::destructive_disabled());
        }
        let resolved = match &request {
            Request::Device(device) => Some(self.mqtt_device_step(network, device, step)),
            _ => None,
        };
        let limit = crate::mqtt_management::STEP_LIMIT;
        if step >= limit && matches!(resolved, Some(Ok(Some(_)))) {
            return Err(ApiError::new(
                413,
                "resource_limit",
                format!(
                    "The request needs more than {limit} operations; the first {limit} ran. Request it again for the rest"
                ),
            ));
        }
        let detail = match &resolved {
            Some(Ok(Some(super::mqtt_requests::Step::Run(_, detail)))) => detail.clone(),
            _ => Value::Null,
        };
        // Retry the durable original target before resolving changed names/revisions.
        if let Some(key) = key.as_ref()
            && let Some(old) = self
                .inventory
                .bridge_requests
                .get(&format!("{principal}:{key}"))
                .filter(|v| {
                    DateTime::parse_from_rfc3339(&v.expires_at).is_ok_and(|at| at > Utc::now())
                })
        {
            let mut retry = old.request.clone();
            // The stored copy keeps only the device's address; the repeated payload, whose
            // digest `bridge_submit` compares, carries the install code again.
            if crate::install_code::redacted(&retry) {
                let fresh = request.operation(&self.inventory, network)?;
                retry.arguments["install_code"] = fresh.arguments["install_code"].clone();
            }
            let mut accepted = self
                .bridge_submit(principal, key.clone(), payload_hash, retry)
                .await?;
            if !detail.is_null() {
                accepted["detail"] = detail;
            }
            return Ok(accepted);
        }
        let mut operation = match resolved {
            Some(result) => match result? {
                Some(super::mqtt_requests::Step::Run(operation, _)) => operation,
                Some(super::mqtt_requests::Step::Skip(detail, reason)) => {
                    return Ok(json!({"skipped":true,"detail":detail,"error":reason}));
                }
                None => return Ok(json!({"done":true})),
            },
            None if step > 0 => return Ok(json!({"done":true})),
            None => request.operation(&self.inventory, network)?,
        };
        // An update without a staged artifact, and a schedule, install what the device's
        // latest check found.
        if matches!(
            &request,
            Request::OtaUpdate {
                artifact_id: None,
                ..
            } | Request::OtaSchedule { .. }
        ) {
            let resource = operation
                .target
                .id
                .parse::<Uuid>()
                .map_err(|_| ApiError::unavailable())?;
            let check = self.latest_ota_check(resource).ok_or_else(|| {
                ApiError::new(
                    409,
                    "check_required",
                    "No checked update is available for this device; request device/ota_update/check first.",
                )
            })?;
            operation.arguments["check_id"] = json!(check);
        }
        let mut accepted = match key {
            Some(key) => {
                self.bridge_submit(principal, key, payload_hash, operation)
                    .await?
            }
            None => self.submit(principal, operation).await?,
        };
        if !detail.is_null() {
            accepted["detail"] = detail;
        }
        Ok(accepted)
    }

    /// The connector's next change batch plus `lqi`: the last-hop LQI, keyed by resource
    /// ID, of each device whose state changed in it and whose LQI is known. The connector
    /// publishes exactly those devices' state from this batch, so `linkquality` costs no
    /// second request and a frame causes no work beyond the publication it already causes.
    pub(super) fn mqtt_changes(
        &self,
        principal: &str,
        after: Option<Cursor>,
        filter: &crate::stream_filter::Filter,
    ) -> ApiResult<Value> {
        if principal != "mqtt" || !self.config.mqtt.enabled {
            return Err(ApiError::new(
                403,
                "permission_denied",
                "internal connector operation",
            ));
        }
        let from = after.as_ref().and_then(|c| c.seq.parse::<u64>().ok());
        let mut data = self.changes(principal, after, filter)?;
        let Some(from) = from else {
            return Ok(data);
        };
        let to = data["at"]["seq"]
            .as_str()
            .and_then(|seq| seq.parse::<u64>().ok())
            .unwrap_or(from);
        // Reports name their device; the rare state change without one (a command result
        // or a profile change) is resolved through the inventory once per batch.
        let mut owners = std::collections::BTreeSet::new();
        let mut unowned = std::collections::BTreeSet::new();
        for change in self.replay.after(from) {
            if change.sequence() > to {
                break;
            }
            if change.kind() != "state" {
                continue;
            }
            match change.owner_resource {
                Some(owner) => {
                    owners.insert(owner);
                }
                None => {
                    if let Some(component) = change.target().uuid() {
                        unowned.insert(component);
                    }
                }
            }
        }
        if !unowned.is_empty() {
            owners.extend(
                self.inventory
                    .resources
                    .values()
                    .filter(|r| r.components.iter().any(|c| unowned.contains(&c.id)))
                    .map(|r| r.id),
            );
        }
        let mut lqi = serde_json::Map::new();
        for owner in owners {
            if let Some(resource) = self.inventory.resources.get(&owner)
                && filter.resource(resource)
                && let Some(value) = self.heard(owner).and_then(|h| h.link.lqi)
            {
                lqi.insert(owner.to_string(), value.into());
            }
        }
        data["lqi"] = Value::Object(lqi);
        Ok(data)
    }

    /// For one network's complete MQTT republication: every device's last-hop LQI (`lqi`,
    /// keyed by resource ID) and whether the backend reports LQI at all; per device what the
    /// gateway knows beyond its components (`devices`: software build, date code, node type,
    /// identify and OTA client support, network address from the saved map); per device and
    /// endpoint its clusters, confirmed bindings and recorded reporting configuration
    /// (`endpoints`); and the network record.
    /// The identities earlier installations gave the network's devices, for discovery: read
    /// from storage on request, so nothing stays in memory between republications.
    pub(super) async fn mqtt_identities(&self, principal: &str, network: Uuid) -> ApiResult<Value> {
        if principal != "mqtt" || !self.config.mqtt.enabled {
            return Err(ApiError::new(
                403,
                "permission_denied",
                "internal connector operation",
            ));
        }
        let policy = self.policy(principal)?;
        policy.require("read")?;
        if !policy.network(network) {
            return Err(ApiError::new(
                403,
                "permission_denied",
                "network outside grants",
            ));
        }
        let rows = self
            .store
            .identities(network)
            .await
            .map_err(|_| ApiError::unavailable())?;
        Ok(crate::identity_map::connector_view(&rows))
    }
    pub(super) fn mqtt_device_facts(&self, principal: &str, network: Uuid) -> ApiResult<Value> {
        if principal != "mqtt" || !self.config.mqtt.enabled {
            return Err(ApiError::new(
                403,
                "permission_denied",
                "internal connector operation",
            ));
        }
        let policy = self.policy(principal)?;
        policy.require("read")?;
        if !policy.network(network) {
            return Err(ApiError::new(
                403,
                "permission_denied",
                "network outside grants",
            ));
        }
        // Network addresses as the latest neighbor tables recorded them.
        let mut addresses = BTreeMap::new();
        if let Some(map) = self.inventory.topology.get(&network) {
            for page in &map.pages {
                addresses.insert(page.source_ieee.to_ascii_lowercase(), page.source_address);
                for neighbor in &page.neighbors {
                    addresses
                        .entry(neighbor.ieee.to_ascii_lowercase())
                        .or_insert(neighbor.address);
                }
            }
        }
        let mut lqi = serde_json::Map::new();
        let mut devices = serde_json::Map::new();
        // `bridge/devices` endpoints: each endpoint's clusters from the descriptor and the
        // bindings the device confirmed. The connector drops them after its publication.
        let endpoint = |input: &[u16], output: &[u16]| {
            let names = |clusters: &[u16]| {
                clusters
                    .iter()
                    .map(|c| crate::mqtt_management::devices_cluster_name(*c))
                    .collect::<Vec<_>>()
            };
            json!({"bindings":[],"configured_reportings":[],"clusters":{"input":names(input),"output":names(output)}})
        };
        let mut endpoints = BTreeMap::<Uuid, BTreeMap<u8, Value>>::new();
        // Each component's device, endpoint and IEEE address, for binding targets.
        let mut owners = BTreeMap::new();
        for resource in self
            .inventory
            .resources
            .values()
            .filter(|r| r.network_id == network)
        {
            if let Some(value) = self.heard(resource.id).and_then(|h| h.link.lqi) {
                lqi.insert(resource.id.to_string(), value.into());
            }
            for c in &resource.components {
                owners.insert(
                    c.id,
                    (resource.id, c.endpoint, resource.external_ids.ieee()),
                );
            }
            let own = endpoints.entry(resource.id).or_default();
            let mut facts = json!({"type":"Unknown"});
            if let Some(d) = self.inventory.descriptors.get(&resource.id) {
                own.insert(d.endpoint, endpoint(&d.clusters, &d.output_clusters));
                for e in &d.additional_endpoints {
                    own.insert(e.id, endpoint(&e.input_clusters, &e.output_clusters));
                }
                facts["type"] = json!(if crate::green_power::is_descriptor(d) {
                    "GreenPower"
                } else {
                    match d.node.map(|n| n.logical_type) {
                        Some(0) => "Coordinator",
                        Some(1) => "Router",
                        Some(2) => "EndDevice",
                        _ => "Unknown",
                    }
                });
                if let Some(firmware) = &d.firmware {
                    facts["firmware"] = json!(firmware);
                }
                if let Some(code) = d.date_code() {
                    facts["date_code"] = json!(code);
                }
                // The reporting the device is known to be configured with, on the endpoints the
                // interview read, in Zigbee2MQTT's names; a discrete attribute, which takes no
                // reportable change, shows 0.
                for entry in self
                    .inventory
                    .reportings
                    .get(&resource.id)
                    .into_iter()
                    .flatten()
                {
                    if let Some(list) = own
                        .get_mut(&entry.endpoint)
                        .and_then(|e| e["configured_reportings"].as_array_mut())
                    {
                        list.push(json!({
                            "cluster":crate::mqtt_management::devices_cluster_name(entry.cluster),
                            "attribute":crate::mqtt_management::devices_attribute_name(entry.cluster, entry.attribute),
                            "minimum_report_interval":entry.minimum_interval_s,
                            "maximum_report_interval":entry.maximum_interval_s,
                            "reportable_change":entry.change_raw.unwrap_or(0)}));
                    }
                }
                facts["identify"] = json!(crate::device_signal::identify_endpoint(d).is_some());
                facts["ota"] = json!(
                    d.output_clusters.contains(&crate::ota::CLUSTER)
                        || d.additional_endpoints
                            .iter()
                            .any(|e| e.output_clusters.contains(&crate::ota::CLUSTER))
                );
            }
            if let Some(address) = resource
                .external_ids
                .ieee()
                .and_then(|ieee| addresses.get(&ieee.to_ascii_lowercase()))
            {
                facts["network_address"] = json!(address);
            }
            devices.insert(resource.id.to_string(), facts);
        }
        let n = self.inventory.networks.get(&network);
        let coordinator = n
            .and_then(|n| n.coordinator_identity.as_ref())
            .map(|i| json!(i.coordinator_ieee));
        for binding in self
            .inventory
            .bindings
            .values()
            .filter(|b| b.network_id == network && b.status == "confirmed")
        {
            let Some((owner, source, _)) = owners.get(&binding.source) else {
                continue;
            };
            let destination = binding.destination.id.parse::<Uuid>().ok();
            let target = match binding.destination.kind.as_str() {
                "component" => destination.and_then(|d| owners.get(&d)).map(
                    |(_, endpoint, ieee)| json!({"type":"endpoint","ieee_address":ieee,"endpoint":endpoint}),
                ),
                "network" => coordinator
                    .as_ref()
                    .map(|ieee| json!({"type":"endpoint","ieee_address":ieee,"endpoint":1})),
                "group" => destination
                    .and_then(|d| self.inventory.groups.get(&d))
                    .map(|g| json!({"type":"group","id":g.zigbee_group_id})),
                _ => None,
            };
            let Some(target) = target else {
                continue;
            };
            let entry = endpoints
                .entry(*owner)
                .or_default()
                .entry(*source)
                .or_insert_with(|| json!({"bindings":[]}));
            if let Some(bindings) = entry["bindings"].as_array_mut() {
                bindings.push(
                    json!({"cluster":crate::mqtt_management::devices_cluster_name(binding.cluster),
                    "target":target}),
                );
            }
        }
        let endpoints = endpoints
            .into_iter()
            .map(|(id, own)| (id.to_string(), json!(own)))
            .collect::<serde_json::Map<_, _>>();
        let backend = n.map_or("", |n| n.backend.as_str());
        // The settings Zigbee2MQTT's `options` request changes, for `bridge/info`.
        let entry = self.config.networks.iter().find(|c| c.id == network);
        let log_level = crate::logging::effective(entry.and_then(|e| e.logging.as_ref()))
            .and_then(crate::mqtt_management::options::level_name);
        let transmit_power = entry.and_then(|e| e.transmit_power_dbm);
        Ok(
            json!({"backend_reports_lqi":crate::device_signal::reported(backend).0,
            "lqi":lqi,"devices":devices,"endpoints":endpoints,
            "network":n.map(|n| json!({"name":n.name,"state":n.state,"backend":n.backend,"channel":n.channel,
                "firmware":n.firmware,"coordinator_identity":n.coordinator_identity,
                "permit_join_until":n.permit_join_until,"log_level":log_level,
                "transmit_power_dbm":transmit_power}))}),
        )
    }
}
