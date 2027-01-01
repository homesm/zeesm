//! Which firmware the radios a coordinator search found run: the reading that the coordinator
//! form shows under **Found coordinators** and the HomeSM module's radio search shows in its
//! list. Both call [`read`] and [`identify`]; nothing here is saved or configured.
//!
//! Each found coordinator gives one radio to read per radio of its connection preset, or one
//! (`probes`). A network radio is identified once, the most likely driver first: the firmware
//! the adapter reports, then its preset's driver, then the announced one. A serial radio is
//! swept step by step (`steps`): its expected protocol at its preset's speed, then at every
//! speed and flow control, then the protocols its chip may also run, or for a device of unknown
//! kind every protocol, the most common first, and last its text console; the first answer ends
//! the sweep. A USB device of unknown kind is read only when asked to, since a device that is no
//! coordinator, such as a development board, receives the requests too. Radios of known kinds
//! are read first, at most [`AT_ONCE`] at a time; the radio check's own limits ([`Service`])
//! decide how many identifications run together.
//!
//! An identification refuses a radio that a configured network uses, and does not open a serial
//! port that another program is seen holding ([`crate::serial_ports::holders`]).
//!
//! The caller chooses how thoroughly a serial radio is asked ([`Sweep`]): the coordinator form
//! sweeps every speed and flow control (`Full`); a quick reading (`Quick`) asks only the
//! expected protocol at its expected speed, with at most two flow controls, within
//! [`QUICK_LIMIT`] per radio, so a search of radios that do not answer ends within about half a
//! minute. A reading stops at once, releasing the ports it holds, when its [`Stop`] is set.

use crate::config::{ClientTls, RadioConfig, Serial, XBee};
use crate::coordinator_discovery::{self, Firmware, Found, FoundRadio};
use crate::model::{ApiError, ApiResult};
use crate::network_configuration::compiled;
use crate::radio_check::{Ask, Finding, Identification, Service, Target};
use serde::{Deserialize, Serialize};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::sync::{mpsc, watch};

/// The speeds each protocol is asked at, in this order: coordinator firmware runs at 115,200
/// baud or faster, and the fastest is the least common.
pub const SPEEDS: [u32; 4] = [115_200, 230_400, 460_800, 921_600];
/// Protocols whose USB boards usually wire RTS to the chip's reset (TI sticks, ESP32 auto-reset
/// circuits): hardware flow control holds the chip in reset, and the step after catches it
/// booting. Every speed is asked without it first, then with it.
const RESET_ON_RTS: [&str; 3] = ["znp", "espzb", "deconz"];
/// Protocols in the order a radio of unknown kind is asked: the most common coordinator
/// firmware first.
const UNKNOWN: [&str; 6] = ["znp", "ezsp", "zhs", "espzb", "deconz", "xbee"];
/// Radios read at once.
pub const AT_ONCE: usize = 4;
/// The longest a quick reading of one radio takes, its connection included; radios are read
/// [`AT_ONCE`] at a time.
pub const QUICK_LIMIT: Duration = Duration::from_secs(30);
/// Protocols a quick reading of a radio of unknown kind asks, the most common first.
const QUICK_UNKNOWN: usize = 2;

/// How thoroughly a serial radio is asked.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Sweep {
    /// Every speed and flow control of its protocols, then its text console ([`steps`]).
    #[default]
    Full,
    /// Its expected protocol at its expected speed with at most two flow controls
    /// ([`quick_steps`]), within [`QUICK_LIMIT`].
    Quick,
}

