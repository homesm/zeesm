//! Behaviours that imported Tuya datapoint definitions ask for through `tuyaBase` options
//! (zigbee-herdsman-converters, MIT, `src/lib/tuya.ts`): the gateway pushes its time to a
//! device whose clock drifts when the device reports and the last push is an hour old
//! (`forceTimeUpdates`, only where the definition sets a time epoch, as upstream does), and
//! queries a device's datapoints when it announces itself (`queryOnDeviceAnnounce`) and at the
//! definition's interval (`queryIntervalSeconds`). Binding Basic at setup
//! (`bindBasicOnConfigure`) is a setup step of the synthesized profile.
//!
//! These are operation-free commands, as measurement polls are. Runtime state is bounded by
//! the inventory: one push time and one query deadline per such device, and at most one such
//! command in flight per device. Nothing is restored after a restart: the first report pushes
//! the time and interval queries start one interval after the device is first seen.
use super::*;
use crate::tuya::{BASE_FORCE_TIME, BASE_QUERY_ON_ANNOUNCE, TimeStart};
use std::{collections::HashMap, time::Instant as Clock};

/// Upstream pushes the time again on a report an hour after the last push.
const PUSH_INTERVAL: std::time::Duration = std::time::Duration::from_secs(3600);
/// Deadline of one push or query.
const DEADLINE: std::time::Duration = std::time::Duration::from_secs(10);
/// A command whose outcome never arrived stops holding its device after this long.
const ABANDON: std::time::Duration = std::time::Duration::from_secs(60);
/// The shortest query interval followed; definitions ask for 10 s at the least.
const MIN_INTERVAL: u32 = 10;
/// Tuya cluster commands: datapoint query and time synchronization.
const QUERY: u8 = 0x03;
const TIME: u8 = 0x24;

#[derive(Default)]
pub(super) struct TuyaBase {
    /// When each device was last sent the time unasked.
    pushed: HashMap<Uuid, Clock>,
    /// When each interval-queried device is queried next.
    next_query: HashMap<Uuid, tokio::time::Instant>,
    /// Commands in flight: command ID -> (device, sent).
    in_flight: HashMap<Uuid, (Uuid, Clock)>,
}

/// Whether a report from a device with this definition is due a time push, given its last.
pub(super) fn push_due(device: &crate::tuya::Device, last: Option<Clock>, now: Clock) -> bool {
    device.base & BASE_FORCE_TIME != 0
        && device.time_start != TimeStart::Unset
        && last.is_none_or(|at| now.duration_since(at) >= PUSH_INTERVAL)
}
/// Whether an announcement of a device with this definition is followed by a query.
pub(super) fn announce_query(device: &crate::tuya::Device) -> bool {
    device.base & BASE_QUERY_ON_ANNOUNCE != 0
}
/// The time between interval queries of a device with this definition, if it has one.
pub(super) fn query_interval(device: &crate::tuya::Device) -> Option<std::time::Duration> {
    (device.query_interval > 0)
        .then(|| std::time::Duration::from_secs(u64::from(device.query_interval.max(MIN_INTERVAL))))
}

impl Actor {
    /// A device handled through its imported Tuya definition: the definition and the
    /// component (id, endpoint) that carries its datapoints.
    fn tuya_base_device(&self, id: Uuid) -> Option<(&'static crate::tuya::Device, Uuid, u8)> {
        let resource = self.inventory.resources.get(&id)?;
        let device = crate::tuya::by_profile(&resource.profile_id)?;
        let component = resource.components.iter().find(|c| {
            c.capabilities.iter().any(|v| {
                v["id"]
                    .as_str()
                    .and_then(crate::tuya::by_capability)
                    .is_some_and(|d| std::ptr::eq(d, device))
            })
        })?;
        Some((device, component.id, component.endpoint))
    }

    /// A Tuya datapoint report arrived: push the time when the device's definition asks for
    /// regular updates and the last push is an hour old.
    pub(super) fn tuya_base_reported(&mut self, id: Uuid) {
        let Some((device, component, endpoint)) = self.tuya_base_device(id) else {
            return;
        };
        let now = Clock::now();
        if !push_due(device, self.tuya_base.pushed.get(&id).copied(), now) {
            return;
        }
        let payload = crate::tuya::time_response(
            Utc::now().timestamp(),
            chrono::Local::now().offset().local_minus_utc().into(),
            crate::tuya::time_epoch(Some(device)),
        );
        if self.tuya_base_send(id, component, endpoint, TIME, payload) {
            self.tuya_base.pushed.insert(id, now);
        }
    }

    /// A device announced itself or rejoined: query its datapoints when its definition asks.
    pub(super) fn tuya_base_announced(&mut self, id: Uuid) {
        if let Some((device, component, endpoint)) = self.tuya_base_device(id)
            && announce_query(device)
        {
            self.tuya_base_send(id, component, endpoint, QUERY, vec![]);
        }
    }

