//! The radio search that starts the network set-up and the radio's replacement. It is zeesm's
//! own: the coordinator search ([`coordinator_discovery::search`]), with the board's own radios
//! that [`crate::serial_ports`] names, and the reading of each found radio's firmware
//! ([`radio_sweep::read`]): network coordinators and USB radios of known kinds are read at once,
//! USB devices of unknown kind only when the person asks, as zeesm's web UI does for its **Found
//! coordinators**. A serial radio is read quickly ([`radio_sweep::Sweep::Quick`]: its expected
//! protocol at its expected speed, within half a minute); one that did not answer is asked at
//! every speed and flow control only when the person asks for that radio ([`sweep`]). Every
//! reading stops at once when its [`radio_sweep::Stop`] is set. The module's networks are the
//! configured coordinators, so their radios are refused by the reading and listed apart.
//!
//! What is the module's own here: the rows of the set-up step's table, in words, with each
//! reading's verdict as a status; the settings a row fills; and the names people know the
//! networks' radios by (`radio_title`). A network coordinator with several radios carries one
//! network per radio here (zeesm configures it as one coordinator): its radio at the port a
//! network uses is that network's, and its other radios are read as new ones.

use crate::app::App;
use crate::coordinator_discovery::{self, Configured, Found, Report};
use crate::radio_check::{Finding, Identification};
use crate::radio_sweep::{self, Reading, State, Stop, Sweep, Update};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::Instant;

/// The port network coordinators serve their radio on unless they announce another.
const NETWORK_PORT: u16 = 6638;

/// Where a radio is reached.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Place {
    Serial(String),
    Network { host: String, port: u16 },
}

impl Place {
    /// Where a network's transport (`serial:<port>`, `tcp:<address>:<port>`) reaches its radio.
    pub fn of(transport: &str) -> Option<Place> {
        if let Some(port) = transport.strip_prefix("serial:") {
            return Some(Place::Serial(port.to_owned()));
        }
        let (host, port) = transport.strip_prefix("tcp:")?.rsplit_once(':')?;
        Some(Place::Network {
            host: host
                .trim_start_matches('[')
                .trim_end_matches(']')
                .to_owned(),
            port: port.parse().ok()?,
        })
    }
    /// Whether both reach the same radio: a serial port by any of its names (a
    /// `/dev/serial/by-id` link or the device itself), a coordinator by its address and port.
    pub fn same(&self, other: &Place) -> bool {
        match (self, other) {
            (Place::Serial(a), Place::Serial(b)) => {
                let real = |p: &str| std::fs::canonicalize(p).unwrap_or_else(|_| p.into());
                a == b || real(a) == real(b)
            }
            (a, b) => a == b,
        }
    }
    /// The port or address, as the person reads it.
    pub fn text(&self) -> String {
        match self {
            Place::Serial(path) => path.clone(),
            Place::Network { host, port } => format!("{host}:{port}"),
        }
    }
}

/// Whether two transports reach the same radio.
pub fn same_radio(a: &str, b: &str) -> bool {
    match (Place::of(a), Place::of(b)) {
        (Some(a), Some(b)) => a.same(&b),
        _ => a == b,
    }
}

/// A radio one of the module's networks uses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Used {
    pub transport: String,
    /// The radio's title ("SMHUB radio 1 (TI CC2652P)").
    pub radio: String,
    /// The network on it, as a person reads it after "Used by": "the Zigbee network".
    pub network: String,
    /// The network the conversation is about (its radio reached another way, or replaced):
    /// its radio is listed as its own and stays offered.
    pub own: bool,
    /// The coordinator firmware the network runs on it, by its readable name, and the Zigbee
    /// generation, from zeesm's record of the network.
    pub firmware: Option<String>,
    pub zigbee: Option<String>,
}

impl Used {
    fn place(&self) -> Option<Place> {
        Place::of(&self.transport)
    }
}

/// The network whose radio `place` is.
fn user<'a>(used: &'a [Used], place: &Place) -> Option<&'a Used> {
    used.iter()
        .find(|u| u.place().is_some_and(|p| p.same(place)))
}

/// How a row is marked in the list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    Good,
    Warning,
    Failed,
}

/// The settings a row fills: the protocol (the module's driver), speed and flow control that
/// answered, or the expected protocol at 115,200 baud. An SMHUB's own radio takes the speed
/// of zeesm's preset for its slot where nothing answered, and never flow control
/// ([`board_baud`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    pub backend: Option<&'static str>,
    pub baud: u32,
    pub flow: &'static str,
}

/// One radio the search lists.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub title: String,
    pub place: Place,
    /// What it is: the chip, or the adapter's maker and USB identity.
    pub what: Option<String>,
    pub mark: Mark,
    /// What was found, in words.
    pub found: String,
    /// The firmware's name and version, and the Zigbee generation it runs.
    pub firmware: Option<String>,
    pub zigbee: Option<String>,
    pub offered: bool,
    pub settings: Settings,
    /// The reading identified the radio: coordinator firmware this module sets a network up
    /// on answered, with its protocol and, for a serial radio, the speed and flow control it
    /// answered at. The set-up connects with [`Row::settings`] without asking for them.
    pub known: bool,
    /// A serial radio that did not answer its quick reading: its transport, for the person to
    /// have it asked at every speed and flow control ([`sweep`]).
    pub sweep: Option<String>,
    /// A radio the person left out: it is not asked when the module searches.
    pub left_out: bool,
}

impl Row {
    /// The transport of a serial radio the person may leave out of the searches: one offered
    /// that did not answer as a coordinator.
    pub fn leavable(&self) -> Option<String> {
        match &self.place {
            Place::Serial(path) if self.offered && !self.left_out && self.mark != Mark::Good => {
                Some(format!("serial:{path}"))
            }
            _ => None,
        }
    }
    /// The transport of a radio the person left out.
    pub fn transport(&self) -> String {
        match &self.place {
            Place::Serial(path) => format!("serial:{path}"),
            Place::Network { host, port } => format!("tcp:{host}:{port}"),
        }
    }
}

/// The file in the module's data folder that names the radios the person left out of the
/// searches, by transport (`{"radios": ["serial:/dev/ttyS2"]}`).
pub const LEFT_OUT_FILE: &str = "left-out-radios.json";
/// Radios that can be left out at once.
pub const LEFT_OUT_MAX: usize = 16;

