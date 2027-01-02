//! On-demand search for coordinators that are not configured yet: network coordinators that
//! announce themselves over multicast DNS, USB serial ports, the radios of the board zeesm runs
//! on (an SMHUB's, [`crate::serial_ports`]), and a coordinator at an address the user names.
//! Searches run only when requested, one at a time, within a fixed deadline; nothing is
//! configured from a result without the user saving it. Each found coordinator names the
//! connection preset of its model (`ui/src/coordinatorModels.json`) where one fits.
//!
//! Announcements, USB descriptors and device information pages are untrusted input: names are
//! bounded and stripped of control characters, and results only suggest settings.

use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpStream, UdpSocket},
    time::{Instant, timeout, timeout_at},
};

/// Multicast DNS service types announced by network Zigbee coordinators. The generic
/// `_zigbee-coordinator` type carries the radio type; the others are vendor types.
const SERVICES: [&str; 8] = [
    "_zigbee-coordinator._tcp.local",
    "_slzb-06._tcp.local",
    "_zigstar_gw._tcp.local",
    "_uzg-01._tcp.local",
    "_xzg._tcp.local",
    "_czc._tcp.local",
    "_zigate-zigbee-gateway._tcp.local",
    "_esphomelib._tcp.local",
];
const MDNS: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(224, 0, 0, 251)), 5353);
/// Port most network coordinators serve their radio on when no port is announced.
const DEFAULT_PORT: u16 = 6638;
const ANSWER_WINDOW: Duration = Duration::from_millis(1200);
const FOLLOW_UP_WINDOW: Duration = Duration::from_millis(600);
const HTTP_TIMEOUT: Duration = Duration::from_millis(2000);
const PACKETS: usize = 64;
/// Interfaces a search sends its query from.
const INTERFACES: usize = 16;
const RECORDS: usize = 512;
const FOUND: usize = 32;
const HTTP_BYTES: usize = 32 * 1024;
const TEXT: usize = 64;
/// USB vendors of LTE modems, whose serial ports are never listed: SIMCom (the SMHUB's modem)
/// and Quectel.
const MODEMS: [&str; 2] = ["1e0e:", "2c7c:"];
/// zeesm's connection presets: each coordinator model's radios with their drivers, ports or
/// serial paths and speeds, as the coordinator form offers them.
const MODELS: &str = include_str!("../ui/src/coordinatorModels.json");

#[derive(Clone, Debug, Default, Serialize, PartialEq)]
pub struct Found {
    /// `network` or `serial`.
    pub connection: &'static str,
    /// `network` (multicast DNS), `address` (looked up by address) or `usb`.
    pub source: &'static str,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vendor: Option<String>,
    /// Model reported by the device itself (information page or USB product), when any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Suggested radio driver, when the announcement or device identifies one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backend: Option<&'static str>,
    /// Zigbee radio chips the device reports.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub chips: Vec<String>,
    /// The device's radios with the firmware it reports for each, in the device's order.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub radios: Vec<FoundRadio>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usb_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub serial_number: Option<String>,
    /// The adapter's MAC address from its information page, lower-case with colons: the same
    /// device reached at another address, such as over a VPN, reports the same one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mac: Option<String>,
    /// The connection preset of the model it reports ([`preset`]), by its id.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preset: Option<&'static str>,
    /// A USB serial device of unknown kind: no preset and no driver suggestion. Its firmware is
    /// read only on request, since a device that is no coordinator receives the requests too.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub unknown_kind: bool,
}

impl Found {
    /// Where it was found, as the search's findings are told apart: its serial path, or its host
    /// and port.
    pub fn key(&self) -> String {
        match &self.path {
            Some(path) => path.clone(),
            None => format!(
                "{}:{}",
                self.host.as_deref().unwrap_or_default(),
                self.port.unwrap_or(DEFAULT_PORT)
            ),
        }
    }
}

/// A coordinator model's connection preset.
#[derive(Debug, Deserialize)]
pub struct Model {
    pub id: String,
    pub vendor: String,
    pub name: String,
    /// `network` or `serial`.
    pub connection: String,
    pub radios: Vec<ModelRadio>,
}
/// One radio of a preset: its name, chip and driver, and its port, or its serial path (a
/// board's own radio, such as an SMHUB's `/dev/ttyS1`; empty for a USB adapter) and speed.
#[derive(Debug, Deserialize)]
pub struct ModelRadio {
    pub name: String,
    pub soc: String,
    pub backend: String,
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub baud: Option<u32>,
}
/// zeesm's connection presets.
pub fn models() -> &'static [Model] {
    static PRESETS: std::sync::OnceLock<Vec<Model>> = std::sync::OnceLock::new();
    PRESETS.get_or_init(|| serde_json::from_str(MODELS).expect("the bundled presets are valid"))
}
/// The preset with this id.
pub fn model(id: &str) -> Option<&'static Model> {
    models().iter().find(|m| m.id == id)
}
/// The preset of the model a found coordinator reports, never matched by a name the user can
/// change: a network coordinator's model by its name, a USB product, whose strings carry vendor
/// words, by containing it (the longest match). Where the device names its chips, the preset's
/// radios must all be among them.
pub fn preset(found: &Found) -> Option<&'static Model> {
    let reported = squash(found.model.as_deref()?);
    let best = models()
        .iter()
        .filter(|m| {
            m.connection == found.connection
                && if found.connection == "serial" {
                    reported.contains(&squash(&m.name))
                } else {
                    reported == squash(&m.name)
                }
        })
        .max_by_key(|m| m.name.len())?;
    let chips: Vec<String> = found.chips.iter().map(|c| squash(c)).collect();
    (chips.is_empty() || best.radios.iter().all(|r| chips.contains(&squash(&r.soc))))
        .then_some(best)
}
/// What a found coordinator reports for each radio of its preset, matched by chip.
pub fn reports<'a>(found: &'a Found, radios: &[ModelRadio]) -> Vec<Option<&'a FoundRadio>> {
    let mut left: Vec<&FoundRadio> = found.radios.iter().collect();
    radios
        .iter()
        .map(|radio| {
            let at = left
                .iter()
                .position(|f| squash(&f.chip) == squash(&radio.soc))?;
            Some(left.remove(at))
        })
        .collect()
}
/// Lower-case letters and digits only, as models and chips are compared.
fn squash(text: &str) -> String {
    text.chars()
        .filter(char::is_ascii_alphanumeric)
        .collect::<String>()
        .to_ascii_lowercase()
}

