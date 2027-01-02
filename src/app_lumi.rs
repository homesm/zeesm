//! Aqara/Xiaomi (Lumi) runtime behavior: device-requested writes (keep settings after a reset
//! announcement, stay joined), states the gateway clears after a timeout because these sensors
//! only report their start (occupancy, vibration), the hold state of older wall-switch rockers,
//! the timing-based hold of the WXKG01LM button and position read-back of curtain motors whose
//! reported position is unreliable. All maps are bounded runtime state; a restart drops
//! pending timers and leaves the last observation.
use super::*;
use crate::vendor::Vendor;
use std::collections::BTreeSet;
use tokio::time::Instant as Clock;

/// Pending device-requested writes, running clear timers, held rockers and pressed buttons.
const LIMIT: usize = 64;
const TIMERS: usize = 4096;
const HOLDS: usize = 256;
/// WXKG01LM: a press not released within a second is a hold; a hold whose release never
/// arrives is forgotten after four more seconds (zigbee-herdsman-converters defaults).
const HOLD_AFTER: std::time::Duration = std::time::Duration::from_secs(1);
const HOLD_EXPIRES: std::time::Duration = std::time::Duration::from_secs(5);
/// The vibration state clears this long after the last reported vibration.
const VIBRATION_SECONDS: u64 = 90;
/// A position read's own answer is an Analog Output report too: a device is read back at most
/// once in this window, which also bounds reads while a motor reports its travel.
const POSITION_READ_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5);

/// One automatic curtain calibration (lumi.ts `lumi_curtain_automatic_calibration_ZNCLDJ01LM`):
/// after the reset write succeeds, wait 3 s, run to fully open, wait for the motor to move and
/// stop, wait 1 s and mark the first end; wait 3 s, run to fully closed, and mark the second
/// end the same way. The motor state is the vendor `status` (closing, opening, stopped,
/// blocked), checked every half second; a run that does not finish in time stops the
/// procedure.
struct Calibration {
    reset: Uuid,
    stage: Stage,
    /// The next check.
    at: Clock,
    /// When the current run is given up.
    deadline: Clock,
}
#[derive(Clone, Copy, PartialEq, Debug)]
enum Stage {
    /// Waiting for the reset write.
    Reset,
    /// Pausing before run `n` (1 to fully open, 2 to fully closed).
    Pause(u8),
    /// Run `n` requested; whether the motor was seen moving.
    Run(u8, bool),
    /// Run `n` ended; mark that end.
    Mark(u8),
}
/// Calibrations at once, the pause after a reset or mark, the settle time before marking and
/// the longest run.
const CALIBRATIONS: usize = 16;
const CALIBRATION_PAUSE: std::time::Duration = std::time::Duration::from_secs(3);
const CALIBRATION_SETTLE: std::time::Duration = std::time::Duration::from_secs(1);
const CALIBRATION_POLL: std::time::Duration = std::time::Duration::from_millis(500);
const CALIBRATION_RUN: std::time::Duration = std::time::Duration::from_secs(180);
/// A motor that does not start moving this long after a run request stops the calibration.
const CALIBRATION_START: std::time::Duration = std::time::Duration::from_secs(20);

struct Press {
    at: Clock,
    held: bool,
}

#[derive(Default)]
pub(super) struct Lumi {
    /// (resource, action) -> vendor component and arguments.
    writes: BTreeMap<(Uuid, &'static str), (Uuid, Value)>,
    /// Settings a sleeping device takes only while awake: resource -> (vendor component, the
    /// operation that first sent them, their arguments).
    wake_writes: BTreeMap<Uuid, (Uuid, Uuid, Value)>,
    /// The external temperature last given to each W600, to answer its requests for it.
    samples: BTreeMap<Uuid, (f64, Clock)>,
    /// Running automatic curtain calibrations by resource.
    calibrations: BTreeMap<Uuid, Calibration>,
    /// (resource, component key, property) -> when it reads as false, and the source.
    clears: BTreeMap<(Uuid, String, &'static str), (Clock, &'static str)>,
    /// Wall-switch rockers currently held: (resource, endpoint).
    holds: BTreeSet<(Uuid, u8)>,
    /// WXKG01LM buttons pressed down and not yet released: (resource, endpoint).
    presses: BTreeMap<(Uuid, u8), Press>,
    /// When each curtain motor's position was last read back.
    position_reads: BTreeMap<Uuid, Clock>,
}

impl Actor {
    /// The Lumi handler of a device's vendor component, when it has one.
    pub(super) fn lumi_vendor(&self, id: Uuid) -> Option<(Uuid, Vendor)> {
        self.inventory
            .resources
            .get(&id)?
            .components
            .iter()
            .find_map(|c| {
                c.capabilities.iter().find_map(|v| {
                    v["id"]
                        .as_str()
                        .and_then(crate::vendor::by_capability)
                        .filter(|v| v.lumi)
                        .map(|v| (c.id, v))
                })
            })
    }

