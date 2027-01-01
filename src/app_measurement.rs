//! Measurement readings that depend on the device's identity or its other state: meter values
//! scaled by the multiplier and divisor the device reported (or its model's constants), IKEA
//! battery percentages from older firmware, battery percentages from the battery voltage,
//! zero readings that Tuya plugs report spuriously, held back, and the bounded measurement
//! polling of plugs that do not report. Interpretation lives in `crate::measurement`; this
//! module only supplies device state.
//!
//! Held zero readings are runtime state bounded by the inventory: at most one per held
//! property of a device, dropped when it is observed, replaced or its device is removed.
//!
//! Polling is runtime state bounded by the inventory: at most one read in flight per network,
//! one due entry per device, and a device is read at most once per [`POLL_INTERVAL`]. A
//! network that falls behind reads its devices in turn; nothing accumulates.
use super::*;
use crate::measurement as measure;
use std::{
    collections::{HashMap, VecDeque},
    time::Instant as Clock,
};

/// Time between measurement reads of one polled device (zigbee-herdsman-converters
/// `electricityMeasurementPoll`, 60 s default).
const POLL_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60);
/// Deadline of one poll read.
const POLL_DEADLINE: std::time::Duration = std::time::Duration::from_secs(10);
/// A read whose outcome never arrived stops holding its network after this long.
const POLL_ABANDON: std::time::Duration = std::time::Duration::from_secs(60);
/// How long a zero reading of a plug with [`measure::DELAYED_ZERO`] waits: twice the
/// minimum reporting interval setup configures for these attributes (5 s), plus one second,
/// as zigbee-herdsman-converters `tuya.fz.TS011F_electrical_measurement` waits.
const ZERO_HOLD: std::time::Duration = std::time::Duration::from_secs(11);
/// The Electrical Measurement readings such plugs hold back: RMS voltage, RMS current and
/// active power, as their friendly properties.
const HELD: [(u16, &str); 3] = [
    (0x0505, "rms_voltage"),
    (0x0508, "rms_current"),
    (0x050b, "active_power"),
];

#[derive(Default)]
pub(super) struct Poller {
    /// When each polled device was last read; bounded by the inventory.
    last: HashMap<Uuid, Clock>,
    /// Devices due for a read, in order; rebuilt by every maintenance tick.
    due: VecDeque<Uuid>,
    /// Reads in flight by command ID, at most one per network.
    in_flight: HashMap<Uuid, Flight>,
    /// Zero readings held back: (device, component key, property) -> when the zero is
    /// observed unless another reading of that property arrives first.
    zeros: HashMap<(Uuid, String, &'static str), tokio::time::Instant>,
}
struct Flight {
    network: Uuid,
    device: Uuid,
    started: Clock,
    /// The metering read still to send after this electrical one.
    metering_next: bool,
}

impl Actor {
    /// Adjust one decoded reading before it is observed; `None` drops it.
    pub(super) fn measurement_reading(
        &mut self,
        id: Uuid,
        report: &radio::Report,
        component: &str,
        property: String,
        value: Value,
        checkpoint: bool,
    ) -> Option<(String, Value)> {
        match (report.cluster, report.attribute) {
            (measure::POWER_CONFIGURATION, measure::BATTERY_VOLTAGE)
                if property == measure::VOLTAGE_PROPERTY =>
            {
                self.battery_from_voltage(id, component, &value, checkpoint);
                None
            }
            (measure::POWER_CONFIGURATION, measure::BATTERY_PERCENTAGE)
                if property == "battery" =>
            {
                // IKEA firmware before the cutoff already reports whole percent.
                let undivided = self.inventory.descriptors.get(&id).is_some_and(|d| {
                    crate::vendor_ikea::battery_undivided(
                        &d.manufacturer,
                        &d.model,
                        d.firmware.as_deref(),
                    )
                });
                match value.as_f64() {
                    Some(v) if undivided => Some((property, json!((v * 2.0).min(100.0)))),
                    _ => Some((property, value)),
                }
            }
            (measure::METERING | measure::ELECTRICAL, attribute) => {
                let Some(quantity) = measure::Quantity::of(report.cluster, attribute) else {
                    return Some((property, value));
                };
                let Some(raw) = value.as_f64() else {
                    return Some((property, value));
                };
                // A tier a manufacturer table reads as metered energy is scaled by the factors
                // the metering capability of its endpoint observed; one it reads with its own
                // scale (Bacchus tariffs) is kept as read.
                let tier = (measure::TIERS_FIRST..=measure::TIERS_LAST).contains(&attribute);
                if tier && !self.metered(id, report, &property) {
                    return Some((property, value));
                }
                let factors = if tier {
                    let Some(metering) = self.plans.get(&id).and_then(|plan| {
                        plan.mappings()
                            .find(|m| {
                                m.endpoint == report.endpoint
                                    && m.cluster == measure::METERING
                                    && crate::zcl_semantic::by_primitive(&m.primitive).is_some()
                            })
                            .map(|m| m.component.clone())
                    }) else {
                        return Some((property, value));
                    };
                    metering
                } else if self.unscaled_friendly(id, report) {
                    component.to_owned()
                } else {
                    return Some((property, value));
                };
                let Some(component_id) = self
                    .inventory
                    .resources
                    .get(&id)
                    .and_then(|r| r.components.iter().find(|c| c.key == factors).map(|c| c.id))
                else {
                    return Some((property, value));
                };
                let own = |name: &str| {
                    self.inventory
                        .state
                        .get(&format!("{component_id}/{name}"))
                        .filter(|o| o.quality == "known")
                        .and_then(|o| o.value.as_f64())
                };
                let (multiplier, divisor) = quantity.factor_names();
                let meter = self
                    .inventory
                    .descriptors
                    .get(&id)
                    .and_then(|d| measure::meter(&d.manufacturer, &d.model));
                let factor = measure::factor(quantity, (own(multiplier), own(divisor)), meter);
                let scaled = raw * factor;
                if !scaled.is_finite() {
                    return None;
                }
                if report.cluster == measure::ELECTRICAL && self.delays_zero(id) {
                    return self.held_zero(id, component, property, scaled, checkpoint);
                }
                Some((property, json!(scaled)))
            }
            _ => Some((property, value)),
        }
    }