/// One radio of a found coordinator, as its information page describes it.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct FoundRadio {
    /// The radio chip, such as `CC2674P10`.
    pub chip: String,
    /// The firmware the device reports for this radio, when it reports one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub firmware: Option<Firmware>,
    /// Suggested radio driver for this chip and firmware, when one fits.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backend: Option<&'static str>,
}
/// The firmware type an SMLIGHT adapter records for a radio (`zb_type`). The adapter records
/// what it flashed or was told, so this is its report, not a check of the radio.
#[derive(Clone, Copy, Debug, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Firmware {
    /// Zigbee coordinator firmware.
    Coordinator,
    /// Zigbee router firmware: the radio joins a network and cannot form one.
    Router,
    /// OpenThread radio co-processor (Spinel), which ZigbeeHostStack drives.
    ThreadRcp,
    /// A Thread border router running on the adapter itself.
    ThreadBorderRouter,
    /// Another mode, such as the adapter's own hub.
    Other,
}
impl Firmware {
    /// `zb_type` values (pysmlight 85142c6 `const.ZB_TYPES`): 0 coordinator, 1 router, 2 Thread
    /// RCP, 4 the adapter's hub, 5-7 Z-Wave, 8 Thread border router; -1 and others are unknown.
    fn reported(value: i64) -> Option<Self> {
        match value {
            0 => Some(Self::Coordinator),
            1 => Some(Self::Router),
            2 => Some(Self::ThreadRcp),
            8 => Some(Self::ThreadBorderRouter),
            4 => Some(Self::Other),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Scan {
    Searched,
    /// The search could not run here, such as without a multicast route.
    Unavailable,
    /// This platform has no such search.
    Unsupported,
    /// Not part of this request.
    Skipped,
}

#[derive(Debug, Serialize)]
pub struct Report {
    pub coordinators: Vec<Found>,
    /// Found coordinators that are configured already, by a radio's connection or, for an
    /// adapter reached at another address, by the MAC address its information page reports.
    pub added: Vec<Added>,
    /// How many found coordinators are configured already: the length of `added`.
    pub already_added: usize,
    pub network: Scan,
    pub usb: Scan,
    /// The looked-up address, when the request named one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    /// The daemon runs in a container, where a search sees only the container's network
    /// and the serial devices passed to it.
    pub container: bool,
    /// The board zeesm runs on, when it is one whose own radios the search lists (`SMHUB`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub board: Option<&'static str>,
}

/// A found coordinator that is configured already, with the configured coordinator it is.
#[derive(Debug, Serialize)]
pub struct Added {
    #[serde(flatten)]
    pub found: Found,
    pub coordinator_id: uuid::Uuid,
    pub coordinator_name: String,
}

/// A configured coordinator, or a network with its radio settings inline, as a search compares
/// found coordinators with it.
pub struct Configured {
    pub id: uuid::Uuid,
    pub name: String,
    pub transports: Vec<String>,
    /// The MAC address recorded for it, when any.
    pub mac: Option<String>,
    /// The USB identity recorded for it (`vvvv:pppp/serial`), when any.
    pub usb: Option<String>,
}

/// Configured network hosts whose information page a search reads for their MAC address.
const CONFIGURED_HOSTS: usize = 16;

/// The MAC addresses that configured network hosts report on their information pages, with the
/// configured coordinator each belongs to. Unreachable hosts and devices without such a page
/// report none.
async fn configured_macs(configured: &[Configured]) -> BTreeMap<String, usize> {
    let mut hosts = BTreeMap::<String, usize>::new();
    for (index, coordinator) in configured.iter().enumerate() {
        for transport in &coordinator.transports {
            if let Some(rest) = transport
                .strip_prefix("tcp:")
                .or_else(|| transport.strip_prefix("tls:"))
                && let Some((host, _)) = rest.rsplit_once(':')
            {
                let host = host.trim_start_matches('[').trim_end_matches(']');
                if hosts.len() < CONFIGURED_HOSTS || hosts.contains_key(host) {
                    hosts.entry(host.to_owned()).or_insert(index);
                }
            }
        }
    }
    let pages = futures_util::future::join_all(hosts.into_iter().map(|(host, index)| async move {
        information(&host, 80, false)
            .await
            .and_then(|found| found.mac)
            .map(|mac| (mac, index))
    }))
    .await;
    pages.into_iter().flatten().collect()
}

/// Searches the local network and USB ports, or only `address` when one is given. Coordinators
/// that a `configured` one already uses, by connection or by the MAC address its information
/// page reports, are listed apart. `host_stack` says whether ZigbeeHostStack is on, so a Thread
/// RCP radio is suggested its driver.
pub async fn search(
    address: Option<String>,
    configured: &[Configured],
    host_stack: bool,
) -> Report {
    let (searched, macs) = tokio::join!(found(&address, host_stack), configured_macs(configured));
    let (mut coordinators, network, usb, board) = searched;
    for found in &mut coordinators {
        found.preset = preset(found).map(|m| m.id.as_str());
        found.unknown_kind =
            found.connection == "serial" && found.preset.is_none() && found.backend.is_none();
    }
    let (coordinators, added) = separate(coordinators, configured, &macs);
    Report {
        board,
        already_added: added.len(),
        added,
        coordinators,
        network,
        usb,
        address,
        container: Path::new("/.dockerenv").exists() || Path::new("/run/.containerenv").exists(),
    }
}

/// Splits found coordinators into new ones and those configured already, with the configured
/// coordinator each is. `macs` are the MAC addresses read at configured addresses.
fn separate(
    coordinators: Vec<Found>,
    configured: &[Configured],
    macs: &BTreeMap<String, usize>,
) -> (Vec<Found>, Vec<Added>) {
    let mut added = vec![];
    let mut fresh = vec![];
    for found in coordinators {
        let by_connection = configured
            .iter()
            .position(|c| Used::new(&c.transports).contains(&found));
        // A recorded MAC address recognizes a coordinator whose earlier address no longer
        // answers; the page read at a configured address recognizes one without a record.
        let by_mac = || {
            let mac = found.mac.as_ref()?;
            configured
                .iter()
                .position(|c| c.mac.as_ref() == Some(mac))
                .or_else(|| macs.get(mac).copied())
        };
        // A recorded USB identity recognizes an adapter plugged into another port.
        let by_usb = || {
            let usb = usb_identity(&found)?;
            configured
                .iter()
                .position(|c| c.usb.as_ref().is_some_and(|u| u.eq_ignore_ascii_case(&usb)))
        };
        match by_connection.or_else(by_mac).or_else(by_usb) {
            Some(index) => added.push(Added {
                coordinator_id: configured[index].id,
                coordinator_name: configured[index].name.clone(),
                found,
            }),
            None => fresh.push(found),
        }
    }
    (fresh, added)
}

/// What a search finds, before comparing it with the configuration, and the board whose own
/// radios it lists.
async fn found(
    address: &Option<String>,
    host_stack: bool,
) -> (Vec<Found>, Scan, Scan, Option<&'static str>) {
    match address {
        Some(address) => (
            lookup(address, host_stack).await.into_iter().collect(),
            Scan::Skipped,
            Scan::Skipped,
            None,
        ),
        None => {
            let usb = tokio::task::spawn_blocking(usb_ports);
            let ((network, scan), (board, radios)) = tokio::join!(
                async {
                    match multicast(host_stack).await {
                        Some(found) => (found, Scan::Searched),
                        None => (vec![], Scan::Unavailable),
                    }
                },
                board_radios(crate::serial_ports::System::here())
            );
            let (ports, usb) = match usb.await {
                Ok(Ok(Some(ports))) => (ports, Scan::Searched),
                Ok(Ok(None)) => (vec![], Scan::Unsupported),
                Ok(Err(error)) => {
                    tracing::warn!(%error, "listing USB serial ports failed");
                    (vec![], Scan::Unavailable)
                }
                Err(_) => (vec![], Scan::Unavailable),
            };
            (
                radios
                    .into_iter()
                    .chain(network)
                    .chain(ports)
                    .collect::<Vec<_>>(),
                scan,
                usb,
                board,
            )
        }
    }
}

/// The radios of the board zeesm runs on, with the board's name: an SMHUB's slots, each with
/// the chip of the model its boot record names. The add-on slot is listed only where a radio is
/// fitted; a Z-Wave chip, the system console and a Bluetooth chip are never listed.
async fn board_radios(system: crate::serial_ports::System) -> (Option<&'static str>, Vec<Found>) {
    use crate::serial_ports::{Role, add_on_fitted, board, role};
    let read = tokio::task::spawn_blocking(move || {
        let board = board(&system)?;
        let roles: Vec<Role> = board.slots.iter().map(|s| role(&system, &s.port)).collect();
        Some((board, roles))
    });
    let Ok(Some((board, roles))) = read.await else {
        return (None, vec![]);
    };
    let fitted = match board.slots.iter().any(|s| s.add_on) {
        true => add_on_fitted().await,
        false => None,
    };
    (Some(board.name), slot_radios(board.slots, &roles, fitted))
}

/// The board's slots that hold a Zigbee radio, as found coordinators.
fn slot_radios(
    slots: Vec<crate::serial_ports::Slot>,
    roles: &[crate::serial_ports::Role],
    fitted: Option<bool>,
) -> Vec<Found> {
    slots
        .into_iter()
        .zip(roles)
        .filter(|(slot, role)| {
            **role == crate::serial_ports::Role::Port
                && (!slot.add_on || fitted == Some(true))
                && !slot.chip.is_some_and(|c| c.contains("Z-Wave"))
        })
        .map(|(slot, _)| Found {
            connection: "serial",
            source: "board",
            name: slot.title.into(),
            vendor: Some("SMLIGHT".into()),
            backend: slot.chip.and_then(chip_backend),
            chips: slot.chip.into_iter().map(Into::into).collect(),
            path: Some(slot.port),
            ..Found::default()
        })
        .collect()
}

/// Whether `transport` reaches a radio that one of the `configured` transports already uses.
pub fn configured(transport: &str, configured: &[String]) -> bool {
    let (used, asked) = (Used::new(configured), Used::new(&[transport.to_owned()]));
    asked.paths.iter().any(|p| used.paths.contains(p))
        || asked.endpoints.iter().any(|e| used.endpoints.contains(e))
}

/// Validates a user-entered host name or IP address with an optional port.
pub fn address(value: &str) -> Option<(String, u16)> {
    let value = value.trim();
    let (host, port) = match value.rsplit_once(':') {
        Some((host, port)) if !host.contains(':') || host.starts_with('[') => (
            host.trim_start_matches('[').trim_end_matches(']'),
            port.parse().ok().filter(|p| *p > 0)?,
        ),
        _ => (value.trim_start_matches('[').trim_end_matches(']'), 80),
    };
    let valid = !host.is_empty()
        && host.len() <= 253
        && (host.parse::<IpAddr>().is_ok()
            || host.split('.').all(|label| {
                !label.is_empty()
                    && label.len() <= 63
                    && label
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            }));
    valid.then(|| (host.to_owned(), port))
}

async fn lookup(value: &str, host_stack: bool) -> Option<Found> {
    let (host, port) = address(value)?;
    let mut found = information(&host, port, host_stack).await?;
    found.source = "address";
    found.host = Some(host);
    Some(found)
}

/// Reads a SMLIGHT coordinator's information page, which names its model and radio chips.
async fn information(host: &str, port: u16, host_stack: bool) -> Option<Found> {
    let body = http_get(host, port, "/ha_info").await?;
    page(&body, host_stack)
}
/// A SMLIGHT information page: model, radio chips and the firmware it reports for each.
fn page(body: &[u8], host_stack: bool) -> Option<Found> {
    let value: serde_json::Value = serde_json::from_slice(body).ok()?;
    let info = value.get("Info")?;
    let model = text(info.get("model")?.as_str()?)?;
    let described = |radio: &serde_json::Value| -> Option<(String, Option<i64>)> {
        let chip = radio.get("zb_hw").and_then(|c| c.as_str()).and_then(text)?;
        Some((chip, radio.get("zb_type").and_then(|t| t.as_i64())))
    };
    let mut reported: Vec<_> = info
        .get("radios")
        .and_then(|r| r.as_array())
        .into_iter()
        .flatten()
        .take(4)
        .filter_map(described)
        .collect();
    if reported.is_empty() {
        reported.extend(described(info));
    }
    // EFR32ZG chips and the Z-Wave modes (5-7) are Z-Wave radios, whatever mode they report.
    reported.retain(|(chip, kind)| {
        !chip.to_ascii_uppercase().starts_with("EFR32ZG") && !matches!(kind, Some(5..=7))
    });
    let radios: Vec<FoundRadio> = reported
        .into_iter()
        .map(|(chip, kind)| {
            let firmware = kind.and_then(Firmware::reported);
            let backend = match firmware {
                // Without a report the chip family suggests its usual coordinator driver.
                Some(Firmware::Coordinator) | None => chip_backend(&chip),
                Some(Firmware::ThreadRcp) if host_stack => Some("zhs"),
                Some(_) => None,
            };
            FoundRadio {
                chip,
                firmware,
                backend,
            }
        })
        .collect();
    let backend = match radios.as_slice() {
        [radio] => radio.backend,
        _ => None,
    };
    Some(Found {
        connection: "network",
        source: "network",
        name: model.clone(),
        vendor: Some("SMLIGHT".into()),
        model: Some(model),
        backend,
        chips: radios.iter().map(|r| r.chip.clone()).collect(),
        radios,
        host_name: info.get("hostname").and_then(|h| h.as_str()).and_then(text),
        port: Some(DEFAULT_PORT),
        mac: info.get("MAC").and_then(|m| m.as_str()).and_then(mac),
        ..Found::default()
    })
}
/// A found USB coordinator's identity, `vvvv:pppp/serial` in lower case, when its USB chip
/// reports a serial number.
pub fn usb_identity(found: &Found) -> Option<String> {
    let usb = format!(
        "{}/{}",
        found.usb_id.as_deref()?,
        found.serial_number.as_deref()?
    )
    .to_ascii_lowercase();
    valid_usb(&usb).then_some(usb)
}
/// `vvvv:pppp/serial`: USB vendor and product ID in lower-case hexadecimal and a serial number
/// of 1 to 64 printable characters without spaces.
pub fn valid_usb(value: &str) -> bool {
    let Some((ids, serial)) = value.split_once('/') else {
        return false;
    };
    let hex = |part: &str| {
        part.len() == 4
            && part
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    };
    ids.split_once(':').is_some_and(|(v, p)| hex(v) && hex(p))
        && (1..=64).contains(&serial.len())
        && serial.bytes().all(|b| b.is_ascii_graphic())
}
/// A MAC address of six hexadecimal pairs separated by colons or hyphens, lower-case with
/// colons; anything else is no MAC address.
fn mac(value: &str) -> Option<String> {
    let pairs: Vec<&str> = value.trim().split([':', '-']).collect();
    (pairs.len() == 6
        && pairs
            .iter()
            .all(|p| p.len() == 2 && p.bytes().all(|b| b.is_ascii_hexdigit())))
    .then(|| pairs.join(":").to_ascii_lowercase())
}

async fn http_get(host: &str, port: u16, path: &str) -> Option<Vec<u8>> {
    let work = async {
        let mut stream = TcpStream::connect((host, port)).await.ok()?;
        let request = format!(
            "GET {path} HTTP/1.1\r\nHost: {host}\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
        );
        stream.write_all(request.as_bytes()).await.ok()?;
        let mut response = Vec::with_capacity(4096);
        let mut chunk = [0u8; 4096];
        loop {
            let read = stream.read(&mut chunk).await.ok()?;
            if read == 0 {
                break;
            }
            if response.len() + read > HTTP_BYTES {
                return None;
            }
            response.extend_from_slice(&chunk[..read]);
            if complete(&response) {
                break;
            }
        }
        Some(response)
    };
    let response = timeout(HTTP_TIMEOUT, work).await.ok()??;
    http_body(&response)
}

/// Whether a response is whole: its head and as many body bytes as its `Content-Length` says,
/// or a chunked body's last chunk. SLZB-OS 3.4.5 keeps the connection open after the response
/// although the request asks to close it.
fn complete(response: &[u8]) -> bool {
    let Some(end) = response.windows(4).position(|w| w == b"\r\n\r\n") else {
        return false;
    };
    let head = String::from_utf8_lossy(&response[..end]).to_ascii_lowercase();
    let body = response.len() - end - 4;
    for line in head.lines() {
        if let Some(length) = line.strip_prefix("content-length:") {
            return length.trim().parse::<usize>().is_ok_and(|n| body >= n);
        }
        if line.starts_with("transfer-encoding:") && line.contains("chunked") {
            return response.ends_with(b"\r\n0\r\n\r\n");
        }
    }
    false
}

fn http_body(response: &[u8]) -> Option<Vec<u8>> {
    let end = response.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = std::str::from_utf8(&response[..end])
        .ok()?
        .to_ascii_lowercase();
    let mut lines = head.lines();
    let status = lines.next()?;
    if !status.starts_with("http/1.") || status.split_whitespace().nth(1) != Some("200") {
        return None;
    }
    let body = &response[end + 4..];
    let chunked = lines.any(|l| l.starts_with("transfer-encoding:") && l.contains("chunked"));
    if !chunked {
        return Some(body.to_vec());
    }
    let (mut rest, mut out) = (body, vec![]);
    loop {
        let line = rest.windows(2).position(|w| w == b"\r\n")?;
        let size = std::str::from_utf8(&rest[..line])
            .ok()?
            .split(';')
            .next()?
            .trim();
        let size = usize::from_str_radix(size, 16).ok()?;
        rest = &rest[line + 2..];
        if size == 0 {
            return Some(out);
        }
        out.extend_from_slice(rest.get(..size)?);
        rest = rest.get(size + 2..)?;
    }
}

/// Bounded, printable text from an untrusted source.
fn text(value: &str) -> Option<String> {
    let value: String = value
        .chars()
        .filter(|c| !c.is_control())
        .take(TEXT)
        .collect();
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_owned())
}

/// The coordinator driver of a chip's family, by the chip's name with or without its maker
/// (`CC2674P10`, `TI CC2652P`, `Silicon Labs EFR32MG21`).
fn chip_backend(chip: &str) -> Option<&'static str> {
    let chip = chip.to_ascii_lowercase();
    let chip = chip.rsplit(' ').next().unwrap_or_default();
    if chip.starts_with("efr32mg") || chip.starts_with("mgm2") {
        Some("ember")
    } else if chip.starts_with("cc26") || chip.starts_with("cc13") {
        Some("znp")
    } else {
        None
    }
}

/// zigpy radio type names used in `radio_type` announcements.
fn radio_type_backend(value: &str) -> Option<&'static str> {
    match value.to_ascii_lowercase().as_str() {
        "znp" => Some("znp"),
        "ezsp" => Some("ember"),
        "deconz" => Some("deconz"),
        "xbee" => Some("xbee"),
        _ => None,
    }
}