/// A reading's stop: set, it ends every identification at once and asks nothing more.
#[derive(Clone, Debug)]
pub struct Stop(watch::Receiver<bool>);
impl Stop {
    /// A stop and the switch that sets it.
    pub fn new() -> (watch::Sender<bool>, Self) {
        let (set, stop) = watch::channel(false);
        (set, Self(stop))
    }
    pub fn stopped(&self) -> bool {
        *self.0.borrow()
    }
    /// Waits until the stop is set; a switch that is gone never sets it.
    async fn wait(&self) {
        let mut stop = self.0.clone();
        if stop.wait_for(|stopped| *stopped).await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}
/// Found coordinators one reading takes.
pub const COORDINATORS: usize = 64;
/// The port network coordinators serve their radio on unless their preset says otherwise.
const NETWORK_PORT: u16 = 6638;

/// Flow controls each protocol is asked with, the most common first. Software flow control
/// takes XON and XOFF out of the byte stream, so only protocols whose frames escape those bytes
/// use it: EZSP, Spinel and XBee in API mode 2 (which the XBee questions use).
fn flows(protocol: &str) -> &'static [&'static str] {
    match protocol {
        "znp" | "deconz" | "espzb" => &["none", "hardware"],
        "ezsp" => &["software", "hardware", "none"],
        "zhs" => &["hardware", "none", "software"],
        "xbee" => &["none", "hardware", "software"],
        _ => &[],
    }
}
/// Other protocols the same chips run: a TI CC chip runs Z-Stack or an OpenThread RCP, an EFR32
/// EZSP or an OpenThread RCP, an ESP32 ESPZB or an OpenThread RCP.
fn related(protocol: &str) -> &'static [&'static str] {
    match protocol {
        "znp" | "ezsp" | "espzb" => &["zhs"],
        "zhs" => &["ezsp"],
        _ => &[],
    }
}
/// A driver's protocol: `ember` and `ezsp` both speak EZSP.
fn protocol(backend: &str) -> Option<&'static str> {
    let family = if backend == "ember" { "ezsp" } else { backend };
    UNKNOWN.into_iter().find(|p| *p == family)
}
/// The driver that asks a protocol in this build; EZSP is asked as `ember` where it is built.
fn driver(protocol: &'static str) -> Option<&'static str> {
    if protocol == "ezsp" {
        ["ember", "ezsp"].into_iter().find(|d| compiled(d))
    } else {
        compiled(protocol).then_some(protocol)
    }
}

/// One question to a serial radio: a protocol at a speed and flow control, or its text console.
#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
pub struct Step {
    pub ask: Ask,
    /// The driver asked; empty for the console.
    pub backend: &'static str,
    pub baud: u32,
    /// `none`, `software` or `hardware`.
    pub flow: &'static str,
}
impl Step {
    /// The serial settings the step asks with, as a radio's settings hold them.
    pub fn serial(&self) -> Serial {
        Serial {
            baud: self.baud,
            flow_control: self.flow.into(),
        }
    }
}

/// Every question for a serial radio, in order: the `expected` protocol at its expected speed,
/// that protocol at every other speed and flow control, then the protocols its chip may also
/// run (or, with no protocol expected, every protocol), then its text console. Within a
/// protocol, each speed is asked with every flow control before the next, except where RTS
/// resets the chip. Only the drivers this build has are asked.
pub fn steps(expected: &str, first_baud: Option<u32>) -> Vec<Step> {
    let protocols: Vec<&'static str> = match protocol(expected) {
        _ if expected.is_empty() => UNKNOWN.to_vec(),
        Some(first) => std::iter::once(first)
            .chain(related(first).iter().copied())
            .collect(),
        None => vec![],
    };
    let mut steps = vec![];
    for protocol in protocols {
        let Some(backend) = driver(protocol) else {
            continue;
        };
        let flows = flows(protocol);
        let mut pairs: Vec<(u32, &'static str)> = if RESET_ON_RTS.contains(&protocol) {
            flows
                .iter()
                .flat_map(|flow| SPEEDS.map(|baud| (baud, *flow)))
                .collect()
        } else {
            SPEEDS
                .iter()
                .flat_map(|baud| flows.iter().map(|flow| (*baud, *flow)))
                .collect()
        };
        // The expected protocol's expected settings first, such as a model's speed.
        if Some(protocol) == self::protocol(expected)
            && let Some(baud) = first_baud
            && let Some(at) = pairs
                .iter()
                .position(|(b, f)| *b == baud && Some(f) == flows.first())
        {
            let first = pairs.remove(at);
            pairs.insert(0, first);
        }
        steps.extend(pairs.into_iter().map(|(baud, flow)| Step {
            ask: Ask::Driver,
            backend,
            baud,
            flow,
        }));
    }
    steps.push(Step {
        ask: Ask::Console,
        backend: "",
        baud: 115_200,
        flow: "none",
    });
    steps
}