/// The radios the person left out of the searches; none when the file does not exist or
/// cannot be read, which is logged.
pub fn left_out(data: &std::path::Path) -> Vec<String> {
    let path = data.join(LEFT_OUT_FILE);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return vec![],
        Err(error) => {
            tracing::warn!(%error, "the radios left out of the searches could not be read");
            return vec![];
        }
    };
    match serde_json::from_str::<serde_json::Value>(&text) {
        Ok(value) => value["radios"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|r| r.as_str().map(str::to_owned))
            .take(LEFT_OUT_MAX)
            .collect(),
        Err(error) => {
            tracing::warn!(%error, "the radios left out of the searches could not be read");
            vec![]
        }
    }
}

/// Leaves the radio at `transport` out of the searches, or asks it again (`leave` false), and
/// saves the list; gives the list now.
pub fn leave_out(
    data: &std::path::Path,
    transport: &str,
    leave: bool,
) -> Result<Vec<String>, String> {
    let mut radios = left_out(data);
    radios.retain(|r| r != transport);
    if leave {
        if radios.len() >= LEFT_OUT_MAX {
            return Err(format!("at most {LEFT_OUT_MAX} radios can be left out"));
        }
        radios.push(transport.to_owned());
    }
    let text = serde_json::json!({ "radios": radios }).to_string();
    let path = data.join(LEFT_OUT_FILE);
    let written = if path.exists() {
        crate::configuration_file::replace(&path, &text)
    } else {
        std::fs::write(&path, &text).map_err(anyhow::Error::from)
    };
    written.map_err(|e| format!("the list of radios left out could not be saved: {e:#}"))?;
    Ok(radios)
}

/// What one search found, and how long it took.
pub struct Search {
    pub report: Report,
    /// Each coordinator's readings, by [`Found::key`].
    pub readings: Vec<Update>,
    /// The radios of the module's networks, as the search was made for.
    pub used: Vec<Used>,
    pub elapsed: Duration,
    /// The serial radios asked at every speed and flow control since, by transport.
    pub swept: Vec<String>,
    /// The radios the person left out of the searches, by transport: not asked.
    pub left_out: Vec<String>,
}

impl Search {
    /// USB devices of unknown kind that were not read.
    pub fn unknown_unread(&self) -> usize {
        self.readings
            .iter()
            .filter(|u| u.unknown_kind && u.readings.is_empty())
            .count()
    }
    /// The radios read, and the steps that asked them.
    pub fn read(&self) -> usize {
        self.readings.iter().map(|u| u.readings.len()).sum()
    }
    /// The rows of the list: the networks' radios first, then each radio of each coordinator
    /// found, in the order zeesm's search lists them.
    pub fn rows(&self) -> Vec<Row> {
        let mut rows: Vec<Row> = self.used.iter().filter_map(used_row).collect();
        let left = |transport: &str| self.left_out.iter().any(|t| same_radio(t, transport));
        for (found, owner) in self.found() {
            let readings: Vec<&Reading> = self
                .readings
                .iter()
                .find(|u| u.key == found.key())
                .map_or(&[][..], |u| u.readings.as_slice())
                .iter()
                .filter(|r| !left(&r.transport))
                .collect();
            // The radios of this coordinator the person left out.
            let probes = radio_sweep::probes(found, true, Sweep::Full);
            let left_here: Vec<&radio_sweep::Probe> =
                probes.iter().filter(|p| left(&p.transport)).collect();
            if readings.is_empty()
                && left_here.is_empty()
                && let Some(row) = unread_row(found, owner, &rows)
            {
                rows.push(row);
            }
            rows.extend(
                readings
                    .iter()
                    .map(|reading| reading_row(found, reading, &self.swept)),
            );
            rows.extend(
                left_here
                    .into_iter()
                    .map(|probe| left_out_row(found, probe)),
            );
        }
        rows
    }
    /// Every coordinator found: new ones, then those the search recognised as a network's,
    /// with that network.
    fn found(&self) -> impl Iterator<Item = (&Found, Option<&Used>)> {
        let owner = |id: uuid::Uuid| {
            usize::try_from(id.as_u128())
                .ok()
                .and_then(|i| self.used.get(i))
        };
        self.report.coordinators.iter().map(|f| (f, None)).chain(
            self.report
                .added
                .iter()
                .map(move |a| (&a.found, owner(a.coordinator_id))),
        )
    }
}

/// Searches as zeesm's coordinator form does, then reads each radio found that no network
/// uses and the person did not leave out (`left_out`) quickly; with `unknown`, USB devices of
/// unknown kind too. `stop` ends the reading at once, the radios not read yet listed as
/// stopped.
pub async fn run(
    app: &App,
    used: &[Used],
    unknown: bool,
    stop: Option<&Stop>,
    left_out: Vec<String>,
) -> Search {
    let started = Instant::now();
    let report =
        coordinator_discovery::search(None, &configured(used), host_stack(app).await).await;
    let readings = read(app, &report, used, unknown, stop, &left_out).await;
    Search {
        report,
        readings,
        used: used.to_vec(),
        elapsed: started.elapsed(),
        swept: vec![],
        left_out,
    }
}

/// Asks the serial radio at `transport` of what `search` found at every speed and flow control
/// of its protocols, then its text console ([`Sweep::Full`]), and puts the reading in place of
/// its quick one. Each step is sent on `updates`; `stop` ends it at once, the radio then listed
/// as stopped and offered for this sweep again. False when the search found no such radio.
pub async fn sweep(
    checks: &crate::radio_check::Service,
    search: &mut Search,
    transport: &str,
    updates: Option<&mpsc::Sender<Update>>,
    stop: Option<&Stop>,
) -> bool {
    let mut plan = plan(&search.report, &search.used, true, Sweep::Full);
    for coordinator in &mut plan {
        coordinator.probes.retain(|p| p.transport == transport);
    }
    plan.retain(|c| !c.probes.is_empty());
    if plan.is_empty() {
        return false;
    }
    let readings = radio_sweep::read(checks, plan, &transports(&search.used), updates, stop).await;
    let stopped = readings
        .iter()
        .flat_map(|u| &u.readings)
        .any(|r| r.state == State::Stopped);
    for update in readings {
        let Some(old) = search.readings.iter_mut().find(|u| u.key == update.key) else {
            continue;
        };
        for reading in update.readings {
            match old
                .readings
                .iter_mut()
                .find(|r| r.transport == reading.transport)
            {
                Some(slot) => *slot = reading,
                None => old.readings.push(reading),
            }
        }
    }
    if !stopped && !search.swept.iter().any(|t| t == transport) {
        search.swept.push(transport.to_owned());
    }
    true
}