// Multicast DNS (RFC 6762). Queries go from an ephemeral port, so responders answer by unicast
// to it (legacy unicast) and no shared port 5353 socket or resident listener is needed.

fn put_name(out: &mut Vec<u8>, name: &str) {
    for label in name.trim_end_matches('.').split('.') {
        out.push(label.len() as u8);
        out.extend_from_slice(label.as_bytes());
    }
    out.push(0);
}

fn query(id: u16, questions: &[(&str, u16)]) -> Vec<u8> {
    let mut out = Vec::with_capacity(512);
    out.extend_from_slice(&id.to_be_bytes());
    out.extend_from_slice(&[0, 0]);
    out.extend_from_slice(&(questions.len() as u16).to_be_bytes());
    out.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
    for (name, kind) in questions {
        put_name(&mut out, name);
        out.extend_from_slice(&kind.to_be_bytes());
        // Class IN with the unicast-response bit.
        out.extend_from_slice(&0x8001u16.to_be_bytes());
    }
    out
}

fn read_name(packet: &[u8], mut at: usize) -> Option<(String, usize)> {
    let (mut name, mut end, mut jumps) = (String::new(), None, 0);
    loop {
        let length = *packet.get(at)? as usize;
        if length & 0xc0 == 0xc0 {
            jumps += 1;
            if jumps > 16 {
                return None;
            }
            end.get_or_insert(at + 2);
            at = (length & 0x3f) << 8 | *packet.get(at + 1)? as usize;
            continue;
        }
        if length == 0 {
            return Some((name, end.unwrap_or(at + 1)));
        }
        let label = packet.get(at + 1..at + 1 + length)?;
        if name.len() + length > 255 {
            return None;
        }
        if !name.is_empty() {
            name.push('.');
        }
        name.push_str(&String::from_utf8_lossy(label));
        at += 1 + length;
    }
}