    /// Queue an argument-free vendor action the device asked for (a reset announcement or a
    /// pending leave); at most one per device and action, bounded overall.
    pub(super) fn queue_lumi_write(&mut self, id: Uuid, action: &'static str) {
        let Some((component, _)) = self.lumi_vendor(id) else {
            return;
        };
        let key = (id, action);
        if self.lumi.writes.len() < LIMIT || self.lumi.writes.contains_key(&key) {
            self.lumi.writes.insert(key, (component, json!({})));
        }
    }

    /// Remember the external temperature given to a W600 (bounded).
    pub(super) fn lumi_sample(&mut self, id: Uuid, celsius: f64) {
        if self.lumi.samples.len() < LIMIT || self.lumi.samples.contains_key(&id) {
            self.lumi.samples.insert(id, (celsius, Clock::now()));
        }
    }

    /// A W600 asks for its external temperature: resend the last one given within a minute
    /// (upstream treats older samples as stale and sends nothing).
    pub(super) fn lumi_sample_requested(&mut self, id: Uuid, component: Uuid) {
        if let Some((celsius, at)) = self.lumi.samples.get(&id).copied()
            && at.elapsed() <= std::time::Duration::from_secs(60)
        {
            self.lumi_send(
                id,
                component,
                json!({"external_temperature_input": celsius}),
            );
        }
    }

    /// Queue a vendor setting the gateway sends on its own (a W100 asking for its state).
    pub(super) fn lumi_send(&mut self, id: Uuid, component: Uuid, arguments: Value) {
        let key = (id, "vendor.set");
        if self.lumi.writes.len() < LIMIT || self.lumi.writes.contains_key(&key) {
            self.lumi.writes.insert(key, (component, arguments));
        }
    }

    /// Remember a setting the cube T1 Pro takes only while awake (lumi.ts
    /// `lumi_cube_operation_mode` waits for the cube's next heartbeat). The latest request per
    /// device wins; bounded overall.
    pub(super) fn lumi_wake_pending(
        &mut self,
        id: Uuid,
        component: Uuid,
        operation: Uuid,
        arguments: Value,
    ) {
        if self.lumi.wake_writes.len() < LIMIT || self.lumi.wake_writes.contains_key(&id) {
            self.lumi
                .wake_writes
                .insert(id, (component, operation, arguments));
        }
    }

    /// The device is awake: send its pending setting again unless the first write succeeded
    /// or is still under way.
    pub(super) fn lumi_woke(&mut self, id: Uuid) {
        let Some((component, operation, _)) = self.lumi.wake_writes.get(&id) else {
            return;
        };
        let (component, operation) = (*component, *operation);
        // Finished operations keep only their retained record (status), not the operation.
        match self.operations.status(&operation) {
            Some("queued" | "running") => {}
            Some(status) if status != "succeeded" => {
                if let Some((_, _, arguments)) = self.lumi.wake_writes.remove(&id) {
                    tracing::info!(resource=%id, "sending a pending setting now that the device is awake");
                    if self.lumi.writes.len() < LIMIT {
                        self.lumi
                            .writes
                            .insert((id, "vendor.set"), (component, arguments));
                    }
                }
            }
            _ => {
                self.lumi.wake_writes.remove(&id);
            }
        }
    }