/// How long [`sweep`] of the radio at `transport` takes at most when nothing answers, rounded up
/// to the minute.
pub fn sweep_minutes(search: &Search, transport: &str) -> u64 {
    let steps: Vec<radio_sweep::Step> = plan(&search.report, &search.used, true, Sweep::Full)
        .into_iter()
        .flat_map(|c| c.probes)
        .filter(|p| p.transport == transport)
        .flat_map(|p| p.steps.unwrap_or_default())
        .collect();
    radio_sweep::longest(&steps).as_secs().div_ceil(60).max(1)
}

/// The coordinator at an address the person names, as zeesm looks it up, read as a search's
/// findings are; it takes the place of what the last search found of it.
pub async fn look_up(app: &App, search: &mut Search, address: &str) -> Option<String> {
    let report = coordinator_discovery::search(
        Some(address.to_owned()),
        &configured(&search.used),
        host_stack(app).await,
    )
    .await;
    let readings = read(app, &report, &search.used, false, None, &search.left_out).await;
    let first = report
        .coordinators
        .iter()
        .chain(report.added.iter().map(|a| &a.found))
        .next()
        .map(|f| f.name.clone());
    let keys: Vec<String> = readings.iter().map(|u| u.key.clone()).collect();
    search.readings.retain(|u| !keys.contains(&u.key));
    search.readings.splice(0..0, readings);
    search
        .report
        .coordinators
        .retain(|f| !keys.contains(&f.key()));
    search
        .report
        .added
        .retain(|a| !keys.contains(&a.found.key()));
    search.report.coordinators.splice(0..0, report.coordinators);
    search.report.added.splice(0..0, report.added);
    first
}

/// Reads the USB devices of unknown kind the search found, as zeesm's "Also read the firmware
/// of USB devices of unknown kind" does, quickly; `stop` ends it at once.
pub async fn read_unknown(app: &App, search: &mut Search, stop: Option<&Stop>) {
    let unread: Vec<Found> = search
        .report
        .coordinators
        .iter()
        .filter(|f| {
            f.unknown_kind
                && search
                    .readings
                    .iter()
                    .any(|u| u.key == f.key() && u.readings.is_empty())
        })
        .cloned()
        .collect();
    let mut plan = radio_sweep::plan(&unread, true, Sweep::Quick);
    leave_out_of(&mut plan, &search.left_out);
    let readings =
        radio_sweep::read(&checks(app), plan, &transports(&search.used), None, stop).await;
    for update in readings {
        if let Some(old) = search.readings.iter_mut().find(|u| u.key == update.key) {
            *old = update;
        }
    }
}

/// Reads the radios of what a search found quickly, leaving out those the networks use
/// ([`plan`]).
async fn read(
    app: &App,
    report: &Report,
    used: &[Used],
    unknown: bool,
    stop: Option<&Stop>,
    left_out: &[String],
) -> Vec<Update> {
    let mut plan = plan(report, used, unknown, Sweep::Quick);
    leave_out_of(&mut plan, left_out);
    radio_sweep::read(&checks(app), plan, &transports(used), None, stop).await
}

/// Takes the radios the person left out out of a reading's plan.
fn leave_out_of(plan: &mut [radio_sweep::Coordinator], left_out: &[String]) {
    for coordinator in plan {
        coordinator
            .probes
            .retain(|p| !left_out.iter().any(|t| same_radio(t, &p.transport)));
    }
}

/// What zeesm's reading asks of what a search found ([`radio_sweep::plan`]) with `sweep`, less
/// the radios the networks use: a single-radio coordinator found again is its network's,
/// wherever it was found; of one with several radios, the radio at the port a network uses.
pub fn plan(
    report: &Report,
    used: &[Used],
    unknown: bool,
    sweep: Sweep,
) -> Vec<radio_sweep::Coordinator> {
    let mut found: Vec<Found> = report.coordinators.clone();
    found.extend(report.added.iter().map(|a| a.found.clone()));
    let added: Vec<String> = report.added.iter().map(|a| a.found.key()).collect();
    let mut plan = radio_sweep::plan(&found, unknown, sweep);
    for coordinator in &mut plan {
        let again = added.contains(&coordinator.key);
        if again && coordinator.probes.len() == 1 {
            coordinator.probes.clear();
        }
        coordinator.probes.retain(|probe| {
            let Some(place) = Place::of(&probe.transport) else {
                return true;
            };
            let at_used_port = || {
                used.iter().any(|u| match (u.place(), &place) {
                    (Some(Place::Network { port, .. }), Place::Network { port: at, .. }) => {
                        port == *at
                    }
                    _ => false,
                })
            };
            user(used, &place).is_none() && !(again && at_used_port())
        });
    }
    plan
}

/// The radio check's service of the application: identifications take turns with its checks.
fn checks(app: &App) -> std::sync::Arc<crate::radio_check::Service> {
    app.radio_checks.clone()
}

/// Whether ZigbeeHostStack is on, so a Thread RCP radio is suggested its driver, as zeesm's
/// search answers its coordinator form.
async fn host_stack(app: &App) -> bool {
    cfg!(feature = "radio-zhs")
        && app
            .configuration()
            .await
            .is_ok_and(|config| config.host_stack.enabled)
}

/// The networks' radios as the coordinator search compares them, each by its index in `used`.
fn configured(used: &[Used]) -> Vec<Configured> {
    used.iter()
        .enumerate()
        .map(|(index, u)| Configured {
            id: uuid::Uuid::from_u128(index as u128),
            name: u.network.clone(),
            transports: vec![u.transport.clone()],
            mac: None,
            usb: None,
        })
        .collect()
}
/// The transports of the networks' radios, which a reading refuses.
pub fn transports(used: &[Used]) -> Vec<String> {
    used.iter().map(|u| u.transport.clone()).collect()
}