#[derive(Default)]
struct Records {
    pointers: BTreeSet<(String, String)>,
    services: BTreeMap<String, (String, u16)>,
    texts: BTreeMap<String, BTreeMap<String, String>>,
    addresses: BTreeMap<String, Ipv4Addr>,
    count: usize,
}

impl Records {
    fn add(&mut self, packet: &[u8]) -> Option<()> {
        let header = packet.get(..12)?;
        let count = |i: usize| u16::from_be_bytes([header[i], header[i + 1]]) as usize;
        let mut at = 12;
        for _ in 0..count(4) {
            at = read_name(packet, at)?.1 + 4;
        }
        for _ in 0..count(6) + count(8) + count(10) {
            if self.count >= RECORDS {
                return None;
            }
            self.count += 1;
            let (name, next) = read_name(packet, at)?;
            let fixed = packet.get(next..next + 10)?;
            let kind = u16::from_be_bytes([fixed[0], fixed[1]]);
            let length = u16::from_be_bytes([fixed[8], fixed[9]]) as usize;
            let data_at = next + 10;
            let data = packet.get(data_at..data_at + length)?;
            let name = name.to_ascii_lowercase();
            match kind {
                12 => {
                    let (target, _) = read_name(packet, data_at)?;
                    self.pointers.insert((name, target));
                }
                33 if length > 6 => {
                    let port = u16::from_be_bytes([data[4], data[5]]);
                    let (target, _) = read_name(packet, data_at + 6)?;
                    self.services
                        .insert(name, (target.to_ascii_lowercase(), port));
                }
                16 => {
                    let mut entries = BTreeMap::new();
                    let mut i = 0;
                    while i < data.len() && entries.len() < 16 {
                        let entry = data.get(i + 1..i + 1 + data[i] as usize)?;
                        let entry = String::from_utf8_lossy(entry);
                        if let Some((key, value)) = entry.split_once('=') {
                            entries.insert(key.to_ascii_lowercase(), value.to_owned());
                        }
                        i += 1 + data[i] as usize;
                    }
                    self.texts.insert(name, entries);
                }
                1 if length == 4 => {
                    self.addresses
                        .insert(name, Ipv4Addr::new(data[0], data[1], data[2], data[3]));
                }
                _ => {}
            }
            at = data_at + length;
        }
        Some(())
    }

    /// Service instances of the wanted types, with any records still missing for them.
    fn instances(&self) -> Vec<(&str, &str)> {
        self.pointers
            .iter()
            .filter(|(service, _)| SERVICES.iter().any(|s| s.eq_ignore_ascii_case(service)))
            .map(|(service, instance)| (service.as_str(), instance.as_str()))
            .take(FOUND)
            .collect()
    }

    fn missing(&self) -> Vec<(String, u16)> {
        let mut questions = vec![];
        for (_, instance) in self.instances() {
            let instance = instance.to_ascii_lowercase();
            match self.services.get(&instance) {
                None => questions.push((instance, 33)),
                Some((target, _)) if !self.addresses.contains_key(target) => {
                    questions.push((target.clone(), 1))
                }
                _ => {}
            }
        }
        questions.truncate(16);
        questions
    }

    fn found(&self) -> Vec<Found> {
        let mut found = vec![];
        for (service, instance) in self.instances() {
            let key = instance.to_ascii_lowercase();
            let Some((target, port)) = self.services.get(&key) else {
                continue;
            };
            let Some(ip) = self.addresses.get(target) else {
                continue;
            };
            let empty = BTreeMap::new();
            let txt = self.texts.get(&key).unwrap_or(&empty);
            let label = instance
                .get(..instance.len().saturating_sub(service.len() + 1))
                .unwrap_or(instance);
            let label_lower = label.to_ascii_lowercase();
            let mut port = *port;
            let backend = if service.starts_with("_esphomelib.") {
                // Only TubesZB coordinators among ESPHome devices; older ones announce the API port.
                if !label_lower.starts_with("tube") {
                    continue;
                }
                if port == 6053 {
                    port = DEFAULT_PORT;
                }
                txt.get("radio_type")
                    .and_then(|r| radio_type_backend(r))
                    .or(Some("znp"))
            } else if service.starts_with("_zigbee-coordinator.") {
                match txt.get("radio_type") {
                    Some(radio) => radio_type_backend(radio),
                    None => continue,
                }
            } else if let Some(radio) = txt.get("radio_type") {
                radio_type_backend(radio)
            } else if label_lower.contains("efr32") {
                Some("ember")
            } else if service.starts_with("_zigate") || service.starts_with("_slzb") {
                None
            } else {
                Some("znp")
            };
            found.push(Found {
                connection: "network",
                source: "network",
                name: txt
                    .get("name")
                    .and_then(|n| text(n))
                    .or_else(|| text(label))
                    .unwrap_or_default(),
                backend,
                host: Some(ip.to_string()),
                host_name: text(target.trim_end_matches('.')),
                port: Some(if port == 0 { DEFAULT_PORT } else { port }),
                serial_number: txt.get("serial_number").and_then(|s| text(s)),
                vendor: service.starts_with("_slzb").then(|| "SMLIGHT".to_owned()),
                ..Found::default()
            });
        }
        found
    }
}

/// Sends the service queries on the default multicast route and gathers answers. Returns
/// `None` when the query cannot be sent.
async fn multicast(host_stack: bool) -> Option<Vec<Found>> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await.ok()?;
    let interfaces = match multicast_interfaces() {
        Ok(interfaces) => interfaces,
        Err(error) => {
            tracing::warn!(%error, "listing network interfaces failed; searching on the default multicast interface only");
            vec![]
        }
    };
    tracing::debug!(?interfaces, "searching for network coordinators");
    let id = rand::random::<u16>() | 1;
    let questions: Vec<_> = SERVICES.iter().map(|s| (*s, 12u16)).collect();
    let packet = query(id, &questions);
    if !send_query(&socket, &packet, &interfaces).await {
        return None;
    }
    let mut records = Records::default();
    let mut buffer = vec![0u8; 9000];
    let mut packets = 0;
    let mut resent = false;
    let mut deadline = Instant::now() + ANSWER_WINDOW;
    let mut followed = false;
    loop {
        // A second copy covers a lost query on Wi-Fi.
        let wake = if resent {
            deadline
        } else {
            deadline.min(Instant::now() + Duration::from_millis(250))
        };
        match timeout_at(wake, socket.recv_from(&mut buffer)).await {
            Ok(Ok((length, _))) => {
                packets += 1;
                let _ = records.add(&buffer[..length]);
                if packets >= PACKETS {
                    break;
                }
            }
            Ok(Err(_)) => break,
            Err(_) if !resent => {
                resent = true;
                send_query(&socket, &packet, &interfaces).await;
            }
            Err(_) => {
                let missing = records.missing();
                if followed || missing.is_empty() {
                    break;
                }
                followed = true;
                let questions: Vec<_> = missing.iter().map(|(n, k)| (n.as_str(), *k)).collect();
                send_query(&socket, &query(id, &questions), &interfaces).await;
                deadline = Instant::now() + FOLLOW_UP_WINDOW;
            }
        }
    }
    let mut found = records.found();
    // SMLIGHT devices name their model and chips on their information page.
    let pages = found.iter().map(|f| {
        let host = f
            .host
            .clone()
            .filter(|_| f.vendor.as_deref() == Some("SMLIGHT"));
        async move {
            match host {
                Some(host) => information(&host, 80, host_stack).await,
                None => None,
            }
        }
    });
    let pages = futures_util::future::join_all(pages).await;
    for (f, page) in found.iter_mut().zip(pages) {
        if let Some(page) = page {
            f.name = page.name;
            f.model = page.model;
            f.backend = page.backend;
            f.chips = page.chips;
            f.radios = page.radios;
            // The MAC address recognizes a configured coordinator found at another address.
            f.mac = page.mac;
        }
    }
    Some(found)
}