    pub(super) async fn drive_lumi_writes(&mut self) {
        for ((id, action), (component, arguments)) in std::mem::take(&mut self.lumi.writes) {
            let request = OperationRequest {
                request_id: Uuid::new_v4(),
                admit_before: (Utc::now() + Duration::seconds(30)).to_rfc3339(),
                target: Target {
                    kind: "component".into(),
                    id: component.to_string(),
                },
                action: action.into(),
                arguments: arguments.clone(),
                timeout_ms: 30_000,
                expected_revision: None,
                confirm_within_ms: None,
            };
            match self.submit("admin", request).await {
                Ok(_) => tracing::info!(resource=%id, action, "Aqara device request answered"),
                // A transient refusal retries on the next pass.
                Err(error) if matches!(error.status, 409 | 429 | 503) => {
                    self.lumi
                        .writes
                        .insert((id, action), (component, arguments));
                }
                Err(error) => {
                    tracing::warn!(resource=%id, action, code=error.code, "Aqara device request refused")
                }
            }
        }
    }

    /// Clear a boolean state after `seconds` unless it is reported again first.
    fn schedule_clear(
        &mut self,
        id: Uuid,
        component: &str,
        property: &'static str,
        seconds: u64,
        source: &'static str,
    ) {
        let key = (id, component.to_owned(), property);
        if self.lumi.clears.len() < TIMERS || self.lumi.clears.contains_key(&key) {
            let at = Clock::now() + std::time::Duration::from_secs(seconds);
            self.lumi.clears.insert(key, (at, source));
        } else {
            tracing::warn!(resource=%id, property, "clear timer capacity reached; the state stays set");
        }
    }

    /// IKEA TRADFRI motion sensor (zigbee-herdsman-converters ikea.ts `tradfriOccupancy`): an
    /// On with timed off sets occupancy, cleared when its on-time (tenths of a second, rounded
    /// up to whole seconds) passes without another; an on-time of zero leaves it set. While
    /// no occupancy is running, a frame flagged "accept only when on" (the light is above the
    /// night-mode threshold) is ignored.
    pub(super) fn timed_occupancy(&mut self, id: Uuid, component: &str, parameters: &Value) {
        let key = (id, component.to_owned(), "occupancy");
        let running = self.lumi.clears.contains_key(&key);
        if parameters["only_when_on"] == true && !running {
            return;
        }
        let tenths = parameters["on_time_ds"].as_u64().unwrap_or(0);
        self.observe(id, component, "occupancy", json!(true), true);
        if tenths == 0 {
            self.lumi.clears.remove(&key);
        } else {
            self.schedule_clear(
                id,
                component,
                "occupancy",
                tenths.div_ceil(10),
                "zeesm.occupancy_timeout",
            );
        }
    }