/// The questions of a quick reading: the `expected` protocol at its expected speed (115,200
/// baud unless the model says another) with at most its two most common flow controls; for a
/// radio of unknown kind, each of the two most common protocols at 115,200 baud with its most
/// common flow control. No console.
pub fn quick_steps(expected: &str, first_baud: Option<u32>) -> Vec<Step> {
    let baud = first_baud.unwrap_or(SPEEDS[0]);
    let asks: Vec<(&'static str, &'static [&'static str])> = match protocol(expected) {
        _ if expected.is_empty() => UNKNOWN
            .iter()
            .filter(|p| driver(p).is_some())
            .take(QUICK_UNKNOWN)
            .map(|p| (*p, &flows(p)[..1]))
            .collect(),
        Some(protocol) => {
            let flows = flows(protocol);
            vec![(protocol, &flows[..flows.len().min(2)])]
        }
        None => vec![],
    };
    asks.into_iter()
        .filter_map(|(protocol, flows)| Some((driver(protocol)?, flows)))
        .flat_map(|(backend, flows)| {
            flows.iter().map(move |flow| Step {
                ask: Ask::Driver,
                backend,
                baud,
                flow,
            })
        })
        .collect()
}

/// What a serial radio is asked with `sweep`.
fn sweep_steps(sweep: Sweep, expected: &str, first_baud: Option<u32>) -> Vec<Step> {
    match sweep {
        Sweep::Full => steps(expected, first_baud),
        Sweep::Quick => quick_steps(expected, first_baud),
    }
}

/// How long a sweep of `steps` takes at most when nothing answers: each step's own limit, the
/// time to open the port aside.
pub fn longest(steps: &[Step]) -> Duration {
    steps
        .iter()
        .map(|s| crate::radio_check::step_limit(s.ask, s.backend))
        .sum()
}

/// One radio of a found coordinator to read.
#[derive(Clone, Debug, PartialEq)]
pub struct Probe {
    /// The radio's name: its preset's, or the coordinator's, or its port.
    pub label: String,
    pub transport: String,
    /// The driver asked first of a network radio; empty asks each driver in turn.
    pub backend: &'static str,
    /// A serial radio's sweep.
    pub steps: Option<Vec<Step>>,
    /// The longest its reading may take: a quick reading's [`QUICK_LIMIT`].
    pub limit: Option<Duration>,
    /// A USB device of unknown kind, asked for every protocol.
    pub unknown: bool,
    /// What the adapter reports for this radio, where it reports something.
    pub reported: Option<FoundRadio>,
}

/// The driver asked first: ZigbeeHostStack for a radio its adapter reports as an OpenThread RCP,
/// otherwise the suggested driver where this build has it.
fn first(backend: Option<&'static str>, report: Option<&FoundRadio>) -> &'static str {
    if report.is_some_and(|r| r.firmware == Some(Firmware::ThreadRcp)) && compiled("zhs") {
        return "zhs";
    }
    backend
        .filter(|b| *b != "emulator" && compiled(b))
        .unwrap_or("")
}

/// The radios of a found coordinator to read: each radio of its preset at its port, or the one
/// it announced; a serial radio with its `sweep`. A USB device of unknown kind gives none unless
/// `unknown` asks for those too.
pub fn probes(found: &Found, unknown: bool, sweep: Sweep) -> Vec<Probe> {
    let limit = (sweep == Sweep::Quick).then_some(QUICK_LIMIT);
    let preset = found.preset.and_then(coordinator_discovery::model);
    if found.connection == "network" {
        let Some(host) = &found.host else {
            return vec![];
        };
        if let Some(model) = preset {
            let reported = coordinator_discovery::reports(found, &model.radios);
            return model
                .radios
                .iter()
                .zip(reported)
                .map(|(radio, report)| Probe {
                    label: radio.name.clone(),
                    transport: format!("tcp:{host}:{}", radio.port.unwrap_or(NETWORK_PORT)),
                    backend: first(
                        report
                            .and_then(|r| r.backend)
                            .or(Some(radio.backend.as_str())),
                        report,
                    ),
                    steps: None,
                    limit,
                    unknown: false,
                    reported: report.cloned(),
                })
                .collect();
        }
        let report = match found.radios.as_slice() {
            [radio] => Some(radio),
            _ => None,
        };
        return vec![Probe {
            label: found.name.clone(),
            transport: format!("tcp:{host}:{}", found.port.unwrap_or(NETWORK_PORT)),
            backend: first(found.backend, report),
            steps: None,
            limit,
            unknown: false,
            reported: report.cloned(),
        }];
    }
    let Some(path) = &found.path else {
        return vec![];
    };
    let radio = preset.and_then(|m| m.radios.first());
    let backend = radio.map(|r| r.backend.as_str()).or(found.backend);
    if backend.is_none() && !unknown {
        return vec![];
    }
    let label = radio
        .map(|r| r.name.clone())
        .filter(|n| !n.is_empty())
        .or_else(|| Some(found.name.clone()).filter(|n| !n.is_empty()))
        .unwrap_or_else(|| path.clone());
    vec![Probe {
        label,
        transport: format!("serial:{path}"),
        backend: "",
        steps: Some(sweep_steps(
            sweep,
            first(backend, None),
            radio.and_then(|r| r.baud),
        )),
        limit,
        unknown: backend.is_none(),
        reported: None,
    }]
}

/// The settings of a radio that is not configured yet, as the coordinator form or a sweep's
/// step holds them.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    /// The driver asked first; empty asks each driver of this build in turn.
    #[serde(default)]
    pub backend: String,
    pub transport: String,
    #[serde(default)]
    pub serial: Option<Serial>,
    #[serde(default)]
    pub tls: Option<ClientTls>,
    #[serde(default)]
    pub xbee: Option<XBee>,
    /// What is asked: every driver from `backend` on, `backend` alone, or the text console.
    #[serde(default)]
    pub ask: Ask,
}

/// Reads once which firmware a radio that is not configured runs, with the radio check's
/// read-only probes. A driver this build lacks, invalid settings and a radio a `configured`
/// transport uses are refused; a serial port another program is seen holding is not opened.
pub async fn identify(
    service: &Service,
    request: Request,
    configured: &[String],
) -> ApiResult<Identification> {
    if !request.backend.is_empty() && (request.backend == "emulator" || !compiled(&request.backend))
    {
        return Err(ApiError::invalid(
            "Choose a radio driver of this build, or none.",
        ));
    }
    if request.ask == Ask::Driver && request.backend.is_empty() {
        return Err(ApiError::invalid("Choose the radio driver to ask."));
    }
    let radio = RadioConfig {
        id: uuid::Uuid::nil(),
        name: String::new(),
        backend: request.backend,
        transport: request.transport,
        serial: request.serial,
        tls: request.tls,
        xbee: request.xbee,
    };
    let config = Target::new(&radio, None).config;
    crate::transport::validate(&config).map_err(|error| ApiError::invalid(format!("{error:#}")))?;
    // A configured radio has its own check, and its network may hold the connection.
    if coordinator_discovery::configured(&radio.transport, configured) {
        return Err(ApiError::new(
            409,
            "radio_configured",
            "A configured radio uses this connection. Check it from its coordinator.",
        ));
    }
    if let Some(port) = radio.transport.strip_prefix("serial:")
        && let Some(program) = holder(port).await
    {
        return Ok(Identification::held(&program));
    }
    service.identify(config, request.ask).await
}

/// The program another than this one seen holding a serial port. Where nobody can tell, the
/// port is opened as before: zeesm's lease and the exclusive open still refuse a port that
/// zeesm or a program that locks its port holds.
async fn holder(port: &str) -> Option<String> {
    use crate::serial_ports::{Holder, System, holders};
    let ports = vec![port.to_owned()];
    let found = tokio::task::spawn_blocking(move || holders(&System::here(), &ports))
        .await
        .ok()?;
    match found.into_iter().next().flatten() {
        Some(Holder::Program(name)) => Some(name),
        Some(Holder::Itself | Holder::Unknown(_)) | None => None,
    }
}

/// One radio's reading.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Reading {
    pub label: String,
    pub transport: String,
    #[serde(flatten)]
    pub state: State,
}