/// A network's radio: "Used by …" and not offered, or the radio of the network the
/// conversation is about, offered.
fn used_row(used: &Used) -> Option<Row> {
    Some(Row {
        title: used.radio.clone(),
        place: used.place()?,
        what: None,
        mark: if used.own { Mark::Good } else { Mark::Warning },
        found: if used.own {
            "The radio this Zigbee network uses".into()
        } else {
            format!("Used by {}: not offered", used.network)
        },
        firmware: used.firmware.clone(),
        zigbee: used.zigbee.clone(),
        known: false,
        offered: used.own,
        settings: Settings {
            backend: None,
            baud: 115_200,
            flow: "none",
        },
        sweep: None,
        left_out: false,
    })
}

/// A found coordinator none of whose radios was read: a USB device of unknown kind, or the
/// radio of a network (`owner`) found at another place, which is offered where it is the
/// network the conversation is about.
fn unread_row(found: &Found, owner: Option<&Used>, rows: &[Row]) -> Option<Row> {
    let place = match &found.path {
        Some(path) => Place::Serial(path.clone()),
        None => Place::Network {
            host: found.host.clone()?,
            port: found.port.unwrap_or(NETWORK_PORT),
        },
    };
    if rows.iter().any(|r| r.place.same(&place)) {
        return None;
    }
    let (mark, text, offered) = if found.unknown_kind {
        (
            Mark::Warning,
            "A USB device of unknown kind: its firmware is read only when you ask".to_owned(),
            true,
        )
    } else {
        match owner {
            Some(own) if own.own => (
                Mark::Good,
                "The radio this Zigbee network uses, found here".to_owned(),
                true,
            ),
            Some(other) => (
                Mark::Warning,
                format!("Used by {}: not offered", other.network),
                false,
            ),
            None => (
                Mark::Warning,
                "Not read: a radio of a Zigbee network of this module".to_owned(),
                false,
            ),
        }
    };
    Some(Row {
        title: title(found),
        place,
        what: what(found),
        mark,
        found: text,
        firmware: None,
        zigbee: None,
        known: false,
        offered,
        settings: Settings {
            backend: module_backend(found.backend),
            baud: board_baud(found).unwrap_or(115_200),
            flow: "none",
        },
        sweep: None,
        left_out: false,
    })
}

/// A radio the person left out of the searches: listed, not asked, not offered.
fn left_out_row(found: &Found, probe: &radio_sweep::Probe) -> Row {
    let several = found
        .preset
        .and_then(coordinator_discovery::model)
        .is_some_and(|m| m.radios.len() > 1);
    let title = if several {
        format!("{}, {}", title(found), probe.label)
    } else {
        title(found)
    };
    Row {
        title,
        place: Place::of(&probe.transport)
            .unwrap_or_else(|| Place::Serial(probe.transport.clone())),
        what: if several {
            Some(probe.label.clone())
        } else {
            what(found)
        },
        mark: Mark::Warning,
        found: "Left out: it is not asked when HomeSM searches".into(),
        firmware: None,
        zigbee: None,
        known: false,
        offered: false,
        settings: Settings {
            backend: module_backend(found.backend),
            baud: board_baud(found).unwrap_or(115_200),
            flow: "none",
        },
        sweep: None,
        left_out: true,
    }
}

/// One radio's reading; `swept` are the serial radios already asked at every speed.
fn reading_row(found: &Found, reading: &Reading, swept: &[String]) -> Row {
    let several = found
        .preset
        .and_then(coordinator_discovery::model)
        .is_some_and(|m| m.radios.len() > 1);
    let title = if several {
        format!("{}, {}", title(found), reading.label)
    } else {
        title(found)
    };
    let place =
        Place::of(&reading.transport).unwrap_or_else(|| Place::Serial(reading.transport.clone()));
    let what = if several {
        Some(reading.label.clone())
    } else {
        what(found)
    };
    let (mark, text) = verdict(reading);
    let silent = match &reading.state {
        State::Read { identification, .. } => identification.finding == Finding::NoAnswer,
        State::Stopped => true,
        _ => false,
    };
    let sweep =
        (silent && reading.transport.starts_with("serial:") && !swept.contains(&reading.transport))
            .then(|| reading.transport.clone());
    // A board's own radio runs at its preset's speed without flow control, whichever of the
    // flow controls asked it answered first.
    let board = board_baud(found);
    let (firmware, zigbee, settings, answered) = match &reading.state {
        State::Read {
            identification,
            serial,
            asked,
            ..
        } => (
            firmware(identification),
            zigbee(identification),
            Settings {
                backend: identification
                    .driver
                    .as_deref()
                    .and_then(|d| module_backend(Some(d)))
                    .or_else(|| module_backend(*asked))
                    .or_else(|| module_backend(found.backend)),
                baud: serial.as_ref().map(|s| s.baud).or(board).unwrap_or(115_200),
                flow: serial
                    .as_ref()
                    .filter(|_| board.is_none())
                    .and_then(|s| {
                        ["none", "hardware", "software"]
                            .into_iter()
                            .find(|f| *f == s.flow_control)
                    })
                    .unwrap_or("none"),
            },
            // What answered, at the settings it answered at: a serial radio's speed and flow
            // control, a network radio's port.
            serial.is_some() || !reading.transport.starts_with("serial:"),
        ),
        _ => (
            None,
            None,
            Settings {
                backend: module_backend(found.backend),
                baud: board.unwrap_or(115_200),
                flow: "none",
            },
            false,
        ),
    };
    let known = mark == Mark::Good && answered && settings.backend.is_some();
    Row {
        title,
        place,
        what,
        mark,
        found: text,
        firmware,
        zigbee,
        known,
        offered: true,
        settings,
        sweep,
        left_out: false,
    }
}

/// A found coordinator's title: its name, or what kind of port it is on.
fn title(found: &Found) -> String {
    if !found.name.is_empty() {
        found.name.clone()
    } else if found.connection == "serial" {
        "USB serial device".into()
    } else {
        found.host.clone().unwrap_or_default()
    }
}