    /// Adjust a decoded reading: coverings that report open percentages, plain-lux
    /// illuminance and plain-ppm CO2, implausible climate values, and occupancy that only the
    /// timeout clears. `None` drops the observation.
    pub(super) fn lumi_reading(
        &mut self,
        id: Uuid,
        report: &radio::Report,
        component: &str,
        property: &str,
        value: Value,
    ) -> Option<Value> {
        // Lift and tilt of coverings that report open percentages.
        if matches!(property, "position" | "tilt")
            && report.cluster == crate::cover::WINDOW_COVERING
        {
            let kind = self
                .inventory
                .descriptors
                .get(&id)
                .map_or(0, |d| crate::cover::kind(&d.manufacturer, &d.model));
            return Some(crate::cover::reading(kind, value));
        }
        // Only these readings have Lumi adjustments; skip the device lookup for the rest.
        if !matches!(
            property,
            "illuminance" | "temperature" | "pressure" | "occupancy" | "co2" | "power_outage_count"
        ) {
            return Some(value);
        }
        let Some((vendor_component, vendor)) = self.lumi_vendor(id) else {
            return Some(value);
        };
        let Some(model) = vendor.model else {
            return Some(value);
        };
        use crate::vendor_lumi_reports::{
            BOUNDED_CLIMATE, MOTION, OUTAGE_RESTORE, PLAIN_CO2, PLAIN_ILLUMINANCE,
        };
        match property {
            // A device that lost its bindings and reporting in a power loss gets them again.
            "power_outage_count" if model.has(OUTAGE_RESTORE) => {
                let previous = self
                    .inventory
                    .state
                    .get(&format!("{vendor_component}/power_outage_count"))
                    .filter(|o| o.quality == "known")
                    .and_then(|o| o.value.as_f64());
                if value
                    .as_f64()
                    .zip(previous)
                    .is_some_and(|(count, previous)| count > previous)
                {
                    tracing::info!(resource=%id, "Aqara device lost power; running its setup again");
                    self.restore_device_setup(id);
                }
            }
            "illuminance" if model.has(PLAIN_ILLUMINANCE) && report.cluster == 0x0400 => {
                // There is no illuminance report without movement (lumi.ts `lumi_illuminance`).
                let occupancy = self.inventory.resources.get(&id).and_then(|r| {
                    r.components
                        .iter()
                        .find(|c| c.capabilities.iter().any(|v| v["id"] == "zeesm.occupancy"))
                        .map(|c| c.key.clone())
                });
                if let Some(key) = occupancy
                    && let Some(seconds) = model.occupancy_timeout(None)
                {
                    self.observe(id, &key, "occupancy", json!(true), true);
                    self.schedule_clear(id, &key, "occupancy", seconds, "zeesm.occupancy_timeout");
                }
                return report
                    .value
                    .as_u64()
                    .filter(|v| *v < 0xffff)
                    .map(|v| json!(v));
            }
            // The air monitor reports ppm, not the ZCL fraction of one.
            "co2" if model.has(PLAIN_CO2) && report.cluster == 0x040d => {
                return report
                    .value
                    .as_f64()
                    .filter(|v| v.is_finite() && (0.0..=100_000.0).contains(v))
                    .map(|v| json!(v.floor()));
            }
            "temperature" if model.has(BOUNDED_CLIMATE) => {
                return value
                    .as_f64()
                    .filter(|v| *v > -65.0 && *v < 65.0)
                    .map(|_| value);
            }
            "pressure" if model.has(BOUNDED_CLIMATE) => {
                return value
                    .as_f64()
                    .filter(|v| *v > 500.0 && *v < 2000.0)
                    .map(|_| value);
            }
            "occupancy" if model.has(MOTION) => {
                // These sensors never report the end of motion; a reported "clear" is noise.
                if value != json!(true) {
                    return None;
                }
                let interval = self
                    .inventory
                    .state
                    .get(&format!("{vendor_component}/detection_interval"))
                    .and_then(|o| o.value.as_f64());
                let seconds = model.occupancy_timeout(interval)?;
                self.schedule_clear(
                    id,
                    component,
                    "occupancy",
                    seconds,
                    "zeesm.occupancy_timeout",
                );
            }
            _ => {}
        }
        Some(value)
    }

    /// Read back the position of a curtain motor whose reported position is unreliable
    /// (lumi.ts `lumiReadPositionOnReport`): after any Analog Output report, after Basic
    /// 0x0404 reports the motor stopped, or after a Multistate Output stop state.
    pub(super) fn lumi_position_report(&mut self, id: Uuid, report: &radio::Report) {
        use crate::vendor::{ANALOG_OUTPUT, MULTISTATE_OUTPUT, PRESENT_VALUE};
        use crate::vendor_lumi_reports::{
            READ_POSITION, READ_POSITION_ANALOG, READ_POSITION_BASIC, READ_POSITION_MULTISTATE,
        };
        if !matches!(report.cluster, 0x0000 | ANALOG_OUTPUT | MULTISTATE_OUTPUT) {
            return;
        }
        let Some((_, vendor)) = self.lumi_vendor(id).filter(|(_, v)| v.has(READ_POSITION)) else {
            return;
        };
        let read = match (report.cluster, report.attribute) {
            (ANALOG_OUTPUT, _) => vendor.has(READ_POSITION_ANALOG),
            (0x0000, 0x0404) => vendor.has(READ_POSITION_BASIC) && report.value.as_u64() == Some(0),
            (MULTISTATE_OUTPUT, PRESENT_VALUE) => {
                vendor.has(READ_POSITION_MULTISTATE) && report.value.as_u64().is_some_and(|v| v > 1)
            }
            _ => false,
        };
        let now = Clock::now();
        if !read
            || self
                .lumi
                .position_reads
                .get(&id)
                .is_some_and(|at| now < *at + POSITION_READ_INTERVAL)
        {
            return;
        }
        if self.lumi.position_reads.len() >= TIMERS {
            self.lumi
                .position_reads
                .retain(|_, at| now < *at + POSITION_READ_INTERVAL);
            if self.lumi.position_reads.len() >= TIMERS {
                return;
            }
        }
        self.lumi.position_reads.insert(id, now);
        self.queue_lumi_write(id, "vendor.read_position");
    }