    /// From the maintenance tick: one query deadline per device whose definition queries at
    /// an interval, and no state for devices that are gone.
    pub(super) fn tuya_base_schedule(&mut self) {
        let now = tokio::time::Instant::now();
        let mut next = HashMap::new();
        for id in self.inventory.resources.keys() {
            let Some(interval) = self
                .tuya_base_device(*id)
                .and_then(|(device, ..)| query_interval(device))
            else {
                continue;
            };
            let at = self
                .tuya_base
                .next_query
                .get(id)
                .copied()
                .unwrap_or(now + interval);
            next.insert(*id, at);
        }
        self.tuya_base.next_query = next;
        let resources = &self.inventory.resources;
        self.tuya_base
            .pushed
            .retain(|id, _| resources.contains_key(id));
        let clock = Clock::now();
        self.tuya_base
            .in_flight
            .retain(|_, (_, sent)| clock.duration_since(*sent) < ABANDON);
    }

    /// The next interval query.
    pub(super) fn tuya_base_deadline(&self) -> Option<tokio::time::Instant> {
        self.tuya_base.next_query.values().min().copied()
    }

    /// Query every device whose interval passed, when it is online; its next query follows one
    /// interval later either way.
    pub(super) fn tuya_base_tick(&mut self) {
        let now = tokio::time::Instant::now();
        let due = self
            .tuya_base
            .next_query
            .iter()
            .filter(|(_, at)| **at <= now)
            .map(|(id, _)| *id)
            .collect::<Vec<_>>();
        for id in due {
            let Some((device, component, endpoint)) = self.tuya_base_device(id) else {
                self.tuya_base.next_query.remove(&id);
                continue;
            };
            let Some(interval) = query_interval(device) else {
                self.tuya_base.next_query.remove(&id);
                continue;
            };
            self.tuya_base.next_query.insert(id, now + interval);
            if self
                .inventory
                .resources
                .get(&id)
                .is_some_and(|r| r.availability == "online")
            {
                self.tuya_base_send(id, component, endpoint, QUERY, vec![]);
            }
        }
    }

    /// Whether a radio command is one of these (no operation record owns it).
    pub(super) fn tuya_base_owns(&self, command: Uuid) -> bool {
        self.tuya_base.in_flight.contains_key(&command)
    }

    /// A push or query ended. A query's answer arrives as ordinary reports.
    pub(super) fn tuya_base_done(&mut self, command: Uuid) {
        self.tuya_base.in_flight.remove(&command);
    }

    /// Send one operation-free Tuya cluster command. False when the device already has one in
    /// flight, is not on a running network or the network's command queue is full.
    fn tuya_base_send(
        &mut self,
        id: Uuid,
        component: Uuid,
        endpoint: u8,
        command: u8,
        payload: Vec<u8>,
    ) -> bool {
        if self.tuya_base.in_flight.values().any(|(d, _)| *d == id) {
            return false;
        }
        let Some(resource) = self.inventory.resources.get(&id) else {
            return false;
        };
        let Some(ieee) = resource.external_ids.ieee().map(String::from) else {
            return false;
        };
        let Some(worker) = self.radios.get(&resource.network_id) else {
            return false;
        };
        let command_id = Uuid::new_v4();
        let request = OperationRequest {
            request_id: command_id,
            admit_before: now(),
            target: Target {
                kind: "component".into(),
                id: component.to_string(),
            },
            action: "zcl.command".into(),
            arguments: json!({"cluster":crate::tuya::CLUSTER,"command":command,"payload_hex":hex::encode(payload)}),
            timeout_ms: DEADLINE.as_millis() as u64,
            expected_revision: None,
            confirm_within_ms: None,
        };
        let sent = worker
            .commands
            .try_send(radio::Command {
                _reservation: None,
                id: command_id,
                request,
                ieee: Some(ieee),
                endpoint: Some(endpoint),
                address: None,
                deadline: tokio::time::Instant::now() + DEADLINE,
            })
            .is_ok();
        if sent {
            self.tuya_base
                .in_flight
                .insert(command_id, (id, Clock::now()));
        }
        sent
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(m: &str) -> &'static crate::tuya::Device {
        crate::tuya::devices()
            .iter()
            .find(|d| d.model == m)
            .unwrap()
    }

    #[test]
    fn imported_base_options_decide_pushes_and_queries() {
        let now = Clock::now();
        // TRV601: forceTimeUpdates with timeStart 1970.
        let trv = model("TRV601");
        assert!(push_due(trv, None, now));
        assert!(!push_due(trv, Some(now), now));
        assert!(push_due(trv, Some(now), now + PUSH_INTERVAL));
        assert!(!push_due(trv, Some(now), now + PUSH_INTERVAL / 2));
        assert!(!announce_query(trv));
        assert_eq!(query_interval(trv), None);
        // TS0601_smoke_co: forceTimeUpdates without an epoch pushes nothing, as upstream
        // sends no time without one; it queries when it announces itself.
        let smoke = model("TS0601_smoke_co");
        assert!(!push_due(smoke, None, now));
        assert!(announce_query(smoke));
        // Query intervals: 10 minutes, 10 s, and none.
        assert_eq!(
            query_interval(model("BLE-YL01")),
            Some(std::time::Duration::from_secs(600))
        );
        assert_eq!(
            query_interval(model("TOWSMR1")),
            Some(std::time::Duration::from_secs(10))
        );
        assert!(announce_query(model("BLE-YL01")));
        assert_eq!(query_interval(model("ZG-205Z")), None);
    }
}