/// Sends `packet` to the multicast DNS group once from each of `interfaces`, or once from the
/// system's default multicast interface when the list is empty. Returns whether any copy left.
async fn send_query(socket: &UdpSocket, packet: &[u8], interfaces: &[Ipv4Addr]) -> bool {
    if interfaces.is_empty() {
        return socket.send_to(packet, MDNS).await.is_ok();
    }
    let mut sent = false;
    for interface in interfaces {
        if let Err(error) = socket2::SockRef::from(socket).set_multicast_if_v4(interface) {
            tracing::debug!(%interface, %error, "multicast interface not usable");
            continue;
        }
        sent |= socket.send_to(packet, MDNS).await.is_ok();
    }
    sent
}

/// IPv4 addresses of the interfaces that are up and multicast-capable, loopback excluded, at
/// most `INTERFACES`. The system's default multicast interface alone can miss the LAN: on
/// Windows with WSL, Hyper-V or Docker it is often the virtual switch.
#[cfg(unix)]
fn multicast_interfaces() -> std::io::Result<Vec<Ipv4Addr>> {
    let mut list: *mut libc::ifaddrs = std::ptr::null_mut();
    if unsafe { libc::getifaddrs(&mut list) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    let mut found = Vec::new();
    let mut entry = list;
    while !entry.is_null() && found.len() < INTERFACES {
        // SAFETY: getifaddrs returned a valid list, freed only below.
        let current = unsafe { &*entry };
        let flags = current.ifa_flags as libc::c_int;
        let usable = flags & libc::IFF_UP != 0
            && flags & libc::IFF_MULTICAST != 0
            && flags & libc::IFF_LOOPBACK == 0;
        if usable
            && !current.ifa_addr.is_null()
            && libc::c_int::from(unsafe { (*current.ifa_addr).sa_family }) == libc::AF_INET
        {
            // SAFETY: an AF_INET address is a sockaddr_in.
            let address = unsafe { &*(current.ifa_addr as *const libc::sockaddr_in) };
            let ip = Ipv4Addr::from(u32::from_be(address.sin_addr.s_addr));
            if !found.contains(&ip) {
                found.push(ip);
            }
        }
        entry = current.ifa_next;
    }
    unsafe { libc::freeifaddrs(list) };
    Ok(found)
}

#[cfg(windows)]
fn multicast_interfaces() -> std::io::Result<Vec<Ipv4Addr>> {
    use windows_sys::Win32::{
        Foundation::{ERROR_BUFFER_OVERFLOW, ERROR_SUCCESS},
        NetworkManagement::{
            IpHelper::{
                GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST,
                GetAdaptersAddresses, IF_TYPE_SOFTWARE_LOOPBACK, IP_ADAPTER_ADDRESSES_LH,
                IP_ADAPTER_NO_MULTICAST,
            },
            Ndis::IfOperStatusUp,
        },
        Networking::WinSock::{AF_INET, SOCKADDR_IN},
    };
    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    // u64 elements keep the adapter records aligned; the size is counted in bytes.
    let mut buffer = vec![0u64; 2048];
    let mut result = ERROR_BUFFER_OVERFLOW;
    for _ in 0..3 {
        let mut size = (buffer.len() * 8) as u32;
        // SAFETY: the buffer holds `size` writable bytes for the adapter list.
        result = unsafe {
            GetAdaptersAddresses(
                u32::from(AF_INET),
                flags,
                std::ptr::null(),
                buffer.as_mut_ptr().cast(),
                &mut size,
            )
        };
        if result != ERROR_BUFFER_OVERFLOW {
            break;
        }
        buffer = vec![0u64; (size as usize).div_ceil(8)];
    }
    if result != ERROR_SUCCESS {
        return Err(std::io::Error::from_raw_os_error(result as i32));
    }
    let mut found = Vec::new();
    let mut adapter = buffer.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
    while !adapter.is_null() && found.len() < INTERFACES {
        // SAFETY: GetAdaptersAddresses filled the buffer with a linked list of adapters.
        let current = unsafe { &*adapter };
        let no_multicast = unsafe { current.Anonymous2.Flags } & IP_ADAPTER_NO_MULTICAST != 0;
        if current.OperStatus == IfOperStatusUp
            && current.IfType != IF_TYPE_SOFTWARE_LOOPBACK
            && !no_multicast
        {
            let mut unicast = current.FirstUnicastAddress;
            while !unicast.is_null() {
                let address = unsafe { &*unicast }.Address;
                if !address.lpSockaddr.is_null()
                    && unsafe { (*address.lpSockaddr).sa_family } == AF_INET
                {
                    // SAFETY: an AF_INET address is a SOCKADDR_IN.
                    let ip = unsafe {
                        (*address.lpSockaddr.cast::<SOCKADDR_IN>())
                            .sin_addr
                            .S_un
                            .S_addr
                    };
                    let ip = Ipv4Addr::from(u32::from_be(ip));
                    if !found.contains(&ip) && found.len() < INTERFACES {
                        found.push(ip);
                    }
                }
                unicast = unsafe { &*unicast }.Next;
            }
        }
        adapter = current.Next;
    }
    Ok(found)
}

// USB serial ports. Stable /dev/serial/by-id paths are preferred; USB descriptors come from
// sysfs, or from the by-id name where sysfs is not available. Windows lists its COM ports
// with their USB descriptors from the configuration manager.

#[cfg(not(windows))]
fn usb_ports() -> std::io::Result<Option<Vec<Found>>> {
    Ok(serial_ports(Path::new("/dev"), Path::new("/sys")))
}

#[cfg(windows)]
fn usb_ports() -> std::io::Result<Option<Vec<Found>>> {
    #[cfg(feature = "radio-serial")]
    {
        let ports = crate::com_ports::com_ports(FOUND)?;
        Ok(Some(
            ports
                .into_iter()
                .filter_map(|port| {
                    let path = crate::transport::windows_port(&port.name)?;
                    let manufacturer = port.manufacturer.as_deref().and_then(text);
                    let product = port.product.as_deref().and_then(text);
                    let usb_id = format!("{:04x}:{:04x}", port.vid, port.pid);
                    if modem(Some(&usb_id)) {
                        return None;
                    }
                    let description = [manufacturer.as_deref(), product.as_deref()]
                        .into_iter()
                        .flatten()
                        .collect::<Vec<_>>()
                        .join(" ");
                    Some(Found {
                        connection: "serial",
                        source: "usb",
                        name: product.clone().unwrap_or_default(),
                        backend: usb_backend(Some(&usb_id), &description),
                        vendor: manufacturer,
                        model: product,
                        path: Some(path),
                        usb_id: Some(usb_id),
                        serial_number: port.serial_number.as_deref().and_then(text),
                        ..Found::default()
                    })
                })
                .collect(),
        ))
    }
    #[cfg(not(feature = "radio-serial"))]
    Ok(None)
}

/// Lists USB serial ports under `dev`, described from `sys`. Returns `None` off Linux.
pub fn serial_ports(dev: &Path, sys: &Path) -> Option<Vec<Found>> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    let mut by_tty: BTreeMap<String, PathBuf> = BTreeMap::new();
    if let Ok(entries) = std::fs::read_dir(dev.join("serial/by-id")) {
        for entry in entries.flatten().take(FOUND) {
            let path = entry.path();
            let Ok(target) = std::fs::read_link(&path) else {
                continue;
            };
            let Some(tty) = target.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            // Prefer the first interface of a multi-interface device.
            let keep = by_tty.get(tty).is_none_or(|old| path < *old);
            if keep {
                by_tty.insert(tty.to_owned(), path);
            }
        }
    }
    let mut ttys = BTreeSet::new();
    if let Ok(entries) = std::fs::read_dir(dev) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if name.starts_with("ttyUSB") || name.starts_with("ttyACM") {
                ttys.insert(name.to_owned());
                if ttys.len() >= FOUND {
                    break;
                }
            }
        }
    }
    let mut found = vec![];
    for tty in ttys {
        let by_id = by_tty.get(&tty);
        let mut port = usb_descriptor(sys, &tty).unwrap_or_default();
        if modem(port.usb_id.as_deref()) {
            continue;
        }
        if port.product.is_none()
            && let Some(name) = by_id.and_then(|p| p.file_name()).and_then(|n| n.to_str())
        {
            port.product = by_id_product(name);
        }
        let description = [port.manufacturer.as_deref(), port.product.as_deref()]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" ");
        found.push(Found {
            connection: "serial",
            source: "usb",
            name: port.product.clone().unwrap_or_default(),
            backend: usb_backend(port.usb_id.as_deref(), &description),
            vendor: port.manufacturer,
            model: port.product,
            path: Some(
                by_id
                    .unwrap_or(&dev.join(&tty))
                    .to_string_lossy()
                    .into_owned(),
            ),
            usb_id: port.usb_id,
            serial_number: port.serial,
            ..Found::default()
        });
    }
    Some(found)
}

