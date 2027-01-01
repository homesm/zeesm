use super::*;
use crate::permissions::Policy;
impl Actor {
    pub(super) fn append_topology(&mut self, network: Uuid, id: Uuid, page: crate::topology::Page) {
        let Some(op) = self.operations.get(&id).filter(|op| {
            op.status == "running"
                && op.action == "network.map.scan"
                && op.target.id == network.to_string()
        }) else {
            return;
        };
        let Some(generation) = self.topology_sessions.get(&network).copied() else {
            return;
        };
        let scan = self
            .topology_pending
            .entry(id)
            .or_insert_with(|| crate::topology::Scan::new(op, generation));
        scan.append(page);
    }
    pub(super) async fn finish_topology(
        &mut self,
        network: Uuid,
        id: Uuid,
        result: Value,
    ) -> anyhow::Result<()> {
        let Some(original) = self.operations.get(&id).filter(|o| o.active()).cloned() else {
            self.topology_pending.remove(&id);
            return Ok(());
        };
        let mut op = original;
        let pending = self.topology_pending.remove(&id);
        let valid = pending
            .as_ref()
            .is_some_and(|s| !s.invalid && s.data.pages.iter().any(|p| p.error.is_none()))
            && result["topology_scan"] == true;
        op.updated_at = now();
        op.progress = None;
        if !valid {
            op.status = "failed".into();
            op.error = Some(
                json!({"code":"topology_unavailable","message":"No valid neighbor observations were returned; previous map retained."}),
            );
            self.persist_topology_outcome(op).await;
            return Ok(());
        } else {
            let mut scan = pending.unwrap();
            scan.data.completed_at = op.updated_at.clone();
            scan.data.truncated |= result["truncated"] == true;
            let failed = scan.data.pages.iter().filter(|p| p.error.is_some()).count();
            let links = scan
                .data
                .pages
                .iter()
                .map(|p| p.neighbors.len())
                .sum::<usize>();
            op.status = "succeeded".into();
            op.result = Some(
                json!({"network_id":network,"coverage":"partial","links_observed":links,"failed_pages":failed,
                "truncated":scan.data.truncated,"completed_at":scan.data.completed_at}),
            );
            op.evidence.push(json!({"kind":"protocol_response","at":op.updated_at,"source":"ZDO neighbor tables"}));
            let mut inventory = self.inventory.clone();
            inventory.topology.insert(network, scan.data.into());
            let n = inventory
                .networks
                .get_mut(&network)
                .ok_or_else(|| anyhow::anyhow!("topology network missing"))?;
            n.revision = (n
                .revision
                .parse::<u64>()?
                .checked_add(1)
                .ok_or_else(|| anyhow::anyhow!("network revision exhausted"))?)
            .to_string();
            match self
                .store
                .commit_inventory(vec![op.clone()], inventory)
                .await
            {
                Ok(inventory) => {
                    self.inventory = inventory;
                    self.emit_network(network);
                }
                Err(_) => {
                    op.status = "unknown".into();
                    op.result = None;
                    op.error = Some(
                        json!({"code":"topology_storage_failed","message":"The new map could not be committed; previous observations retained."}),
                    );
                    self.persist_topology_outcome(op).await;
                    return Ok(());
                }
            }
        }
        self.operations.insert(id, op.clone());
        self.emit("operation", op.target.clone(), json!(op));
        Ok(())
    }
    async fn persist_topology_outcome(&mut self, op: Operation) {
        match self.store.operation(op.clone()).await {
            Ok(()) => {
                self.operations.insert(op.operation_id, op.clone());
                self.emit("operation", op.target.clone(), json!(op));
            }
            Err(_) => {
                // One active scan per network bounds this map. Preserve the outcome
                // until it is durable; arm a retry only while that work exists.
                self.topology_outcomes.insert(op.operation_id, op);
                self.topology_retry =
                    Some(tokio::time::Instant::now() + std::time::Duration::from_secs(1));
            }
        }
    }
    pub(super) async fn drive_topology_outcomes(&mut self) {
        if self
            .topology_retry
            .is_none_or(|at| tokio::time::Instant::now() < at)
        {
            return;
        }
        self.topology_retry = None;
        let pending = std::mem::take(&mut self.topology_outcomes);
        for (id, op) in pending {
            if self
                .operations
                .get(&id)
                .is_some_and(|current| current.active())
            {
                self.persist_topology_outcome(op).await;
            }
        }
    }
    pub(super) fn topology_page(
        &mut self,
        principal: &str,
        policy: &Policy,
        id: Option<String>,
        limit: usize,
        cursor: Option<String>,
    ) -> ApiResult<Value> {
        let network = id
            .ok_or_else(|| ApiError::invalid("network ID required"))?
            .parse::<Uuid>()
            .map_err(|_| ApiError::invalid("invalid network ID"))?;
        if !policy.network(network) || !policy.resources.is_empty() {
            return Err(ApiError::new(
                403,
                "permission_denied",
                "Reading a topology map requires access to the whole network.",
            ));
        }
        let n = self
            .inventory
            .networks
            .get(&network)
            .ok_or_else(|| ApiError::new(404, "not_found", "network not found"))?;
        let collection = format!("topology/{network}");
        let items = if cursor.is_some() {
            None
        } else {
            let snapshot = self.inventory.topology.get(&network);
            let summary = json!({"kind":"summary","network_id":network,"operation_id":snapshot.map(|s|s.operation_id),
                "started_at":snapshot.map(|s|&s.started_at),"completed_at":snapshot.map(|s|&s.completed_at),
                "stale":n.state!="ready" || snapshot.is_none_or(|s|self.topology_sessions.get(&network).is_none_or(|generation|s.epoch!=*generation)),
                "coverage":if snapshot.is_some(){"partial"}else{"unobserved"},"truncated":snapshot.is_some_and(|s|s.truncated)});
            Some(
                self.collect_page(
                    std::iter::once(pages::encode(&summary)).chain(
                        self.inventory.resources.values().filter(|r|r.network_id == network).map(|r|
                            pages::encode(&json!({"kind":"node","resource_id":r.id,"ieee":r.external_ids.ieee(),"name":r.name,"availability":r.availability,"battery_powered":crate::topology::battery_powered(r)}))
                        )
                    ).chain(
                        snapshot
                            .into_iter()
                            .flat_map(|s| s.pages.iter())
                            .map(|p| pages::encode(&json!({"kind":"neighbors","observation":p}))),
                    ),
                )?,
            )
        };
        self.page(principal, &collection, items, limit, cursor)
    }
}