/// What a found coordinator is: its chips, or the adapter's maker (where its name does not
/// say it) and USB identity.
fn what(found: &Found) -> Option<String> {
    if !found.chips.is_empty() {
        return Some(found.chips.join(", "));
    }
    let maker = found
        .vendor
        .clone()
        .filter(|v| !found.name.to_lowercase().contains(&v.to_lowercase()));
    let what = maker
        .into_iter()
        .chain(found.usb_id.as_deref().map(|id| format!("USB {id}")))
        .collect::<Vec<_>>()
        .join(", ");
    Some(what).filter(|w| !w.is_empty())
}

/// The module's driver for one zeesm suggests or found: the module sets up EmberZNet networks
/// with `ezsp`, and runs none on ZigbeeHostStack.
fn module_backend(backend: Option<&str>) -> Option<&'static str> {
    match backend? {
        "znp" => Some("znp"),
        "ezsp" | "ember" => Some("ezsp"),
        "deconz" => Some("deconz"),
        "xbee" => Some("xbee"),
        "espzb" => Some("espzb"),
        _ => None,
    }
}

/// The reading's verdict, and what was found in words: good where a network of this module can
/// run on the radio with the driver that answered; a warning where firmware or a program
/// answered that no network runs on, or another program holds the radio; failed where nothing
/// answered or the radio could not be reached or read.
pub fn verdict(reading: &Reading) -> (Mark, String) {
    let (identification, serial, swept, unknown) = match &reading.state {
        State::Read {
            identification,
            serial,
            swept,
            unknown,
            ..
        } => (identification, serial, swept, *unknown),
        State::Failed { message } => return (Mark::Failed, format!("Not read: {message}")),
        State::Checking { .. } => return (Mark::Warning, "Not read yet".into()),
        State::Stopped => return (Mark::Warning, "Stopped before it answered".into()),
    };
    let speed = serial
        .as_ref()
        .map(|s| {
            let flow = match s.flow_control.as_str() {
                "hardware" => ", hardware flow control",
                "software" => ", software flow control",
                _ => "",
            };
            format!(" at {} baud{flow}", s.baud)
        })
        .unwrap_or_default();
    let firmware = firmware(identification).unwrap_or_default();
    let driver = identification.driver.as_deref();
    match identification.finding {
        Finding::ZigbeeCoordinator | Finding::OtherDriver if module_backend(driver).is_some() => (
            Mark::Good,
            format!(
                "Zigbee coordinator firmware {firmware}{speed}: {}",
                protocol_name(driver.unwrap_or_default())
            ),
        ),
        Finding::ZigbeeCoordinator | Finding::OtherDriver => (
            Mark::Warning,
            format!(
                "Zigbee coordinator firmware {firmware}{speed}, for {}, which this module does not set up",
                protocol_name(
                    driver
                        .or(identification.detected_driver.as_deref())
                        .unwrap_or_default()
                )
            ),
        ),
        Finding::ThreadRadio => (
            Mark::Warning,
            format!(
                "OpenThread RCP firmware {firmware}{speed}: this module runs no Zigbee network on it"
            ),
        ),
        Finding::UnsupportedFirmware => (
            Mark::Warning,
            format!("{firmware}{speed}: a version zeesm cannot run; update its firmware"),
        ),
        Finding::Bootloader => (
            Mark::Warning,
            format!(
                "Its bootloader answered ({}): no Zigbee firmware runs",
                identification.firmware.as_deref().unwrap_or_default()
            ),
        ),
        Finding::TextConsole => (
            Mark::Warning,
            format!(
                "It answered with text ({}), as router firmware does: no coordinator interface",
                identification.firmware.as_deref().unwrap_or_default()
            ),
        ),
        Finding::Unreachable if identification.reason.as_deref() == Some("in_use_elsewhere") => (
            Mark::Warning,
            match &identification.holder {
                Some(program) => format!("In use by another program ({program}): not opened"),
                None => "In use by another program".into(),
            },
        ),
        // A network radio's port refused the connection or never answered it; a serial port
        // could not be opened.
        Finding::Unreachable if reading.transport.starts_with("serial:") => {
            (Mark::Failed, "The port could not be opened".into())
        }
        Finding::Unreachable => (
            Mark::Failed,
            "Nothing answers at that address and port".into(),
        ),
        Finding::InUse => (Mark::Warning, "A Zigbee network is starting on it".into()),
        Finding::NoAnswer => (
            Mark::Failed,
            match swept {
                // A quick reading asks no console.
                Some(steps) if !steps.iter().any(|s| s.backend.is_empty()) => {
                    format!("Did not answer{}", asked_quickly(steps))
                }
                Some(steps) => format!(
                    "No Zigbee coordinator firmware answered in {} tries{}",
                    steps.len(),
                    tried(steps, unknown)
                ),
                None => "No Zigbee coordinator firmware answered".into(),
            },
        ),
    }
}

/// What a quick reading asked, in words: " when asked Z-Stack at 115200 baud, without and with
/// hardware flow control".
fn asked_quickly(steps: &[radio_sweep::Step]) -> String {
    let mut asked: Vec<String> = vec![];
    for step in steps {
        let flow = match step.flow {
            "hardware" => "hardware flow control",
            "software" => "software flow control",
            _ => "no flow control",
        };
        let said = format!(
            "{} at {} baud, {flow}",
            protocol_name(step.backend),
            step.baud
        );
        if !asked.contains(&said) {
            asked.push(said);
        }
    }
    if asked.is_empty() {
        return String::new();
    }
    format!(" when asked {}", asked.join("; "))
}

/// What a sweep asked, in words: its protocols, its lowest and highest speed, and its console.
fn tried(steps: &[radio_sweep::Step], unknown: bool) -> String {
    let asked: Vec<&radio_sweep::Step> = steps.iter().filter(|s| !s.backend.is_empty()).collect();
    let (Some(low), Some(high)) = (
        asked.iter().map(|s| s.baud).min(),
        asked.iter().map(|s| s.baud).max(),
    ) else {
        return String::new();
    };
    let mut protocols: Vec<&str> = vec![];
    for step in &asked {
        let name = protocol_name(step.backend);
        if !protocols.contains(&name) {
            protocols.push(name);
        }
    }
    let kind = if unknown {
        "; it may be another kind of device"
    } else {
        ""
    };
    format!(
        " ({} at {low} to {high} baud, each with every flow control it can use, then its text console){kind}",
        protocols.join(", ")
    )
}