    /// A vibration event sets the vibration state until no vibration is reported for a while.
    pub(super) fn lumi_vibration(&mut self, id: Uuid) {
        let Some(key) = self.lumi_vendor(id).and_then(|(component, _)| {
            self.inventory
                .resources
                .get(&id)?
                .components
                .iter()
                .find(|c| c.id == component)
                .map(|c| c.key.clone())
        }) else {
            return;
        };
        self.observe(id, &key, "vibration", json!(true), true);
        self.schedule_clear(
            id,
            &key,
            "vibration",
            VIBRATION_SECONDS,
            "zeesm.vibration_timeout",
        );
    }

    /// Start an automatic calibration after its reset write (operation `reset`).
    pub(super) fn lumi_calibrate(&mut self, id: Uuid, reset: Uuid) {
        if self.lumi.calibrations.len() < CALIBRATIONS || self.lumi.calibrations.contains_key(&id) {
            self.lumi.calibrations.insert(
                id,
                Calibration {
                    reset,
                    stage: Stage::Reset,
                    at: Clock::now() + CALIBRATION_POLL,
                    deadline: Clock::now() + CALIBRATION_RUN,
                },
            );
        }
    }

    /// Advance automatic calibrations whose next check is due.
    fn lumi_calibration_tick(&mut self, now: Clock) {
        let due: Vec<_> = self
            .lumi
            .calibrations
            .iter()
            .filter(|(_, c)| c.at <= now)
            .map(|(id, c)| (*id, c.reset, c.stage, c.deadline))
            .collect();
        for (id, reset, stage, deadline) in due {
            let Some((vendor, cover)) = self.calibration_components(id) else {
                self.lumi.calibrations.remove(&id);
                continue;
            };
            let moving = self
                .inventory
                .state
                .get(&format!("{vendor}/status"))
                .is_some_and(|o| matches!(o.value.as_str(), Some("opening" | "closing")));
            let next = match stage {
                Stage::Reset => match self.operations.status(&reset) {
                    Some("queued" | "running") => Some((Stage::Reset, now + CALIBRATION_POLL)),
                    Some("succeeded") => Some((Stage::Pause(1), now + CALIBRATION_PAUSE)),
                    _ => None,
                },
                Stage::Pause(run) => {
                    let position = if run == 1 { 100 } else { 0 };
                    self.lumi.writes.insert(
                        (id, "cover.position.set"),
                        (cover, json!({"position":position})),
                    );
                    if let Some(c) = self.lumi.calibrations.get_mut(&id) {
                        c.deadline = now + CALIBRATION_START;
                    }
                    Some((Stage::Run(run, false), now + CALIBRATION_POLL))
                }
                Stage::Run(..) if now > deadline => None,
                Stage::Run(run, seen) if moving => {
                    // Once moving, the run may take up to three minutes.
                    if !seen && let Some(c) = self.lumi.calibrations.get_mut(&id) {
                        c.deadline = now + CALIBRATION_RUN;
                    }
                    Some((Stage::Run(run, true), now + CALIBRATION_POLL))
                }
                Stage::Run(run, true) => Some((Stage::Mark(run), now + CALIBRATION_SETTLE)),
                Stage::Run(run, false) => Some((Stage::Run(run, false), now + CALIBRATION_POLL)),
                Stage::Mark(run) => {
                    let end = if run == 1 { "start" } else { "end" };
                    self.lumi.writes.insert(
                        (id, "vendor.set"),
                        (vendor, json!({"limits_calibration": end})),
                    );
                    (run == 1).then_some((Stage::Pause(2), now + CALIBRATION_PAUSE))
                }
            };
            match next {
                Some((stage, at)) => {
                    if let Some(c) = self.lumi.calibrations.get_mut(&id) {
                        c.stage = stage;
                        c.at = at;
                    }
                }
                None => {
                    if stage == Stage::Mark(2) {
                        tracing::info!(resource=%id, "automatic curtain calibration finished");
                    } else {
                        tracing::warn!(resource=%id, ?stage, "automatic curtain calibration stopped");
                    }
                    self.lumi.calibrations.remove(&id);
                }
            }
        }
    }