/// Whether a USB serial device is an LTE modem's port, by its vendor.
fn modem(usb_id: Option<&str>) -> bool {
    usb_id.is_some_and(|id| MODEMS.iter().any(|m| id.starts_with(m)))
}

#[derive(Default)]
struct UsbPort {
    manufacturer: Option<String>,
    product: Option<String>,
    serial: Option<String>,
    usb_id: Option<String>,
}

fn usb_descriptor(sys: &Path, tty: &str) -> Option<UsbPort> {
    let mut device = std::fs::canonicalize(sys.join("class/tty").join(tty).join("device")).ok()?;
    for _ in 0..4 {
        if device.join("idVendor").exists() {
            let read = |file: &str| {
                std::fs::read(device.join(file))
                    .ok()
                    .and_then(|v| text(&String::from_utf8_lossy(v.get(..256).unwrap_or(&v))))
            };
            let usb_id = read("idVendor")
                .zip(read("idProduct"))
                .map(|(v, p)| format!("{v}:{p}").to_ascii_lowercase());
            return Some(UsbPort {
                manufacturer: read("manufacturer"),
                product: read("product"),
                serial: read("serial"),
                usb_id,
            });
        }
        device = device.parent()?.to_path_buf();
    }
    None
}

/// The product part of a udev by-id name such as `usb-Vendor_Product_Serial-if00-port0`.
fn by_id_product(name: &str) -> Option<String> {
    let name = name.strip_prefix("usb-")?;
    let name = match name.rfind("-if") {
        Some(at) => &name[..at],
        None => name,
    };
    let (product, _serial) = name.rsplit_once('_').unwrap_or((name, ""));
    // Vendors often repeat their name in the product string.
    let mut words: Vec<&str> = product.split('_').filter(|w| !w.is_empty()).collect();
    words.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    text(&words.join(" "))
}

/// Suggested driver for well-known USB coordinators by USB id and descriptor text.
fn usb_backend(usb_id: Option<&str>, description: &str) -> Option<&'static str> {
    let d = description.to_ascii_lowercase();
    let has = |words: &[&str]| words.iter().all(|w| d.contains(w));
    match usb_id {
        Some("1cf1:0030") => return Some("deconz"),
        Some("1a86:55d4") if has(&["sonoff"]) => return Some("ember"),
        Some("10c4:8a2a") => return Some("ember"),
        _ => {}
    }
    if has(&["conbee"]) {
        Some("deconz")
    } else if has(&["slzb-07p"]) {
        // SLZB-07p7 and SLZB-07p10 carry TI chips; the other SLZB-07 models EFR32.
        Some("znp")
    } else if has(&["slzb-07"])
        || has(&["sonoff", "dongle", "max"])
        || has(&["sonoff", "dongle", "lite"])
        || has(&["sonoff", "plus", "v2"])
    {
        Some("ember")
    } else if has(&["sonoff", "plus"]) {
        Some("znp")
    } else if d.contains("efr32") || d.contains("mg21") || d.contains("mg24") {
        Some("ember")
    } else if d.contains("cc2652")
        || d.contains("cc2674")
        || d.contains("cc1352")
        || d.contains("cc2531")
    {
        Some("znp")
    } else {
        None
    }
}

/// Network endpoints and serial paths already used by configured radios.
struct Used {
    endpoints: BTreeSet<(String, u16)>,
    paths: BTreeSet<PathBuf>,
}

impl Used {
    fn new(transports: &[String]) -> Self {
        let mut used = Self {
            endpoints: BTreeSet::new(),
            paths: BTreeSet::new(),
        };
        for transport in transports {
            if let Some(path) = transport.strip_prefix("serial:") {
                used.paths.insert(PathBuf::from(path));
                if let Ok(real) = std::fs::canonicalize(path) {
                    used.paths.insert(real);
                }
                #[cfg(windows)]
                if let Some(name) = crate::transport::windows_port(path) {
                    used.paths.insert(PathBuf::from(name));
                }
            } else if let Some(rest) = transport
                .strip_prefix("tcp:")
                .or_else(|| transport.strip_prefix("tls:"))
                && let Some((host, port)) = rest.rsplit_once(':')
                && let Ok(port) = port.parse()
            {
                let host = host
                    .trim_start_matches('[')
                    .trim_end_matches(']')
                    .trim_end_matches('.');
                used.endpoints.insert((host.to_ascii_lowercase(), port));
            }
        }
        used
    }