/// Where a radio's reading stands.
#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum State {
    /// Being read; for a serial radio the step asked now, its number from 1, and the sweep's
    /// number of steps.
    Checking {
        #[serde(skip_serializing_if = "Option::is_none")]
        step: Option<Step>,
        #[serde(skip_serializing_if = "Option::is_none")]
        number: Option<usize>,
        #[serde(skip_serializing_if = "Option::is_none")]
        steps: Option<usize>,
    },
    /// The reading was refused, such as while checks of configured radios hold the radios.
    Failed { message: String },
    /// The reading was stopped before the radio answered.
    Stopped,
    /// Read: what answered, with the serial settings and the driver it answered to; after a
    /// sweep that nothing answered, the steps asked.
    Read {
        #[serde(flatten)]
        identification: Box<Identification>,
        serial: Option<Serial>,
        asked: Option<&'static str>,
        swept: Option<Vec<Step>>,
        unknown: bool,
    },
}

impl Reading {
    /// The identification, once read.
    pub fn identification(&self) -> Option<&Identification> {
        match &self.state {
            State::Read { identification, .. } => Some(identification),
            _ => None,
        }
    }
}

/// The readings of one found coordinator.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Update {
    /// The coordinator, by [`Found::key`].
    pub key: String,
    /// A USB device of unknown kind, read only when asked to.
    pub unknown_kind: bool,
    /// One per radio; none for a device of unknown kind that is not read.
    pub readings: Vec<Reading>,
}