    /// Whether the device's definition holds back zero readings ([`measure::DELAYED_ZERO`]).
    fn delays_zero(&self, id: Uuid) -> bool {
        self.inventory.descriptors.get(&id).is_some_and(|d| {
            measure::delays_zero(
                &d.manufacturer,
                &d.model,
                measure::application_version(d),
                d.firmware.as_deref(),
            )
        })
    }

    /// An Electrical Measurement reading of a plug that holds back zero readings: a zero
    /// voltage, current or power waits [`ZERO_HOLD`] and is dropped when another reading of
    /// it arrives first; a later held current of zero also sets the power to zero. While the
    /// plug's only switch is off its power reads zero, as upstream assumes.
    fn held_zero(
        &mut self,
        id: Uuid,
        component: &str,
        property: String,
        value: f64,
        checkpoint: bool,
    ) -> Option<(String, Value)> {
        let off = self.single_switch_off(id);
        let Some((_, held)) = HELD.into_iter().find(|(_, name)| *name == property) else {
            if off {
                self.observe(id, component, "active_power", json!(0.0), checkpoint);
            }
            return Some((property, json!(value)));
        };
        let key = (id, component.to_owned(), held);
        self.measurement_poll.zeros.remove(&key);
        if off && held == "active_power" {
            return Some((property, json!(0.0)));
        }
        if off {
            self.observe(id, component, "active_power", json!(0.0), checkpoint);
        }
        if value == 0.0 {
            self.measurement_poll
                .zeros
                .insert(key, tokio::time::Instant::now() + ZERO_HOLD);
            return None;
        }
        Some((property, json!(value)))
    }

    /// Whether the device has exactly one switch and it is observed off.
    fn single_switch_off(&self, id: Uuid) -> bool {
        let Some(r) = self.inventory.resources.get(&id) else {
            return false;
        };
        let mut switches = r
            .components
            .iter()
            .filter(|c| c.capabilities.iter().any(|v| v["id"] == "zeesm.switch"));
        match (switches.next(), switches.next()) {
            (Some(c), None) => self
                .inventory
                .state
                .get(&format!("{}/on", c.id))
                .is_some_and(|o| o.quality == "known" && o.value == json!(false)),
            _ => false,
        }
    }

    /// When the next held zero reading is due.
    pub(super) fn measurement_zero_deadline(&self) -> Option<tokio::time::Instant> {
        self.measurement_poll.zeros.values().min().copied()
    }