/// The firmware's readable name and version, or its raw identity.
fn firmware(identification: &Identification) -> Option<String> {
    match identification.finding {
        Finding::ZigbeeCoordinator
        | Finding::OtherDriver
        | Finding::ThreadRadio
        | Finding::UnsupportedFirmware => identification
            .firmware_version
            .clone()
            .or_else(|| identification.firmware.clone()),
        _ => None,
    }
}

/// The Zigbee generation a network on the firmware runs as, in the words of zeesm's UI.
fn zigbee(identification: &Identification) -> Option<String> {
    generation(identification.zigbee_version, identification.zigbee4_keys)
}

/// "Zigbee 3.0", with "Zigbee 4.0" where the key exchange of Zigbee 4.0 runs, or "Zigbee PRO,
/// before Zigbee 3.0".
pub fn generation(version: Option<&str>, zigbee4: Option<&str>) -> Option<String> {
    match version? {
        crate::firmware_label::ZIGBEE_3_0 if zigbee4.is_some() => {
            Some("Zigbee 3.0, Zigbee 4.0".into())
        }
        crate::firmware_label::ZIGBEE_3_0 => Some("Zigbee 3.0".into()),
        crate::firmware_label::ZIGBEE_PRE_3_0 => Some("Zigbee PRO, before Zigbee 3.0".into()),
        _ => None,
    }
}

/// The speed of a board's own radio (an SMHUB's slot, [`crate::serial_ports`]): zeesm's
/// connection preset of the radio at that serial path with the slot's driver, which zeesm sets
/// up without flow control. None for any other radio.
pub fn board_baud(found: &Found) -> Option<u32> {
    if found.source != "board" {
        return None;
    }
    let path = found.path.as_deref()?;
    let backend = module_backend(found.backend)?;
    coordinator_discovery::models()
        .iter()
        .filter(|m| m.connection == "serial")
        .flat_map(|m| &m.radios)
        .find(|r| {
            r.path.as_deref() == Some(path) && module_backend(Some(&r.backend)) == Some(backend)
        })
        .and_then(|r| r.baud)
}

/// The protocol's short name.
pub fn protocol_name(backend: &str) -> &'static str {
    match backend {
        "znp" => "Z-Stack",
        "ezsp" | "ember" => "EmberZNet",
        "deconz" => "deCONZ",
        "xbee" => "XBee",
        "espzb" => "ESP Zigbee",
        "zhs" => "OpenThread",
        _ => "Zigbee",
    }
}

