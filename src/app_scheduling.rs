//! Reservations follow the queued command through transmission or discard.
use super::*;
use std::{
    collections::BTreeSet,
    sync::{Arc, Weak},
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
const RADIO_BYTES: usize = 512 * 1024;
pub(crate) struct Reservation {
    _operation: OwnedSemaphorePermit,
    _bytes: OwnedSemaphorePermit,
    _devices: Vec<OwnedSemaphorePermit>,
}
#[derive(Default)]
pub(super) struct Budgets {
    networks: BTreeMap<Uuid, NetworkBudget>,
    devices: BTreeMap<(Uuid, String), Weak<Semaphore>>,
}
struct NetworkBudget {
    bytes: Arc<Semaphore>,
    operations: Arc<Semaphore>,
}
pub(crate) fn value_cost(value: &Value) -> usize {
    match value {
        Value::String(v) => v.capacity(),
        Value::Array(v) => {
            v.capacity() * std::mem::size_of::<Value>() + v.iter().map(value_cost).sum::<usize>()
        }
        // Include spare B-tree node capacity, keys and recursively owned values.
        Value::Object(v) => {
            1024 + v
                .iter()
                .map(|(k, v)| 128 + k.capacity() + value_cost(v))
                .sum::<usize>()
        }
        _ => 0,
    }
}
impl Budgets {
    pub(super) fn reserve(
        &mut self,
        network: Uuid,
        ieee: Option<&str>,
        request: &OperationRequest,
    ) -> ApiResult<Reservation> {
        let mut addresses = BTreeSet::new();
        if let Some(ieee) = ieee {
            addresses.insert(ieee);
        }
        for field in ["members", "remove_members"] {
            if let Some(members) = request.arguments[field].as_array() {
                for member in members {
                    if let Some(ieee) = member["ieee"].as_str() {
                        addresses.insert(ieee);
                    }
                }
            }
        }
        if let Some(source) = request.arguments["source"]["ieee"].as_str() {
            addresses.insert(source);
        }
        let bytes = 512
            + addresses.len() * std::mem::size_of::<OwnedSemaphorePermit>()
            + request.action.capacity()
            + request.admit_before.capacity()
            + request.target.kind.capacity()
            + request.target.id.capacity()
            + request
                .expected_revision
                .as_ref()
                .map_or(0, String::capacity)
            + ieee.map_or(0, str::len)
            + value_cost(&request.arguments);
        let network_budget = self
            .networks
            .entry(network)
            .or_insert_with(|| NetworkBudget {
                bytes: Arc::new(Semaphore::new(RADIO_BYTES)),
                operations: Arc::new(Semaphore::new(128)),
            });
        let operation = network_budget
            .operations
            .clone()
            .try_acquire_owned()
            .map_err(|_| {
                ApiError::new(
                    429,
                    "resource_limit",
                    "radio command limit reached (128 outstanding)",
                )
            })?;
        let network_budget = network_budget.bytes.clone();
        // Keep four KiB available for the bounded shutdown pairing-close request.
        if bytes > RADIO_BYTES - 4096 || network_budget.available_permits() < bytes + 4096 {
            return Err(ApiError::new(
                429,
                "resource_limit",
                "radio command byte budget reached",
            ));
        }
        let bytes = network_budget
            .try_acquire_many_owned(bytes as u32)
            .map_err(|_| {
                ApiError::new(429, "resource_limit", "radio command byte budget reached")
            })?;
        self.devices.retain(|_, budget| budget.strong_count() > 0);
        let mut devices = Vec::with_capacity(addresses.len());
        for ieee in addresses {
            let key = (network, ieee.to_owned());
            let budget = self
                .devices
                .get(&key)
                .and_then(Weak::upgrade)
                .unwrap_or_else(|| {
                    let budget = Arc::new(Semaphore::new(16));
                    self.devices.insert(key, Arc::downgrade(&budget));
                    budget
                });
            devices.push(budget.try_acquire_owned().map_err(|_| {
                ApiError::new(
                    429,
                    "resource_limit",
                    "device command limit reached (16 outstanding)",
                )
            })?);
        }
        Ok(Reservation {
            _operation: operation,
            _bytes: bytes,
            _devices: devices,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn network_operation_reservations_bound_cached_and_inflight_work() {
        let mut budgets = Budgets::default();
        let request = OperationRequest {
            request_id: Uuid::new_v4(),
            admit_before: String::new(),
            target: Target {
                kind: "network".into(),
                id: Uuid::nil().to_string(),
            },
            action: "diagnostics.scan".into(),
            arguments: json!({}),
            timeout_ms: 5000,
            expected_revision: None,
            confirm_within_ms: None,
        };
        let mut held = Vec::new();
        for _ in 0..128 {
            held.push(budgets.reserve(Uuid::nil(), None, &request).unwrap());
        }
        let Err(error) = budgets.reserve(Uuid::nil(), None, &request) else {
            panic!("operation cap exceeded")
        };
        assert!(error.message.contains("128 outstanding"));
        let independent = budgets.reserve(Uuid::new_v4(), None, &request).unwrap();
        held.pop();
        held.push(budgets.reserve(Uuid::nil(), None, &request).unwrap());
        drop(held);
        drop(independent);
        assert_eq!(
            budgets.networks[&Uuid::nil()]
                .operations
                .available_permits(),
            128
        );
        assert_eq!(
            budgets.networks[&Uuid::nil()].bytes.available_permits(),
            RADIO_BYTES
        );
    }
}