    /// Observe held zero readings that no other reading replaced in time.
    pub(super) fn measurement_zero_tick(&mut self) {
        let now = tokio::time::Instant::now();
        let resources = &self.inventory.resources;
        self.measurement_poll
            .zeros
            .retain(|(id, ..), _| resources.contains_key(id));
        let due: Vec<_> = self
            .measurement_poll
            .zeros
            .iter()
            .filter(|(_, at)| **at <= now)
            .map(|(key, _)| key.clone())
            .collect();
        for (id, component, property) in due {
            self.measurement_poll
                .zeros
                .remove(&(id, component.clone(), property));
            self.observe(id, &component, property, json!(0.0), true);
            // A current of zero means no power either (upstream's assumption).
            if property == "rms_current" {
                self.measurement_poll
                    .zeros
                    .remove(&(id, component.clone(), "active_power"));
                self.observe(id, &component, "active_power", json!(0.0), true);
            }
        }
    }

    /// Whether the report decodes through a friendly metering or electrical capability
    /// without the profile's own scaling (an explicit profile scale wins; generic access
    /// keeps wire values).
    /// Whether the device's manufacturer table reads this attribute as `property` in energy the
    /// meter's factors scale ([`crate::vendor::Conv::Metered`]).
    fn metered(&self, id: Uuid, report: &radio::Report, property: &str) -> bool {
        self.inventory
            .descriptors
            .get(&id)
            .and_then(|d| crate::vendor::matching(&d.manufacturer, &d.model))
            .is_some_and(|v| {
                v.attributes().iter().any(|a| {
                    (a.cluster, a.attribute) == (report.cluster, report.attribute)
                        && a.name == property
                        && matches!(a.conv, crate::vendor::Conv::Metered)
                })
            })
    }
    fn unscaled_friendly(&self, id: Uuid, report: &radio::Report) -> bool {
        self.plans.get(&id).is_some_and(|plan| {
            plan.mappings().any(|m| {
                m.endpoint == report.endpoint
                    && m.cluster == report.cluster
                    && m.attribute == report.attribute
                    && m.numerator.is_none()
                    && crate::zcl_semantic::by_primitive(&m.primitive).is_some()
            })
        })
    }

    /// The battery percentage a battery voltage report gives on the model's curve. A device
    /// that reports its battery percentage itself keeps that.
    fn battery_from_voltage(&mut self, id: Uuid, component: &str, volts: &Value, checkpoint: bool) {
        let Some(volts) = volts.as_f64() else {
            return;
        };
        let Some(curve) = self
            .inventory
            .descriptors
            .get(&id)
            .and_then(|d| measure::battery_curve(&d.manufacturer, &d.model))
        else {
            return;
        };
        let Some(component_id) = self.inventory.resources.get(&id).and_then(|r| {
            r.components
                .iter()
                .find(|c| c.key == component)
                .map(|c| c.id)
        }) else {
            return;
        };
        let reported = self
            .inventory
            .state
            .get(&format!("{component_id}/battery"))
            .is_some_and(|o| o.source != measure::VOLTAGE_SOURCE && o.value.is_number());
        if reported {
            return;
        }
        if let Some(percentage) = measure::battery_percentage(curve, volts * 1000.0) {
            self.observe_from(
                id,
                component,
                "battery",
                json!(percentage),
                checkpoint,
                measure::VOLTAGE_SOURCE,
            );
        }
    }

    /// From the maintenance tick: queue every online device whose definition needs its
    /// measurements read and whose last read is a poll interval old, then start reads.
    pub(super) fn measurement_poll_tick(&mut self) {
        let now = Clock::now();
        let resources = &self.inventory.resources;
        let poller = &mut self.measurement_poll;
        poller.last.retain(|id, _| resources.contains_key(id));
        // A read whose outcome never arrived no longer holds its network.
        poller
            .in_flight
            .retain(|_, f| now.duration_since(f.started) < POLL_ABANDON);
        poller.due.clear();
        for r in resources.values() {
            if r.availability != "online"
                || !self.radios.contains_key(&r.network_id)
                || poller
                    .last
                    .get(&r.id)
                    .is_some_and(|at| now.duration_since(*at) < POLL_INTERVAL)
                || poller.in_flight.values().any(|f| f.device == r.id)
            {
                continue;
            }
            let Some(d) = self.inventory.descriptors.get(&r.id) else {
                continue;
            };
            let reads = measure::poll(
                &d.manufacturer,
                &d.model,
                measure::application_version(d),
                d.firmware.as_deref(),
            );
            if reads != 0 {
                poller.due.push_back(r.id);
            }
        }
        let networks = poller
            .due
            .iter()
            .filter_map(|id| resources.get(id).map(|r| r.network_id))
            .collect::<std::collections::BTreeSet<_>>();
        for network in networks {
            self.measurement_poll_next(network);
        }
    }

