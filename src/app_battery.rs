//! Battery planner: daily samples from battery readings the devices report on their own,
//! and an on-request listing ordered by how soon each battery needs replacing. Device
//! scope comes from the actor, estimates from storage in bounded chunks outside the actor,
//! and the sorted result is frozen like any other paged listing.
use super::*;
use crate::battery::{Estimate, Item};

/// Snapshot collection name of a planner listing.
fn collection(network: Option<Uuid>) -> String {
    network.map_or_else(|| "batteries".into(), |id| format!("batteries/{id}"))
}
impl App {
    /// One page of the battery planner for every authorized device, or for one network.
    /// A cursor continues an earlier listing; without one a new estimate is prepared.
    pub async fn battery_planner(
        &self,
        principal: &str,
        network: Option<String>,
        limit: usize,
        cursor: Option<String>,
    ) -> ApiResult<Value> {
        if cursor.is_some() {
            let page = Action::Query {
                collection: "batteries".into(),
                id: network,
                limit,
                cursor,
            };
            return self.call(principal, page).await;
        }
        if !(1..=250).contains(&limit) {
            return Err(ApiError::invalid("limit must be between 1 and 250"));
        }
        let _preparing = crate::battery::Preparing::start().ok_or_else(|| {
            ApiError::new(
                429,
                "resource_limit",
                "another battery estimate is being prepared; retry shortly",
            )
        })?;
        // Saved networks' devices come from records read and parsed outside the actor.
        let (slot, prefetched) = self
            .prefetch_saved(crate::storage::saved::Fields::Batteries)
            .await?;
        let (reply, devices) = oneshot::channel();
        let scope = Action::BatteryDevices {
            network: network.clone(),
            saved: Some(prefetched),
            reply,
        };
        self.call(principal, scope).await?;
        let (devices, saved) = devices.await.map_err(|_| ApiError::unavailable())??;
        drop(slot);
        let today = crate::battery::today();
        let estimates = self
            .artifacts
            .store
            .battery_estimates(devices, today)
            .await
            .map_err(|_| ApiError::unavailable())?;
        let page = Action::BatteryPage {
            network,
            estimates,
            saved,
            limit,
        };
        self.call(principal, page).await
    }
}
/// A device of a saved network the planner lists, with its last battery reading (stale).
pub struct SavedBattery {
    pub id: Uuid,
    pub network_id: Uuid,
    pub name: String,
    pub reading: Option<Observation>,
}
impl Actor {
    /// The planner's network filter: every readable network, or one readable network, loaded
    /// or saved on disk.
    pub(super) async fn battery_scope(
        &self,
        policy: &crate::permissions::Policy,
        network: Option<&str>,
    ) -> ApiResult<Option<Uuid>> {
        policy.require("read")?;
        let Some(network) = network else {
            return Ok(None);
        };
        let id = network
            .parse::<Uuid>()
            .map_err(|_| ApiError::invalid("invalid network ID"))?;
        if !policy.network(id) {
            return Err(ApiError::new(
                403,
                "permission_denied",
                "network outside grants",
            ));
        }
        if !self.inventory.networks.contains_key(&id) && self.saved_record(id).await?.is_none() {
            return Err(ApiError::new(404, "not_found", "network not found"));
        }
        Ok(Some(id))
    }
    /// Authorized loaded devices with a battery percentage, and the component that reports it.
    fn battery_devices_in<'a>(
        &'a self,
        policy: &'a crate::permissions::Policy,
        network: Option<Uuid>,
    ) -> impl Iterator<Item = (&'a Resource, Uuid)> + 'a {
        self.inventory
            .resources
            .values()
            .filter(move |r| policy.resource(r) && network.is_none_or(|id| r.network_id == id))
            .filter_map(|r| Some((r, crate::battery::component(r)?)))
    }
    /// Authorized devices of saved networks with a battery percentage, from their records.
    async fn saved_batteries(
        &self,
        policy: &crate::permissions::Policy,
        network: Option<Uuid>,
        prefetched: Option<saving::Prefetched>,
    ) -> ApiResult<Vec<SavedBattery>> {
        if network.is_some_and(|id| self.inventory.networks.contains_key(&id)) {
            return Ok(vec![]);
        }
        let parts = self
            .current_parts(prefetched, crate::storage::saved::Fields::Batteries)
            .await?;
        Ok(parts
            .iter()
            .filter(|(id, _)| network.is_none_or(|n| n == *id) && policy.network(*id))
            .flat_map(|(_, part)| {
                part.resources
                    .values()
                    .filter(|r| policy.resource(r))
                    .filter_map(|r| {
                        let component = crate::battery::component(r)?;
                        // A saved network's last readings are no longer current.
                        let reading = part.state.get(&format!("{component}/battery")).map(|o| {
                            let mut o = o.clone();
                            o.stale = true;
                            o
                        });
                        Some(SavedBattery {
                            id: r.id,
                            network_id: r.network_id,
                            name: r.name.clone(),
                            reading,
                        })
                    })
            })
            .collect())
    }
    pub(super) async fn battery_devices(
        &mut self,
        principal: &str,
        network: Option<&str>,
        prefetched: Option<saving::Prefetched>,
    ) -> ApiResult<(Vec<Uuid>, Vec<SavedBattery>)> {
        let policy = self.policy(principal)?;
        let network = self.battery_scope(&policy, network).await?;
        // Today's first readings join the history before it is read.
        self.flush_battery().await;
        let saved = self.saved_batteries(&policy, network, prefetched).await?;
        let devices = self
            .battery_devices_in(&policy, network)
            .map(|(r, _)| r.id)
            .chain(saved.iter().map(|s| s.id))
            .collect();
        Ok((devices, saved))
    }
    /// Combine storage estimates with the current readings, sort by soonest replacement
    /// and freeze the listing. Devices added since the estimate have no history yet.
    pub(super) async fn battery_page(
        &mut self,
        principal: &str,
        network: Option<&str>,
        estimates: Vec<(Uuid, Estimate)>,
        saved: Vec<SavedBattery>,
        limit: usize,
    ) -> ApiResult<Value> {
        let policy = self.policy(principal)?;
        let network = self.battery_scope(&policy, network).await?;
        let estimates: BTreeMap<_, _> = estimates.into_iter().collect();
        let item = |id: Uuid, network_id: Uuid, name: String, reading: Option<&Observation>| {
            let battery = reading.and_then(|o| o.value.as_f64());
            let estimate = estimates.get(&id).copied().unwrap_or_default();
            Item {
                resource_id: id,
                network_id,
                name,
                battery,
                reported_at: reading.and_then(|o| o.observed_at).map(|t| t.to_string()),
                stale: reading.is_none_or(|o| o.stale),
                status: crate::battery::status(battery, &estimate),
                days_left: estimate.days_left,
                samples: estimate.samples,
            }
        };
        let mut items: Vec<Item> = self
            .battery_devices_in(&policy, network)
            .map(|(r, component)| {
                let reading = self.inventory.state.get(&format!("{component}/battery"));
                item(r.id, r.network_id, r.name.clone(), reading)
            })
            .collect();
        // Saved devices loaded since their records were read are already listed above.
        items.extend(
            saved
                .into_iter()
                .filter(|s| !self.inventory.resources.contains_key(&s.id))
                .map(|s| item(s.id, s.network_id, s.name, s.reading.as_ref())),
        );
        crate::battery::sort(&mut items);
        let frozen = self.collect_page(items.iter().map(pages::encode))?;
        drop(items);
        self.page(principal, &collection(network), Some(frozen), limit, None)
    }
    /// Later pages of a frozen planner listing.
    pub(super) async fn battery_cursor(
        &mut self,
        principal: &str,
        policy: &crate::permissions::Policy,
        network: Option<&str>,
        limit: usize,
        cursor: Option<String>,
    ) -> ApiResult<Value> {
        if cursor.is_none() {
            return Err(ApiError::new(404, "not_found", "collection not found"));
        }
        let network = self.battery_scope(policy, network).await?;
        self.page(principal, &collection(network), None, limit, cursor)
    }
    /// Queue a device's first battery reading of the day for the next checkpoint. The
    /// queue holds at most one sample per device and day and is bounded while storage fails.
    pub(super) fn record_battery(&mut self, resource: Uuid, day: i32, level: u8) {
        if self.battery_pending.len() >= 2 * self.config.device_limit()
            || self
                .battery_pending
                .iter()
                .any(|p| p.resource == resource && p.day == day)
        {
            return;
        }
        let sample = crate::battery::Pending {
            resource,
            day,
            level,
        };
        self.battery_pending.push(sample);
    }
    /// Write the queued samples in one storage transaction; a failed write keeps them.
    pub(super) async fn flush_battery(&mut self) {
        if self.battery_pending.is_empty() {
            return;
        }
        let batch = std::mem::take(&mut self.battery_pending);
        match self.store.record_battery(batch.clone()).await {
            Ok(0) => {}
            Ok(skipped) => tracing::warn!(skipped, "battery history quota reached"),
            Err(error) => {
                tracing::error!(%error, "battery history checkpoint failed");
                self.battery_pending = batch;
            }
        }
    }
    /// Drop removed devices' battery history and queued samples.
    pub(super) fn forget_battery(&mut self, resources: Vec<Uuid>) {
        self.battery_pending
            .retain(|p| !resources.contains(&p.resource));
        self.store.forget_battery(resources);
    }
}