/// The name people know a network's radio by, from its transport: the board's slot with its
/// chip ("SMHUB radio 1 (TI CC2652P)"), a USB adapter by its identity, a serial port by its
/// path, or a network coordinator by its address.
pub fn radio_title(transport: &str, system: &crate::serial_ports::System) -> String {
    if let Some(port) = transport.strip_prefix("serial:") {
        if let Some(slot) = crate::serial_ports::board(system)
            .and_then(|b| b.slots.into_iter().find(|s| s.port == port))
        {
            return match slot.chip {
                Some(chip) => format!("{} ({chip})", slot.title),
                None => slot.title.to_owned(),
            };
        }
        // `/dev/serial/by-id/usb-ITead_Sonoff_Zigbee_3.0_USB_Dongle_Plus_<serial>-if00-port0`
        if let Some(id) = port.strip_prefix("/dev/serial/by-id/") {
            let name = id
                .strip_prefix("usb-")
                .unwrap_or(id)
                .split("-if")
                .next()
                .unwrap_or(id)
                .replace('_', " ");
            return format!("USB radio {}", name.trim());
        }
        return format!("Radio on {port}");
    }
    if let Some(address) = transport.strip_prefix("tcp:") {
        return format!("Network coordinator {address}");
    }
    "Zigbee coordinator".to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coordinator_discovery::{Added, FoundRadio, Scan};
    use crate::radio_check::Ask;
    use crate::radio_sweep::Step;

    fn identification(finding: Finding, firmware: Option<&str>) -> Identification {
        Identification {
            finding,
            driver: None,
            detected_driver: None,
            firmware: firmware.map(Into::into),
            firmware_version: firmware.and_then(crate::firmware_label::label),
            zigbee_version: firmware.and_then(crate::firmware_label::zigbee_version),
            zigbee4_keys: firmware.and_then(crate::firmware_label::zigbee4_keys),
            ieee: None,
            chip: None,
            reason: None,
            holder: None,
            checked_at: "2026-11-08T14:03:21Z".into(),
        }
    }
    fn reading(identification: Identification, serial: Option<(u32, &str)>) -> Reading {
        Reading {
            label: "CC2674P10".into(),
            transport: "serial:/dev/ttyS1".into(),
            state: State::Read {
                identification: Box::new(identification),
                serial: serial.map(|(baud, flow)| crate::config::Serial {
                    baud,
                    flow_control: flow.into(),
                }),
                asked: Some("znp"),
                swept: None,
                unknown: false,
            },
        }
    }

    #[test]
    fn each_reading_reads_as_its_verdict_with_firmware_and_generation() {
        let board = Found {
            connection: "serial",
            source: "board",
            name: "SMHUB radio 1".into(),
            vendor: Some("SMLIGHT".into()),
            chips: vec!["TI CC2652P".into()],
            backend: Some("znp"),
            path: Some("/dev/ttyS1".into()),
            ..Found::default()
        };
        let answered = reading(
            Identification {
                driver: Some("znp".into()),
                ..identification(Finding::ZigbeeCoordinator, Some("ZNP/1.1/2.7.1/20250321"))
            },
            Some((460_800, "hardware")),
        );
        let row = reading_row(&board, &answered, &[]);
        assert_eq!(row.title, "SMHUB radio 1");
        assert_eq!(row.place.text(), "/dev/ttyS1");
        assert_eq!(row.what.as_deref(), Some("TI CC2652P"));
        assert_eq!(row.mark, Mark::Good);
        assert_eq!(
            row.found,
            "Zigbee coordinator firmware Z-Stack 3.x.0 build 20250321 (2.7.1) at 460800 baud, hardware flow control: Z-Stack"
        );
        assert_eq!(
            row.firmware.as_deref(),
            Some("Z-Stack 3.x.0 build 20250321 (2.7.1)")
        );
        assert_eq!(row.zigbee.as_deref(), Some("Zigbee 3.0"));
        // An SMHUB's own radio runs without flow control, as zeesm's preset for its slot sets
        // it up, whichever flow control answered first; the speed is what answered.
        assert_eq!(
            row.settings,
            Settings {
                backend: Some("znp"),
                baud: 460_800,
                flow: "none"
            }
        );
        assert!(row.known, "{row:#?}");
        // Any other radio's settings are what answered.
        let stick = Found {
            source: "usb",
            name: "SLZB-07p10".into(),
            path: Some("/dev/ttyUSB0".into()),
            ..board.clone()
        };
        let row = reading_row(&stick, &answered, &[]);
        assert_eq!(
            row.settings,
            Settings {
                backend: Some("znp"),
                baud: 460_800,
                flow: "hardware"
            }
        );
        assert!(row.known, "{row:#?}");
        // EmberZNet found as zeesm's `ember` driver is set up with the module's `ezsp`.
        let ember = reading(
            Identification {
                driver: Some("ember".into()),
                ..identification(Finding::OtherDriver, Some("EZSP/13/7440"))
            },
            Some((115_200, "software")),
        );
        let row = reading_row(&board, &ember, &[]);
        assert_eq!(row.settings.backend, Some("ezsp"));
        assert_eq!(row.zigbee.as_deref(), Some("Zigbee 3.0"));
        // Firmware no network of this module runs on is a warning; silence and an unreachable
        // radio fail.
        let thread = reading(
            Identification {
                driver: Some("zhs".into()),
                ..identification(Finding::ThreadRadio, Some("SL-OPENTHREAD/2.4"))
            },
            None,
        );
        assert_eq!(verdict(&thread).0, Mark::Warning);
        let old = reading(
            identification(Finding::UnsupportedFirmware, Some("EZSP/12/7440")),
            Some((115_200, "software")),
        );
        let (mark, text) = verdict(&old);
        assert_eq!(mark, Mark::Warning);
        assert!(
            text.ends_with(": a version zeesm cannot run; update its firmware"),
            "{text}"
        );
        let held = reading(Identification::held("hciattach"), None);
        assert_eq!(
            verdict(&held),
            (
                Mark::Warning,
                "In use by another program (hciattach): not opened".into()
            )
        );
        let unreachable = reading(
            Identification {
                reason: Some("connection_failed".into()),
                ..identification(Finding::Unreachable, None)
            },
            None,
        );
        assert_eq!(
            verdict(&unreachable),
            (Mark::Failed, "The port could not be opened".into())
        );
        let closed = Reading {
            transport: "tcp:192.168.1.12:6638".into(),
            ..unreachable.clone()
        };
        assert_eq!(
            verdict(&closed),
            (
                Mark::Failed,
                "Nothing answers at that address and port".into()
            )
        );
        let silent = Reading {
            state: State::Read {
                identification: Box::new(identification(Finding::NoAnswer, None)),
                serial: None,
                asked: None,
                swept: Some(vec![
                    Step {
                        ask: Ask::Driver,
                        backend: "znp",
                        baud: 115_200,
                        flow: "none",
                    },
                    Step {
                        ask: Ask::Driver,
                        backend: "znp",
                        baud: 921_600,
                        flow: "hardware",
                    },
                    Step {
                        ask: Ask::Console,
                        backend: "",
                        baud: 115_200,
                        flow: "none",
                    },
                ]),
                unknown: false,
            },
            ..answered.clone()
        };
        assert_eq!(
            verdict(&silent),
            (
                Mark::Failed,
                "No Zigbee coordinator firmware answered in 3 tries (Z-Stack at 115200 to 921600 baud, each with every flow control it can use, then its text console)".into()
            )
        );
        let row = reading_row(&board, &silent, &[]);
        assert_eq!((&row.firmware, &row.zigbee), (&None, &None));
        // Nothing answered: the chip's protocol at the speed of zeesm's SMHUB preset for the
        // slot, without flow control, which the person checks in the radio's settings.
        assert_eq!(
            row.settings,
            Settings {
                backend: Some("znp"),
                baud: 115_200,
                flow: "none"
            }
        );
        assert!(!row.known, "{row:#?}");
        // A board's radio at a port no preset names takes no preset's speed.
        assert_eq!(board_baud(&board), Some(115_200));
        let elsewhere = Found {
            path: Some("/dev/ttyS4".into()),
            ..board.clone()
        };
        assert_eq!(board_baud(&elsewhere), None);
        assert_eq!(board_baud(&stick), None);
        // The EmberZNet radio of an SMHUB's second slot.
        let second = Found {
            backend: Some("ember"),
            path: Some("/dev/ttyS2".into()),
            ..board.clone()
        };
        assert_eq!(board_baud(&second), Some(115_200));
        let refused = Reading {
            state: State::Failed {
                message: "Another radio check is running.".into(),
            },
            ..answered
        };
        assert_eq!(
            verdict(&refused),
            (
                Mark::Failed,
                "Not read: Another radio check is running.".into()
            )
        );
    }

    fn ultima() -> Found {
        Found {
            connection: "network",
            source: "network",
            name: "SLZB-Ultima3".into(),
            vendor: Some("SMLIGHT".into()),
            model: Some("SLZB-Ultima3".into()),
            preset: Some("smlight-slzb-ultima3"),
            chips: vec!["EFR32MG24".into(), "CC2674P10".into()],
            radios: vec![FoundRadio {
                chip: "CC2674P10".into(),
                firmware: None,
                backend: Some("znp"),
            }],
            host: Some("192.168.1.62".into()),
            port: Some(6638),
            ..Found::default()
        }
    }
    fn report(coordinators: Vec<Found>, added: Vec<Found>) -> Report {
        Report {
            already_added: added.len(),
            added: added
                .into_iter()
                .map(|found| Added {
                    found,
                    coordinator_id: uuid::Uuid::nil(),
                    coordinator_name: "the Zigbee network".into(),
                })
                .collect(),
            coordinators,
            network: Scan::Searched,
            usb: Scan::Searched,
            address: None,
            container: false,
            board: None,
        }
    }

    /// The networks' radios come first, whether the search finds them or not; a coordinator
    /// with two radios lists each, and a device of unknown kind that was not read says so.
    #[test]
    fn the_list_names_the_networks_radios_each_radio_found_and_what_was_not_read() {
        let used = vec![Used {
            transport: "tcp:192.168.1.62:7638".into(),
            radio: "Network coordinator 192.168.1.62:7638".into(),
            network: "the Zigbee network".into(),
            own: false,
            firmware: Some("Z-Stack 3.x.0 build 20250321 (2.7.1)".into()),
            zigbee: Some("Zigbee 3.0".into()),
        }];
        let bare = Found {
            connection: "serial",
            source: "usb",
            path: Some("/dev/ttyACM9".into()),
            usb_id: Some("1a86:7523".into()),
            unknown_kind: true,
            ..Found::default()
        };
        let read = |transport: &str, label: &str| Reading {
            label: label.into(),
            transport: transport.into(),
            state: State::Read {
                identification: Box::new(identification(
                    Finding::ThreadRadio,
                    Some("SL-OPENTHREAD/2.4"),
                )),
                serial: None,
                asked: Some("ember"),
                swept: None,
                unknown: false,
            },
        };
        let search = Search {
            report: report(vec![bare.clone()], vec![ultima()]),
            readings: vec![
                Update {
                    key: "/dev/ttyACM9".into(),
                    unknown_kind: true,
                    readings: vec![],
                },
                Update {
                    key: "192.168.1.62:6638".into(),
                    unknown_kind: false,
                    readings: vec![read("tcp:192.168.1.62:6638", "EFR32MG24")],
                },
            ],
            used,
            elapsed: Duration::from_secs(3),
            swept: vec![],
            left_out: vec![],
        };
        assert_eq!(search.unknown_unread(), 1);
        let rows = search.rows();
        let listed: Vec<(&str, String, Mark, bool)> = rows
            .iter()
            .map(|r| (r.title.as_str(), r.place.text(), r.mark, r.offered))
            .collect();
        assert_eq!(
            listed,
            [
                (
                    "Network coordinator 192.168.1.62:7638",
                    "192.168.1.62:7638".to_owned(),
                    Mark::Warning,
                    false
                ),
                (
                    "USB serial device",
                    "/dev/ttyACM9".to_owned(),
                    Mark::Warning,
                    true
                ),
                (
                    "SLZB-Ultima3, EFR32MG24",
                    "192.168.1.62:6638".to_owned(),
                    Mark::Warning,
                    true
                ),
            ]
        );
        assert_eq!(rows[0].found, "Used by the Zigbee network: not offered");
        assert_eq!(rows[0].zigbee.as_deref(), Some("Zigbee 3.0"));
        assert_eq!(
            rows[1].found,
            "A USB device of unknown kind: its firmware is read only when you ask"
        );
        assert_eq!(rows[1].what.as_deref(), Some("USB 1a86:7523"));
        assert!(same_radio("tcp:127.0.0.1:7001", "tcp:127.0.0.1:7001"));
        assert!(!same_radio("tcp:127.0.0.1:7001", "tcp:127.0.0.1:7002"));
        assert!(same_radio("serial:/dev/ttyS2", "serial:/dev/ttyS2"));
        assert!(!same_radio("serial:/dev/ttyS1", "serial:/dev/ttyS2"));
        assert_eq!(
            generation(Some("3.0"), Some("host_stack")).as_deref(),
            Some("Zigbee 3.0, Zigbee 4.0")
        );
        assert_eq!(
            generation(Some("pre-3.0"), None).as_deref(),
            Some("Zigbee PRO, before Zigbee 3.0")
        );
    }
    /// A radio the person left out is listed, not asked and not offered, and asked again once
    /// the person says so; the list is kept in the module's data folder.
    #[test]
    fn a_radio_left_out_is_listed_not_asked_and_kept_in_the_data_folder() {
        let board = Found {
            connection: "serial",
            source: "board",
            name: "SMHUB radio 2".into(),
            backend: Some("ember"),
            path: Some("/dev/ttyS2".into()),
            ..Found::default()
        };
        let mut search = Search {
            report: report(vec![board.clone()], vec![]),
            readings: vec![Update {
                key: board.key(),
                unknown_kind: false,
                readings: vec![Reading {
                    label: "SMHUB radio 2".into(),
                    transport: "serial:/dev/ttyS2".into(),
                    state: State::Read {
                        identification: Box::new(identification(Finding::NoAnswer, None)),
                        serial: None,
                        asked: None,
                        swept: None,
                        unknown: false,
                    },
                }],
            }],
            used: vec![],
            elapsed: Duration::from_secs(3),
            swept: vec![],
            left_out: vec![],
        };
        let rows = search.rows();
        assert_eq!(rows[0].leavable().as_deref(), Some("serial:/dev/ttyS2"));
        assert!(!rows[0].left_out);
        let data = tempfile::tempdir().unwrap();
        assert!(left_out(data.path()).is_empty());
        search.left_out = leave_out(data.path(), "serial:/dev/ttyS2", true).unwrap();
        assert_eq!(left_out(data.path()), ["serial:/dev/ttyS2"]);
        let rows = search.rows();
        assert_eq!(rows.len(), 1, "{rows:#?}");
        assert_eq!(
            (
                rows[0].title.as_str(),
                rows[0].found.as_str(),
                rows[0].offered,
                rows[0].left_out
            ),
            (
                "SMHUB radio 2",
                "Left out: it is not asked when HomeSM searches",
                false,
                true
            )
        );
        assert_eq!(rows[0].leavable(), None);
        assert_eq!(rows[0].transport(), "serial:/dev/ttyS2");
        // Not asked: a reading's plan leaves it out.
        let mut plan = radio_sweep::plan(std::slice::from_ref(&board), false, Sweep::Quick);
        assert_eq!(plan[0].probes.len(), 1);
        leave_out_of(&mut plan, &search.left_out);
        assert!(plan[0].probes.is_empty());
        // Asked again.
        assert!(
            leave_out(data.path(), "serial:/dev/ttyS2", false)
                .unwrap()
                .is_empty()
        );
        assert!(left_out(data.path()).is_empty());
    }
}
