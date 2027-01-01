//! What a radio check needs from the actor: the radio's current settings and whether a network
//! of this gateway holds its connection. Checks themselves run outside the actor.
use super::*;
use crate::radio_check::{Use, checkable, connection};

impl Actor {
    pub(super) fn radio_check_target(&self, principal: &str, id: Uuid) -> ApiResult<Value> {
        // Whole-gateway authority: a check opens any configured radio and reports the network
        // it serves.
        crate::configuration::authorize(&self.policy(principal)?)?;
        let radio = self
            .config
            .radio(id)
            .ok_or_else(|| ApiError::new(404, "not_found", "No radio has this id."))?
            .radio;
        if !checkable(&radio.backend) {
            return Err(ApiError::new(
                409,
                "check_unavailable",
                "Emulated radios have no firmware to check.",
            ));
        }
        // A running network worker owns the connection; its own start verified the firmware.
        let network = self
            .config
            .networks
            .iter()
            .filter(|n| n.coordinator_id == Some(id) && self.radios.contains_key(&n.id))
            .filter_map(|n| self.inventory.networks.get(&n.id))
            .map(|n| Use {
                name: n.name.clone(),
                ready: n.state == "ready",
                firmware: n.firmware.clone(),
                ieee: n
                    .coordinator_identity
                    .as_ref()
                    .map(|i| i.coordinator_ieee.clone()),
            })
            .next();
        serde_json::to_value(crate::radio_check::Target::new(radio, network))
            .map_err(|_| ApiError::unavailable())
    }
    pub(super) fn radio_checks_view(&self, principal: &str) -> ApiResult<Value> {
        crate::configuration::authorize(&self.policy(principal)?)?;
        let radios: Vec<_> = self
            .config
            .radios()
            .filter(|r| checkable(&r.radio.backend))
            .map(|r| (r.radio.id, connection(r.radio)))
            .collect();
        Ok(self.radio_checks.view(&radios))
    }
    /// After a configuration change: queue a check for each added radio and each radio whose
    /// connection settings changed, and forget the results of removed radios.
    pub(super) fn radios_reconfigured(&mut self, before: &BTreeMap<Uuid, String>) {
        let mut radios = vec![];
        let mut changed = vec![];
        for r in self.config.radios() {
            if !checkable(&r.radio.backend) {
                continue;
            }
            radios.push(r.radio.id);
            let current = connection(r.radio);
            if before.get(&r.radio.id) != Some(&current) {
                changed.push((r.radio.id, current));
            }
        }
        self.radio_checks
            .configured(&radios, changed.iter().map(|(id, _)| *id).collect());
        for (id, current) in changed {
            let value = self.radio_checks.item(id, &current);
            let _ = self.radio_check_changed(id, value);
        }
    }
    /// Sends a radio's check state on the event stream; only administrators receive it.
    pub(super) fn radio_check_changed(&mut self, id: Uuid, value: Value) -> ApiResult<Value> {
        self.emit(
            "radio_check",
            Target {
                kind: "radio".into(),
                id: id.to_string(),
            },
            value,
        );
        Ok(Value::Null)
    }
    pub(super) fn radio_connections(&self) -> BTreeMap<Uuid, String> {
        self.config
            .radios()
            .map(|r| (r.radio.id, connection(r.radio)))
            .collect()
    }
}