/// A found coordinator's radios to read.
#[derive(Clone, Debug, PartialEq)]
pub struct Coordinator {
    /// The coordinator, by [`Found::key`].
    pub key: String,
    pub unknown_kind: bool,
    pub probes: Vec<Probe>,
}

/// What a reading of `found` asks, devices of unknown kind too where `unknown` asks for them:
/// each coordinator's radios with `sweep`, known kinds first and devices of unknown kind last.
pub fn plan(found: &[Found], unknown: bool, sweep: Sweep) -> Vec<Coordinator> {
    let mut order: Vec<&Found> = found.iter().take(COORDINATORS).collect();
    order.sort_by_key(|f| f.unknown_kind);
    order
        .into_iter()
        .map(|found| Coordinator {
            key: found.key(),
            unknown_kind: found.unknown_kind,
            probes: probes(found, unknown, sweep),
        })
        .collect()
}

struct Job {
    coordinator: usize,
    radio: usize,
    probe: Probe,
}

/// Reads the radios a [`plan`] names and answers each coordinator's readings. Each change is
/// sent on `updates` as the coordinator's readings, first all of them being read; a receiver
/// that is gone stops nothing, and dropping the reading stops it. `stop` ends it at once: the
/// identifications running end, releasing their ports, and the radios not read yet are
/// `stopped`. A probe with a limit ends when it is up, as a radio that did not answer.
pub async fn read(
    service: &Service,
    plan: Vec<Coordinator>,
    configured: &[String],
    updates: Option<&mpsc::Sender<Update>>,
    stop: Option<&Stop>,
) -> Vec<Update> {
    let mut state = vec![];
    let mut jobs = vec![];
    for Coordinator {
        key,
        unknown_kind,
        probes,
    } in plan
    {
        let coordinator = state.len();
        state.push(Update {
            key,
            unknown_kind,
            readings: probes
                .iter()
                .map(|p| Reading {
                    label: p.label.clone(),
                    transport: p.transport.clone(),
                    state: State::Checking {
                        step: None,
                        number: None,
                        steps: None,
                    },
                })
                .collect(),
        });
        jobs.extend(probes.into_iter().enumerate().map(|(radio, probe)| Job {
            coordinator,
            radio,
            probe,
        }));
    }
    if let Some(updates) = updates {
        for update in &state {
            let _ = updates.send(update.clone()).await;
        }
    }
    let state = Mutex::new(state);
    let next = AtomicUsize::new(0);
    let set = |job: &Job, value: State| {
        let mut state = state.lock().unwrap_or_else(|e| e.into_inner());
        let update = &mut state[job.coordinator];
        update.readings[job.radio].state = value;
        update.clone()
    };
    let stopped = || stop.is_some_and(Stop::stopped);
    // An identification, ended by the stop or the probe's time: `None` when stopped.
    let ask = |request: Request, deadline: Option<tokio::time::Instant>| async move {
        let asked = async {
            match deadline {
                Some(deadline) => {
                    match tokio::time::timeout_at(deadline, identify(service, request, configured))
                        .await
                    {
                        Ok(answer) => answer,
                        Err(_) => Ok(Identification::silent()),
                    }
                }
                None => identify(service, request, configured).await,
            }
        };
        match stop {
            Some(stop) => tokio::select! {
                answer = asked => Some(answer),
                () = stop.wait() => None,
            },
            None => Some(asked.await),
        }
    };
    let worker = || async {
        while let Some(job) = jobs.get(next.fetch_add(1, Ordering::Relaxed)) {
            let send = |update: Update| async move {
                if let Some(updates) = updates {
                    let _ = updates.send(update).await;
                }
            };
            if stopped() {
                send(set(job, State::Stopped)).await;
                continue;
            }
            let deadline = job.probe.limit.map(|l| tokio::time::Instant::now() + l);
            let value = match &job.probe.steps {
                Some(steps) => {
                    let mut last = None;
                    let mut answer = None;
                    for (index, step) in steps.iter().enumerate() {
                        if deadline.is_some_and(|d| tokio::time::Instant::now() >= d) {
                            last = Some(Identification::silent());
                            break;
                        }
                        send(set(
                            job,
                            State::Checking {
                                step: Some(*step),
                                number: Some(index + 1),
                                steps: Some(steps.len()),
                            },
                        ))
                        .await;
                        let request = Request {
                            backend: step.backend.into(),
                            transport: job.probe.transport.clone(),
                            serial: Some(step.serial()),
                            tls: None,
                            xbee: (step.backend == "xbee").then_some(XBee { api_mode: 2 }),
                            ask: step.ask,
                        };
                        match ask(request, deadline).await {
                            None => {
                                answer = Some(State::Stopped);
                                break;
                            }
                            Some(Err(error)) => {
                                answer = Some(State::Failed {
                                    message: error.message,
                                });
                                break;
                            }
                            // The first answer ends the sweep, with the settings it came at.
                            Some(Ok(found)) if found.finding != Finding::NoAnswer => {
                                answer = Some(State::Read {
                                    identification: Box::new(found),
                                    serial: Some(step.serial()),
                                    asked: Some(step.backend).filter(|b| !b.is_empty()),
                                    swept: None,
                                    unknown: job.probe.unknown,
                                });
                                break;
                            }
                            Some(Ok(found)) => last = Some(found),
                        }
                    }
                    match (answer, last) {
                        (Some(answer), _) => answer,
                        (None, Some(identification)) => State::Read {
                            identification: Box::new(identification),
                            serial: None,
                            asked: None,
                            swept: Some(steps.clone()),
                            unknown: job.probe.unknown,
                        },
                        (None, None) => State::Failed {
                            message: "This build has no driver to ask this radio.".into(),
                        },
                    }
                }
                None => {
                    let request = Request {
                        backend: job.probe.backend.into(),
                        transport: job.probe.transport.clone(),
                        ..Request::default()
                    };
                    match ask(request, deadline).await {
                        None => State::Stopped,
                        Some(Ok(identification)) => State::Read {
                            identification: Box::new(identification),
                            serial: None,
                            asked: Some(job.probe.backend).filter(|b| !b.is_empty()),
                            swept: None,
                            unknown: false,
                        },
                        Some(Err(error)) => State::Failed {
                            message: error.message,
                        },
                    }
                }
            };
            send(set(job, value)).await;
        }
    };
    futures_util::future::join_all((0..AT_ONCE.min(jobs.len())).map(|_| worker())).await;
    state.into_inner().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(all(
        feature = "radio-zhs",
        any(feature = "radio-znp", feature = "radio-ezsp")
    ))]
    fn asked(steps: &[Step]) -> Vec<(&'static str, u32, &'static str)> {
        steps
            .iter()
            .map(|s| match s.ask {
                Ask::Console => ("console", s.baud, s.flow),
                _ => (s.backend, s.baud, s.flow),
            })
            .collect()
    }

    /// The sweep of a TI stick: Z-Stack at every speed without flow control before any with
    /// RTS/CTS, then the OpenThread RCP the chip may run, then the console.
    #[cfg(all(feature = "radio-znp", feature = "radio-zhs"))]
    #[test]
    fn a_ti_radio_is_asked_for_z_stack_without_flow_control_first() {
        let sweep = asked(&steps("znp", Some(115_200)));
        assert_eq!(sweep.len(), 21);
        assert_eq!(
            sweep[..8],
            [
                ("znp", 115_200, "none"),
                ("znp", 230_400, "none"),
                ("znp", 460_800, "none"),
                ("znp", 921_600, "none"),
                ("znp", 115_200, "hardware"),
                ("znp", 230_400, "hardware"),
                ("znp", 460_800, "hardware"),
                ("znp", 921_600, "hardware"),
            ]
        );
        assert_eq!(
            sweep[8..11],
            [
                ("zhs", 115_200, "hardware"),
                ("zhs", 115_200, "none"),
                ("zhs", 115_200, "software"),
            ]
        );
        assert_eq!(sweep[20], ("console", 115_200, "none"));
    }

    /// A quick reading asks the expected protocol at its expected speed with its two most common
    /// flow controls, or the two most common protocols for a radio of unknown kind, and takes
    /// at most a few seconds a step.
    #[cfg(all(feature = "radio-znp", feature = "radio-ezsp"))]
    #[test]
    fn a_quick_reading_asks_the_expected_protocol_at_its_expected_speed() {
        let asked = |steps: Vec<Step>| -> Vec<(&'static str, u32, &'static str)> {
            steps.iter().map(|s| (s.backend, s.baud, s.flow)).collect()
        };
        assert_eq!(
            asked(quick_steps("znp", None)),
            [("znp", 115_200, "none"), ("znp", 115_200, "hardware")]
        );
        let ember = asked(quick_steps("ember", Some(460_800)));
        assert_eq!(ember.len(), 2);
        assert!(
            ember
                .iter()
                .all(|(b, baud, _)| ["ember", "ezsp"].contains(b) && *baud == 460_800),
            "{ember:?}"
        );
        assert_eq!(
            ember.iter().map(|s| s.2).collect::<Vec<_>>(),
            ["software", "hardware"]
        );
        let unknown = asked(quick_steps("", None));
        assert_eq!(unknown.len(), 2);
        assert_eq!(unknown[0], ("znp", 115_200, "none"));
        // No console, and far below the full sweep.
        let quick = quick_steps("ember", None);
        assert!(quick.iter().all(|s| s.ask == Ask::Driver));
        assert!(longest(&quick) <= QUICK_LIMIT);
        assert!(longest(&quick) < longest(&steps("ember", None)));
        let stick = Found {
            connection: "serial",
            path: Some("/dev/ttyUSB0".into()),
            backend: Some("znp"),
            ..Found::default()
        };
        let [probe] = probes(&stick, false, Sweep::Quick).try_into().unwrap();
        assert_eq!(probe.limit, Some(QUICK_LIMIT));
        assert_eq!(probe.steps.unwrap().len(), 2);
        let [probe] = probes(&stick, false, Sweep::Full).try_into().unwrap();
        assert_eq!(probe.limit, None);
    }

    /// An EFR32 is asked for EZSP as `ember`, each speed with every flow control, software
    /// first; a model's speed comes first.
    #[cfg(all(feature = "radio-ezsp", feature = "radio-zhs"))]
    #[test]
    fn a_silicon_labs_radio_is_asked_at_each_speed_with_every_flow_control() {
        let sweep = asked(&steps("ember", Some(460_800)));
        assert_eq!(sweep.len(), 25);
        assert_eq!(
            sweep[..4],
            [
                ("ember", 460_800, "software"),
                ("ember", 115_200, "software"),
                ("ember", 115_200, "hardware"),
                ("ember", 115_200, "none"),
            ]
        );
        assert_eq!(sweep[12], ("zhs", 115_200, "hardware"));
    }

    /// A device of unknown kind is asked for every protocol this build has, the most common
    /// first; a protocol this build lacks is not asked.
    #[test]
    fn a_device_of_unknown_kind_is_asked_for_every_protocol_of_this_build() {
        let sweep = steps("", None);
        let protocols: Vec<&str> = sweep
            .iter()
            .map(|s| s.backend)
            .filter(|b| !b.is_empty())
            .fold(vec![], |mut list, b| {
                if list.last() != Some(&b) {
                    list.push(b);
                }
                list
            });
        let built: Vec<&str> = UNKNOWN.into_iter().filter_map(driver).collect();
        assert_eq!(protocols, built);
        assert_eq!(sweep.last().unwrap().ask, Ask::Console);
        assert_eq!(steps("emulator", None).len(), 1, "only the console");
    }

    fn ultima() -> Found {
        Found {
            connection: "network",
            source: "network",
            name: "SLZB-Ultima3".into(),
            model: Some("SLZB-Ultima3".into()),
            preset: Some("smlight-slzb-ultima3"),
            chips: vec!["EFR32MG24".into(), "CC2674P10".into()],
            radios: vec![
                FoundRadio {
                    chip: "EFR32MG24".into(),
                    firmware: Some(Firmware::ThreadRcp),
                    backend: None,
                },
                FoundRadio {
                    chip: "CC2674P10".into(),
                    firmware: Some(Firmware::Coordinator),
                    backend: Some("znp"),
                },
            ],
            host: Some("192.0.2.4".into()),
            port: Some(6638),
            ..Found::default()
        }
    }

    /// Each radio of a network coordinator's preset at its port, asked first as the adapter
    /// reports it; a USB device of unknown kind only on request.
    #[cfg(all(feature = "radio-znp", feature = "radio-ezsp"))]
    #[test]
    fn each_radio_of_a_preset_is_read_at_its_port_with_the_driver_its_adapter_reports() {
        let found = probes(&ultima(), false, Sweep::Full);
        assert_eq!(
            found
                .iter()
                .map(|p| (p.label.as_str(), p.transport.as_str(), p.backend))
                .collect::<Vec<_>>(),
            [
                ("CC2674P10", "tcp:192.0.2.4:7638", "znp"),
                (
                    "EFR32MG24",
                    "tcp:192.0.2.4:6638",
                    if cfg!(feature = "radio-zhs") {
                        "zhs"
                    } else {
                        "ember"
                    }
                ),
            ]
        );
        assert!(found.iter().all(|p| p.steps.is_none()));
        let stick = Found {
            connection: "serial",
            source: "usb",
            name: "SMLIGHT SLZB-07p10".into(),
            model: Some("SMLIGHT SLZB-07p10".into()),
            preset: Some("smlight-slzb-07p10"),
            path: Some("/dev/serial/by-id/usb-SMLIGHT_SLZB-07p10-if00-port0".into()),
            ..Found::default()
        };
        let [probe] = probes(&stick, false, Sweep::Full).try_into().unwrap();
        assert_eq!(probe.label, "CC2674P10");
        assert_eq!(probe.steps.as_ref().unwrap()[0].backend, "znp");
        assert!(!probe.unknown);
        let bare = Found {
            connection: "serial",
            source: "usb",
            path: Some("/dev/ttyACM9".into()),
            unknown_kind: true,
            ..Found::default()
        };
        assert!(probes(&bare, false, Sweep::Full).is_empty());
        let [probe] = probes(&bare, true, Sweep::Full).try_into().unwrap();
        assert_eq!(probe.label, "/dev/ttyACM9");
        assert!(probe.unknown);
        assert_eq!(probe.steps.unwrap()[0].backend, "znp");
    }

    /// A reading serializes as the coordinator form shows it: its state, the identification's
    /// fields beside the label, and a step's boxes.
    #[test]
    fn readings_serialize_with_their_state_and_identification_side_by_side() {
        let checking = Reading {
            label: "CC2674P10".into(),
            transport: "serial:/dev/ttyUSB0".into(),
            state: State::Checking {
                step: Some(Step {
                    ask: Ask::Driver,
                    backend: "znp",
                    baud: 230_400,
                    flow: "none",
                }),
                number: Some(2),
                steps: Some(21),
            },
        };
        assert_eq!(
            serde_json::to_value(&checking).unwrap(),
            serde_json::json!({"label":"CC2674P10","transport":"serial:/dev/ttyUSB0","state":"checking",
                "step":{"ask":"driver","backend":"znp","baud":230400,"flow":"none"},"number":2,"steps":21})
        );
        let held = Reading {
            state: State::Read {
                identification: Box::new(Identification::held("node")),
                serial: None,
                asked: None,
                swept: None,
                unknown: false,
            },
            ..checking
        };
        let value = serde_json::to_value(&held).unwrap();
        assert_eq!(value["state"], "read");
        assert_eq!(value["finding"], "unreachable");
        assert_eq!(value["reason"], "in_use_elsewhere");
        assert_eq!(value["holder"], "node");
        assert_eq!(value["driver"], serde_json::Value::Null);
    }
}