    /// Start the next due read on a network that has none in flight.
    fn measurement_poll_next(&mut self, network: Uuid) {
        if self
            .measurement_poll
            .in_flight
            .values()
            .any(|f| f.network == network)
        {
            return;
        }
        while let Some(index) = self.measurement_poll.due.iter().position(|id| {
            self.inventory
                .resources
                .get(id)
                .is_some_and(|r| r.network_id == network)
        }) {
            let Some(id) = self.measurement_poll.due.remove(index) else {
                return;
            };
            let Some(d) = self.inventory.descriptors.get(&id) else {
                continue;
            };
            let reads = measure::poll(
                &d.manufacturer,
                &d.model,
                measure::application_version(d),
                d.firmware.as_deref(),
            );
            let metering = reads & measure::POLL_METERING != 0;
            let started = (reads & measure::POLL_ELECTRICAL != 0
                && self.measurement_poll_send(network, id, measure::ELECTRICAL, metering))
                || (metering && self.measurement_poll_send(network, id, measure::METERING, false));
            if started {
                self.measurement_poll.last.insert(id, Clock::now());
                return;
            }
        }
    }

    /// Send one operation-free read of a cluster's polled attributes, as an availability
    /// ping does. False when the device has no component for the cluster or the network's
    /// command queue is full.
    fn measurement_poll_send(
        &mut self,
        network: Uuid,
        id: Uuid,
        cluster: u16,
        metering_next: bool,
    ) -> bool {
        let Some(resource) = self.inventory.resources.get(&id) else {
            return false;
        };
        let Some(ieee) = resource.external_ids.ieee().map(String::from) else {
            return false;
        };
        let Some(component) = resource
            .components
            .iter()
            .find(|c| crate::zcl_generic::cluster_of(c).is_some_and(|c| c.id == cluster))
        else {
            return false;
        };
        let Some(worker) = self.radios.get(&network) else {
            return false;
        };
        let attributes: &[u16] = if cluster == measure::ELECTRICAL {
            &measure::POLL_ELECTRICAL_ATTRIBUTES
        } else {
            &measure::POLL_METERING_ATTRIBUTES
        };
        let command = Uuid::new_v4();
        let request = OperationRequest {
            request_id: command,
            admit_before: now(),
            target: Target {
                kind: "component".into(),
                id: component.id.to_string(),
            },
            action: "zcl.read".into(),
            arguments: json!({"cluster":cluster,"attributes":attributes}),
            timeout_ms: POLL_DEADLINE.as_millis() as u64,
            expected_revision: None,
            confirm_within_ms: None,
        };
        let sent = worker
            .commands
            .try_send(radio::Command {
                _reservation: None,
                id: command,
                request,
                ieee: Some(ieee),
                endpoint: Some(component.endpoint),
                address: None,
                deadline: tokio::time::Instant::now() + POLL_DEADLINE,
            })
            .is_ok();
        if sent {
            self.measurement_poll.in_flight.insert(
                command,
                Flight {
                    network,
                    device: id,
                    started: Clock::now(),
                    metering_next,
                },
            );
        }
        sent
    }

    /// Whether a radio command is a measurement poll read (no operation record owns it).
    pub(super) fn measurement_poll_owns(&self, command: Uuid) -> bool {
        self.measurement_poll.in_flight.contains_key(&command)
    }

    /// A poll read ended: observe what it returned, then send the device's metering read or
    /// the network's next due read.
    pub(super) fn measurement_poll_done(&mut self, command: Uuid, reports: Vec<radio::Report>) {
        let Some(flight) = self.measurement_poll.in_flight.remove(&command) else {
            return;
        };
        for report in reports {
            let _ = self.report(flight.network, report);
        }
        if flight.metering_next
            && self.measurement_poll_send(flight.network, flight.device, measure::METERING, false)
        {
            return;
        }
        self.measurement_poll_next(flight.network);
    }
}