    /// The vendor and cover components of a calibrating curtain.
    fn calibration_components(&self, id: Uuid) -> Option<(Uuid, Uuid)> {
        let (vendor, _) = self.lumi_vendor(id)?;
        let cover = self
            .inventory
            .resources
            .get(&id)?
            .components
            .iter()
            .find(|c| c.capabilities.iter().any(|v| v["id"] == "zeesm.cover"))?
            .id;
        Some((vendor, cover))
    }

    pub(super) fn lumi_deadline(&self) -> Option<Clock> {
        let calibrations = self.lumi.calibrations.values().map(|c| c.at);
        let clears = self.lumi.clears.values().map(|(at, _)| *at);
        let presses = self.lumi.presses.values().map(|p| {
            if p.held {
                p.at + HOLD_EXPIRES
            } else {
                p.at + HOLD_AFTER
            }
        });
        clears.chain(presses).chain(calibrations).min()
    }

    /// Clear states whose timeout passed, and turn long WXKG01LM presses into holds.
    pub(super) fn lumi_tick(&mut self) {
        let now = Clock::now();
        self.lumi_calibration_tick(now);
        let due: Vec<_> = self
            .lumi
            .clears
            .iter()
            .filter(|(_, (at, _))| *at <= now)
            .map(|(key, (_, source))| (key.clone(), *source))
            .collect();
        for ((id, component, property), source) in due {
            self.lumi.clears.remove(&(id, component.clone(), property));
            self.observe_from(id, &component, property, json!(false), true, source);
        }
        self.lumi
            .presses
            .retain(|_, p| !p.held || p.at + HOLD_EXPIRES > now);
        let held: Vec<_> = self
            .lumi
            .presses
            .iter_mut()
            .filter(|(_, p)| !p.held && p.at + HOLD_AFTER <= now)
            .map(|(key, p)| {
                p.held = true;
                *key
            })
            .collect();
        for (id, endpoint) in held {
            self.emit_lumi_button(id, endpoint, "hold");
        }
    }

    fn emit_lumi_button(&mut self, id: Uuid, endpoint: u8, action: &str) {
        let Some(component) = self.inventory.resources.get(&id).and_then(|r| {
            r.components
                .iter()
                .find(|c| {
                    c.endpoint == endpoint
                        && c.capabilities.iter().any(|v| v["id"] == "zeesm.button")
                })
                .map(|c| c.id)
        }) else {
            return;
        };
        self.emit_owned(
            "event",
            Target {
                kind: "component".into(),
                id: component.to_string(),
            },
            json!({"resource_id":id,"capability":"zeesm.button","event":"action",
                "parameters":{"action":action},"source":"zeesm.press_timing","endpoint":endpoint,
                "cluster":crate::vendor_lumi::ON_OFF}),
            Some(id),
        );
    }

    /// The press an On/Off button report means. Older wall-switch rockers: a release after a
    /// hold stays a release, a release without one is a single press. WXKG01LM: the press
    /// itself raises nothing (a held press becomes a hold after a second, in `lumi_tick`), and
    /// its release is a release after that hold or else a single press. `None` raises nothing.
    pub(super) fn lumi_press(&mut self, id: Uuid, endpoint: u8, action: &str) -> Option<String> {
        let timed = self
            .lumi_vendor(id)
            .is_some_and(|(_, v)| v.has(crate::vendor_lumi_reports::PRESS_TIMING));
        if timed {
            return match action {
                "hold" => {
                    if self.lumi.presses.len() < HOLDS {
                        self.lumi.presses.insert(
                            (id, endpoint),
                            Press {
                                at: Clock::now(),
                                held: false,
                            },
                        );
                    }
                    None
                }
                "release" => Some(
                    match self.lumi.presses.remove(&(id, endpoint)) {
                        Some(Press { held: true, .. }) => "release",
                        _ => "single",
                    }
                    .into(),
                ),
                _ => Some(action.into()),
            };
        }
        Some(match action {
            "hold" => {
                if self.lumi.holds.len() < HOLDS {
                    self.lumi.holds.insert((id, endpoint));
                }
                action.into()
            }
            "release" if !self.lumi.holds.remove(&(id, endpoint)) => "single".into(),
            _ => action.into(),
        })
    }
}