    fn contains(&self, found: &Found) -> bool {
        if let Some(path) = &found.path {
            let path = PathBuf::from(path);
            return self.paths.contains(&path)
                || std::fs::canonicalize(&path).is_ok_and(|real| self.paths.contains(&real));
        }
        let port = found.port.unwrap_or(DEFAULT_PORT);
        [&found.host, &found.host_name]
            .into_iter()
            .flatten()
            .any(|host| self.endpoints.contains(&(host.to_ascii_lowercase(), port)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multicast_interfaces_include_the_default_route_and_leave_out_loopback() {
        let interfaces = multicast_interfaces().expect("list the interfaces");
        // Connecting a UDP socket chooses the default route's source address without sending.
        let route = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).unwrap();
        route.connect((Ipv4Addr::new(192, 0, 2, 1), 9)).unwrap();
        let IpAddr::V4(source) = route.local_addr().unwrap().ip() else {
            panic!("an IPv4 socket has an IPv4 address");
        };
        assert!(
            interfaces.contains(&source),
            "{source} not in {interfaces:?}"
        );
        assert!(
            interfaces.iter().all(|ip| !ip.is_loopback()),
            "{interfaces:?}"
        );
        assert!(interfaces.len() <= INTERFACES);
    }

    fn answer(records: &[(&str, u16, Vec<u8>)]) -> Vec<u8> {
        let mut out = vec![0, 0, 0x84, 0, 0, 0];
        out.extend_from_slice(&(records.len() as u16).to_be_bytes());
        out.extend_from_slice(&[0, 0, 0, 0]);
        for (name, kind, data) in records {
            put_name(&mut out, name);
            out.extend_from_slice(&kind.to_be_bytes());
            out.extend_from_slice(&[0, 1, 0, 0, 0, 120]);
            out.extend_from_slice(&(data.len() as u16).to_be_bytes());
            out.extend_from_slice(data);
        }
        out
    }
    fn name(value: &str) -> Vec<u8> {
        let mut out = vec![];
        put_name(&mut out, value);
        out
    }

    #[test]
    fn announcements_become_suggested_coordinators() {
        let mut srv = vec![0, 0, 0, 0, 0x1a, 0xee];
        srv.extend(name("zigbee-gw.local"));
        let txt: Vec<u8> = [
            b"radio_type=ezsp".as_slice(),
            b"serial_number=abc",
            b"name=Attic\x07 hub",
        ]
        .iter()
        .flat_map(|e| std::iter::once(e.len() as u8).chain(e.iter().copied()))
        .collect();
        let packet = answer(&[
            (
                "_zigbee-coordinator._tcp.local",
                12,
                name("Attic._zigbee-coordinator._tcp.local"),
            ),
            ("Attic._zigbee-coordinator._tcp.local", 33, srv),
            ("Attic._zigbee-coordinator._tcp.local", 16, txt),
            ("zigbee-gw.local", 1, vec![192, 0, 2, 7]),
            (
                "_printer._tcp.local",
                12,
                name("Office._printer._tcp.local"),
            ),
        ]);
        let mut records = Records::default();
        records.add(&packet).unwrap();
        assert!(records.missing().is_empty());
        let found = records.found();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name, "Attic hub");
        assert_eq!(found[0].backend, Some("ember"));
        assert_eq!(found[0].host.as_deref(), Some("192.0.2.7"));
        assert_eq!(found[0].port, Some(6894));
        assert_eq!(found[0].serial_number.as_deref(), Some("abc"));
    }

    #[test]
    fn missing_records_are_asked_for_and_compression_loops_rejected() {
        let packet = answer(&[(
            "_slzb-06._tcp.local",
            12,
            name("slzb-06m._slzb-06._tcp.local"),
        )]);
        let mut records = Records::default();
        records.add(&packet).unwrap();
        assert_eq!(
            records.missing(),
            vec![("slzb-06m._slzb-06._tcp.local".to_owned(), 33)]
        );
        assert!(records.found().is_empty());
        let mut looped = vec![0u8; 12];
        looped[5] = 1;
        looped.extend_from_slice(&[0xc0, 12]);
        assert!(Records::default().add(&looped).is_none());
    }

    #[test]
    fn information_pages_report_the_adapters_mac_address() {
        let page_with = |mac: &str| {
            page(
                format!(
                    r#"{{"Info":{{"model":"SLZB-Ultima3","MAC":"{mac}","zb_hw":"CC2674P10"}}}}"#
                )
                .as_bytes(),
                false,
            )
            .unwrap()
            .mac
        };
        assert_eq!(
            page_with("58:E6:C5:12:34:56").as_deref(),
            Some("58:e6:c5:12:34:56")
        );
        assert_eq!(
            page_with("58-e6-c5-12-34-56").as_deref(),
            Some("58:e6:c5:12:34:56")
        );
        for invalid in ["58:E6:C5:12:34", "58:E6:C5:12:34:5G", "", "58E6C5123456"] {
            assert_eq!(page_with(invalid), None, "{invalid}");
        }
    }

    #[test]
    fn found_coordinators_are_recognized_by_connection_mac_address_or_usb_identity() {
        let id = |n: u128| uuid::Uuid::from_u128(n);
        let configured = [
            Configured {
                id: id(1),
                name: "Kitchen".into(),
                transports: vec!["tcp:192.0.2.10:6638".into()],
                mac: None,
                usb: None,
            },
            // Moved: its recorded address no longer answers.
            Configured {
                id: id(2),
                name: "Ultima".into(),
                transports: vec!["tcp:100.64.0.9:7638".into(), "tcp:100.64.0.9:6638".into()],
                mac: Some("58:e6:c5:12:34:56".into()),
                usb: None,
            },
            Configured {
                id: id(3),
                name: "Stick".into(),
                transports: vec!["serial:COM4".into()],
                mac: None,
                usb: Some("10c4:ea60/0123456789abcdef0123456789abcdef".into()),
            },
            Configured {
                id: id(4),
                name: "Attic".into(),
                transports: vec!["tcp:attic.lan:6638".into()],
                mac: None,
                usb: None,
            },
        ];
        let network = |host: &str, mac: Option<&str>| Found {
            connection: "network",
            source: "network",
            host: Some(host.into()),
            port: Some(6638),
            mac: mac.map(Into::into),
            ..Found::default()
        };
        let usb = |path: &str, serial: Option<&str>| Found {
            connection: "serial",
            source: "usb",
            path: Some(path.into()),
            usb_id: Some("10c4:ea60".into()),
            serial_number: serial.map(Into::into),
            ..Found::default()
        };
        // The Attic coordinator's page, read at its configured address, reports this MAC.
        let macs = BTreeMap::from([("00:11:22:33:44:55".to_owned(), 3)]);
        let (fresh, added) = separate(
            vec![
                network("192.0.2.10", None),
                network("192.168.1.74", Some("58:e6:c5:12:34:56")),
                network("192.168.1.80", Some("00:11:22:33:44:55")),
                network("192.168.1.81", Some("00:11:22:33:44:66")),
                usb("COM9", Some("0123456789ABCDEF0123456789ABCDEF")),
                usb("COM5", Some("fedcba9876543210fedcba9876543210")),
                usb("COM6", None),
            ],
            &configured,
            &macs,
        );
        let matched: Vec<_> = added
            .iter()
            .map(|a| {
                (
                    a.found.host.clone().or(a.found.path.clone()).unwrap(),
                    a.coordinator_id,
                )
            })
            .collect();
        assert_eq!(
            matched,
            [
                ("192.0.2.10".to_owned(), id(1)),
                ("192.168.1.74".to_owned(), id(2)),
                ("192.168.1.80".to_owned(), id(4)),
                ("COM9".to_owned(), id(3)),
            ]
        );
        assert_eq!(added[1].coordinator_name, "Ultima");
        let new: Vec<_> = fresh
            .iter()
            .map(|f| f.host.clone().or(f.path.clone()).unwrap())
            .collect();
        assert_eq!(new, ["192.168.1.81", "COM5", "COM6"]);
        assert_eq!(usb_identity(&usb("COM6", None)), None);
        assert!(valid_usb("10c4:ea60/0123456789abcdef0123456789abcdef"));
        assert!(!valid_usb("10C4:EA60/1"));
        assert!(!valid_usb("10c4:ea60/with space"));
        assert!(!valid_usb("10c4:ea60/"));
    }

    #[test]
    fn information_pages_and_http_framing() {
        let body = br#"{"Info":{"model":"SLZB-Ultima3","hostname":"SLZB-Ultima3","radios":[{"zb_hw":"EFR32MG24"},{"zb_hw":"CC2674P10"},{"zb_hw":"EFR32ZG23"}]}}"#;
        let mut chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n".to_vec();
        chunked.extend(format!("{:x}\r\n", 20).as_bytes());
        chunked.extend(&body[..20]);
        chunked.extend(format!("\r\n{:x}\r\n", body.len() - 20).as_bytes());
        chunked.extend(&body[20..]);
        chunked.extend(b"\r\n0\r\n\r\n");
        assert_eq!(http_body(&chunked).unwrap(), body);
        assert!(http_body(b"HTTP/1.1 404 Not Found\r\n\r\n{}").is_none());
        // A response is read to its length or last chunk, without waiting for the adapter to
        // close the connection (SLZB-OS 3.4.5 keeps it open).
        assert!(complete(&chunked));
        assert!(!complete(&chunked[..chunked.len() - 3]));
        let sized = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n";
        assert!(!complete(sized));
        assert!(!complete(&[sized.as_slice(), b"{"].concat()));
        assert!(complete(&[sized.as_slice(), b"{}"].concat()));
        assert!(!complete(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n"));
        assert!(
            !complete(b"HTTP/1.1 200 OK\r\n\r\n{}"),
            "no length: read to the close"
        );
        // Without firmware reports each chip suggests its usual coordinator driver.
        let found = page(body, false).unwrap();
        assert_eq!(found.chips, ["EFR32MG24", "CC2674P10"]);
        assert_eq!(found.radios[0].backend, Some("ember"));
        assert_eq!(found.radios[1].backend, Some("znp"));
        assert_eq!(found.backend, None, "two radios suggest no single driver");
        // SLZB-OS v3.4.2 reports each radio's firmware type; the Z-Wave chip reports type 0.
        let reported = br#"{"Info":{"model":"SLZB-Ultima3","radios":[{"chip_index":0,"zb_hw":"EFR32MG24","zb_type":1},{"chip_index":1,"zb_hw":"CC2674P10","zb_type":2},{"chip_index":2,"zb_hw":"EFR32ZG23","zb_type":0}]}}"#;
        let found = page(reported, true).unwrap();
        assert_eq!(found.chips, ["EFR32MG24", "CC2674P10"]);
        assert_eq!(found.radios[0].firmware, Some(Firmware::Router));
        assert_eq!(
            found.radios[0].backend, None,
            "router firmware forms no network"
        );
        assert_eq!(found.radios[1].firmware, Some(Firmware::ThreadRcp));
        assert_eq!(found.radios[1].backend, Some("zhs"));
        assert_eq!(
            serde_json::to_value(&found.radios[1]).unwrap(),
            serde_json::json!({"chip":"CC2674P10","firmware":"thread_rcp","backend":"zhs"})
        );
        // With ZigbeeHostStack off no driver fits a Thread RCP; a coordinator keeps its family's.
        let off = page(reported, false).unwrap();
        assert_eq!(off.radios[1].backend, None);
        let single = br#"{"Info":{"model":"SLZB-06P10","zb_hw":"CC2674P10","zb_type":0}}"#;
        let found = page(single, false).unwrap();
        assert_eq!(found.radios[0].firmware, Some(Firmware::Coordinator));
        assert_eq!(found.backend, Some("znp"));
        // A Z-Wave mode, a border router on the adapter and malformed pages.
        let modes = br#"{"Info":{"model":"SLZB-Ultima3","radios":[{"zb_hw":"EFR32MG24","zb_type":8},{"zb_hw":"CC2674P10","zb_type":6}]}}"#;
        let found = page(modes, true).unwrap();
        assert_eq!(found.chips, ["EFR32MG24"]);
        assert_eq!(found.radios[0].firmware, Some(Firmware::ThreadBorderRouter));
        assert_eq!(found.backend, None);
        assert!(page(br#"{"Info":{"radios":[]}}"#, true).is_none());
        assert!(page(b"<html>", true).is_none());
        assert_eq!(chip_backend("EFR32MG24"), Some("ember"));
        assert_eq!(chip_backend("CC2674P10"), Some("znp"));
        assert_eq!(address("100.64.0.68"), Some(("100.64.0.68".into(), 80)));
        assert_eq!(address("slzb.lan:8080"), Some(("slzb.lan".into(), 8080)));
        assert_eq!(address("[fd00::1]:80"), Some(("fd00::1".into(), 80)));
        assert_eq!(address("bad host/../x"), None);
    }

    #[tokio::test]
    async fn an_information_page_is_read_from_an_adapter_that_keeps_the_connection_open() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = [0u8; 512];
            let _ = stream.read(&mut request).await;
            let body = br#"{"Info":{"model":"SLZB-Ultima3","MAC":"58:E6:C5:12:34:56","radios":[{"chip_index":0,"zb_hw":"EFR32MG24","zb_type":4},{"chip_index":1,"zb_hw":"CC2674P10","zb_type":0}]}}"#;
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(head.as_bytes()).await.unwrap();
            stream.write_all(body).await.unwrap();
            // SLZB-OS 3.4.5 keeps the connection open after its answer.
            let _open = stream;
            std::future::pending::<()>().await;
        });
        let started = Instant::now();
        let found = information("127.0.0.1", port, false).await.unwrap();
        assert!(started.elapsed() < HTTP_TIMEOUT, "{:?}", started.elapsed());
        assert_eq!(found.model.as_deref(), Some("SLZB-Ultima3"));
        assert_eq!(found.chips, ["EFR32MG24", "CC2674P10"]);
        assert_eq!(found.radios[1].firmware, Some(Firmware::Coordinator));
    }

    #[test]
    fn slzb_07_models_take_the_driver_of_their_chip() {
        let cp2102n = Some("10c4:ea60");
        for (product, backend) in [
            ("SMLIGHT SLZB-07", Some("ember")),
            ("SMLIGHT SLZB-07Mg24", Some("ember")),
            ("SMLIGHT SLZB-07Mg26", Some("ember")),
            ("SMLIGHT SLZB-07p7", Some("znp")),
            ("SMLIGHT SLZB-07p10", Some("znp")),
            ("CP2102N USB to UART Bridge Controller", None),
        ] {
            assert_eq!(usb_backend(cp2102n, product), backend, "{product}");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn usb_ports_use_stable_paths_and_descriptors() {
        let root = tempfile::tempdir().unwrap();
        let (dev, sys) = (root.path().join("dev"), root.path().join("sys"));
        std::fs::create_dir_all(dev.join("serial/by-id")).unwrap();
        for tty in ["ttyUSB0", "ttyACM0", "ttyS0"] {
            std::fs::write(dev.join(tty), b"").unwrap();
        }
        std::os::unix::fs::symlink(
            "../../ttyUSB0",
            dev.join("serial/by-id/usb-SMLIGHT_SMLIGHT_SLZB-07Mg24_0123-if00-port0"),
        )
        .unwrap();
        let usb = sys.join("devices/usb1/1-1");
        std::fs::create_dir_all(usb.join("1-1:1.0/ttyACM0")).unwrap();
        for (file, value) in [
            ("idVendor", "1cf1\n"),
            ("idProduct", "0030\n"),
            ("manufacturer", "dresden elektronik"),
            ("product", "ConBee II"),
            ("serial", "DE1"),
        ] {
            std::fs::write(usb.join(file), value).unwrap();
        }
        std::fs::create_dir_all(sys.join("class/tty/ttyACM0")).unwrap();
        std::os::unix::fs::symlink(
            usb.join("1-1:1.0/ttyACM0"),
            sys.join("class/tty/ttyACM0/device"),
        )
        .unwrap();
        // The SMHUB's LTE modem: a SIMCom device, never listed.
        std::fs::write(dev.join("ttyUSB2"), b"").unwrap();
        let modem = sys.join("devices/usb1/1-2");
        std::fs::create_dir_all(modem.join("1-2:1.2/ttyUSB2")).unwrap();
        for (file, value) in [
            ("idVendor", "1e0e\n"),
            ("idProduct", "9011\n"),
            ("product", "SimTech, Incorporated"),
        ] {
            std::fs::write(modem.join(file), value).unwrap();
        }
        std::fs::create_dir_all(sys.join("class/tty/ttyUSB2")).unwrap();
        std::os::unix::fs::symlink(
            modem.join("1-2:1.2/ttyUSB2"),
            sys.join("class/tty/ttyUSB2/device"),
        )
        .unwrap();
        let ports = serial_ports(&dev, &sys).unwrap();
        assert_eq!(ports.len(), 2);
        assert_eq!(ports[0].usb_id.as_deref(), Some("1cf1:0030"));
        assert_eq!(ports[0].backend, Some("deconz"));
        assert_eq!(
            ports[0].path.as_deref(),
            Some(dev.join("ttyACM0").to_str().unwrap())
        );
        assert_eq!(ports[1].model.as_deref(), Some("SMLIGHT SLZB-07Mg24"));
        assert_eq!(ports[1].backend, Some("ember"));
        assert!(
            ports[1]
                .path
                .as_deref()
                .unwrap()
                .ends_with("by-id/usb-SMLIGHT_SMLIGHT_SLZB-07Mg24_0123-if00-port0")
        );
        let used = Used::new(&[
            format!("serial:{}", dev.join("ttyUSB0").display()),
            "tcp:192.0.2.7:6638".into(),
        ]);
        assert!(used.contains(&ports[1]));
        assert!(!used.contains(&ports[0]));
        assert!(used.contains(&Found {
            host: Some("192.0.2.7".into()),
            port: Some(6638),
            ..Found::default()
        }));
    }

    #[test]
    fn found_coordinators_name_the_preset_of_the_model_they_report() {
        let ultima = Found {
            connection: "network",
            model: Some("SLZB-Ultima3".into()),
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
        };
        let model = preset(&ultima).unwrap();
        assert_eq!(model.id, "smlight-slzb-ultima3");
        // Each radio of the preset with what the adapter reports for its chip.
        let reported = reports(&ultima, &model.radios);
        assert_eq!(model.radios[0].soc, "CC2674P10");
        assert_eq!(reported[0].unwrap().firmware, Some(Firmware::Coordinator));
        assert_eq!(reported[1].unwrap().firmware, Some(Firmware::ThreadRcp));
        // A model whose chips differ from the preset's is another device.
        let other = Found {
            chips: vec!["CC2652P".into()],
            ..ultima.clone()
        };
        assert!(preset(&other).is_none());
        // A USB product names its vendor too; the longest preset name it contains wins.
        let stick = Found {
            connection: "serial",
            model: Some("SMLIGHT SLZB-07Mg24".into()),
            path: Some("/dev/ttyUSB0".into()),
            ..Found::default()
        };
        assert_eq!(preset(&stick).unwrap().id, "smlight-slzb-07mg24");
        assert_eq!(stick.key(), "/dev/ttyUSB0");
        assert_eq!(ultima.key(), "192.0.2.4:6638");
        // The name a person can change is never matched.
        let renamed = Found {
            name: "SLZB-Ultima3".into(),
            model: None,
            ..ultima
        };
        assert!(preset(&renamed).is_none());
    }

    #[test]
    fn an_smhub_lists_its_zigbee_radios_but_not_its_z_wave_chip_console_or_bluetooth() {
        use crate::serial_ports::{Role, Slot};
        let slots = || {
            vec![
                Slot {
                    port: "/dev/ttyS1".into(),
                    title: "SMHUB radio 1",
                    chip: Some("TI CC2652P"),
                    add_on: false,
                },
                Slot {
                    port: "/dev/ttyS2".into(),
                    title: "SMHUB radio 2",
                    chip: Some("Silicon Labs EFR32MG21"),
                    add_on: false,
                },
                Slot {
                    port: "/dev/ttyS3".into(),
                    title: "SMHUB add-on radio",
                    chip: None,
                    add_on: true,
                },
            ]
        };
        let ports = [Role::Port, Role::Port, Role::Port];
        let listed = slot_radios(slots(), &ports, Some(false));
        assert_eq!(
            listed
                .iter()
                .map(|f| (f.name.as_str(), f.path.as_deref(), f.backend, f.source))
                .collect::<Vec<_>>(),
            [
                ("SMHUB radio 1", Some("/dev/ttyS1"), Some("znp"), "board"),
                ("SMHUB radio 2", Some("/dev/ttyS2"), Some("ember"), "board"),
            ]
        );
        assert_eq!(listed[0].chips, ["TI CC2652P"]);
        // A fitted add-on radio of a model without chips is listed, of unknown kind.
        let fitted = slot_radios(slots(), &ports, Some(true));
        assert_eq!(fitted[2].name, "SMHUB add-on radio");
        assert_eq!(fitted[2].backend, None);
        // Where nobody can tell whether one is fitted, it is left out.
        assert_eq!(slot_radios(slots(), &ports, None).len(), 2);
        // The Z-Wave add-on of an SMHUB Essential, a console and a Bluetooth chip never are.
        let mut zwave = slots();
        zwave[2].chip = Some("Silicon Labs ZG23 (Z-Wave)");
        assert_eq!(slot_radios(zwave, &ports, Some(true)).len(), 2);
        let roles = [Role::Console, Role::Bluetooth, Role::Absent];
        assert!(slot_radios(slots(), &roles, Some(true)).is_empty());
    }
}
