#[path = "fixtures/color.rs"]
mod color_fixture;
#[path = "fixtures/lifecycle.rs"]
mod lifecycle_fixture;
#[path = "fixtures/scenes.rs"]
mod scene_fixture;
// Independent TI MT coordinator protocol fixture; no physical RF simulation claim.
#[path = "fixtures/button.rs"]
mod button_fixture;
#[path = "fixtures/green_power.rs"]
mod green_power_fixture;
#[path = "fixtures/ota_reactive.rs"]
mod ota_fixture;
#[path = "fixtures/reporting.rs"]
mod reporting_fixture;
#[path = "fixtures/sleepy_ota.rs"]
mod sleepy_ota;
#[path = "fixtures/sleepy_parent.rs"]
mod sleepy_parent;
#[path = "fixtures/touchlink.rs"]
mod touchlink_fixture;
#[path = "fixtures/znp_backup.rs"]
mod znp_backup;
#[path = "fixtures/znp_nv.rs"]
mod znp_nv;
use anyhow::{Result, bail};
use clap::Parser;
use std::{collections::BTreeMap, net::SocketAddr, sync::Arc};
use tokio::{
    io::AsyncWriteExt,
    net::{TcpListener, TcpStream},
    sync::Mutex,
};
use zeesm::backends::znp_wire::{self as wire, AF, AREQ, Frame, SREQ, SRSP, SYS, UTIL, ZDO};
#[derive(Parser)]
struct Cli {
    /// Channel-change behavior: follow the request, refuse it, or accept it without moving.
    #[arg(long, default_value="normal", value_parser=["normal","reject","ignore"])]
    channel_mode: String,
    /// Energy scan addressed to the coordinator: report it or refuse it.
    #[arg(long, default_value="normal", value_parser=["normal","reject"])]
    scan_mode: String,
    #[arg(long,default_value="normal",value_parser=["normal","reject","mismatch","duplicate","truncated","recall-mismatch"])]
    scene_response_mode: String,
    #[arg(long)]
    color_capabilities: Option<u16>,
    #[arg(long, default_value="normal", value_parser=["normal", "unsupported", "missing", "wrong-type", "invalid-range"])]
    color_metadata_mode: String,
    #[arg(long, default_value = "normal")]
    color_command_mode: String,
    #[arg(long)]
    pairing_audit: Option<std::path::PathBuf>,
    #[arg(long, default_value="normal",value_parser=["normal","reject","drop"])]
    leave_response: String,
    #[arg(long)]
    leave_audit: Option<std::path::PathBuf>,
    /// After an accepted leave request without rejoin, report the departure like Z-Stack.
    #[arg(long)]
    leave_indication: bool,
    /// Leave the Basic reads of every interview after the first unanswered. An interview
    /// starts with its active-endpoint request.
    #[arg(long)]
    drop_reinterview_identity: bool,
    /// Leave the join interview's Basic reads unanswered (incomplete interview).
    #[arg(long)]
    drop_join_identity: bool,
    /// The device's Basic identity strings: the fixture's own; KAJPLATS-like lengths (a
    /// 14-character manufacturer name, a 27-character model identifier, an 8-character
    /// software build and date code) with an application version; or every string at its ZCL
    /// maximum (32 characters for manufacturer and model, 16 for software build and date
    /// code) with an application version; or the names an IKEA KAJPLATS E27 WS globe 470lm
    /// reports.
    #[arg(long, default_value = "fixture", value_parser = ["fixture", "long", "maximum", "kajplats"], conflicts_with = "lumi_gas")]
    identity: String,
    /// After a level command the light reports its On/Off state but not its level, as a
    /// KAJPLATS bulb does: the level is known only by reading it.
    #[arg(long)]
    unreported_level: bool,
    /// The device does not fragment its answers: a Read Attributes Response longer than this
    /// many bytes of ZCL frame is never sent, while its request is confirmed as delivered.
    #[arg(long)]
    frame_room: Option<usize>,
    /// Leave every Basic read that names the software build, application version or date
    /// code unanswered.
    #[arg(long)]
    drop_version_reads: bool,
    /// Append one line per Basic Read Attributes request: its attribute identifiers (hex)
    /// and whether the device answered it.
    #[arg(long)]
    read_audit: Option<std::path::PathBuf>,
    /// Leave this many device active-endpoint requests unanswered; one fails the join interview.
    #[arg(long, default_value_t = 0)]
    drop_endpoint_requests: u32,
    #[arg(long)]
    reject_reporting: bool,
    #[arg(long)]
    mismatch_reporting_readback: bool,
    #[arg(long)]
    drop_reporting_readback: bool,
    #[arg(long)]
    standard_capabilities: bool,
    #[arg(long)]
    button_events: bool,
    #[arg(long)]
    button_default_responses: bool,
    #[arg(long)]
    button_response_audit: Option<std::path::PathBuf>,
    #[arg(long, default_value="unicast", value_parser=["unicast", "broadcast", "group"])]
    button_delivery: String,
    #[arg(long)]
    invalid_standard_values: bool,
    /// Devices also list the Green Power proxy endpoint 242, as Z-Stack routers do.
    #[arg(long)]
    green_power_proxy: bool,
    /// Model Z-Stack NV memory and BDB formation, starting factory-new or with a foreign network.
    #[arg(long, value_parser=["blank","occupied"])]
    formation: Option<String>,
    /// With `--formation`: the table sizes the firmware was built with, as
    /// `devices,trust_center,aps_keys,link_slots`. SMLIGHT's Z-Stack 3.x.0 build 20260310 on a
    /// CC2674P10 holds at least 300 address manager and 300 trust-center entries, 3 APS key data
    /// entries and 3 link key table slots (SLZB-Ultima3, 2026-10-14).
    #[arg(long, default_value = "8,4,3,3", value_parser = znp_nv::Sizes::parse)]
    table_sizes: znp_nv::Sizes,
    /// With `--formation`: also serve the parts of Z-Stack 3.x.0's host protocol that other
    /// host applications (zigpy-znp, zigbee-herdsman) use and zeesm's backend does not. A soft
    /// reset keeps the connection and reports SYS_RESET_IND; NV holds STARTUP_OPTION (0) and the
    /// network key item (NWKKEY) from the start; BDB formation forms on the lowest channel of
    /// its mask, reports its progress (BDB commissioning notifications and ZDO state changes 8
    /// and 9) and saves an information base whose network key is loaded; StartupFromApp resumes
    /// any saved formed network information base and reports state 9. The startup options
    /// behave as on Z-Stack in both modes (fixtures/znp_nv.rs).
    #[arg(long, requires = "formation")]
    full_host_protocol: bool,
    /// With `--formation`: a router beacons this PAN ID on `--beaconing-channel`, so a BDB
    /// formation there with the same PAN ID (or `--beaconing-extended-pan`) is never answered
    /// and never starts a coordinator, as Z-Stack 3.x.0 behaved on a CC2674P10.
    #[arg(long, requires = "formation", requires = "beaconing_channel")]
    beaconing_pan: Option<u16>,
    #[arg(long, requires = "beaconing_pan", value_parser = clap::value_parser!(u8).range(11..=26))]
    beaconing_channel: Option<u8>,
    /// The beaconing router's extended PAN ID (16 hexadecimal digits).
    #[arg(long, requires = "beaconing_pan", value_parser = hex64)]
    beaconing_extended_pan: Option<u64>,
    /// The coordinator's factory IEEE address (16 hexadecimal digits). With `--formation`, NV
    /// memory's EXTADDR item holds it; an address written there is answered at once and kept
    /// across resets unless a startup option returns the item to this address, as on Z-Stack.
    #[arg(long, default_value = "00124b0000000000", value_parser = hex64)]
    ieee: u64,
    /// Loses power at the soft reset that follows the first NV table write, as a restore's
    /// does: this marker file is created and host connections are refused while it exists.
    #[arg(long)]
    power_off_after_restore: Option<std::path::PathBuf>,
    /// Loses power at the soft reset that follows a network formation, before any NV table is
    /// written, as a restore interrupted after forming its temporary network: this marker file
    /// is created and host connections are refused while it exists.
    #[arg(long)]
    power_off_after_formation: Option<std::path::PathBuf>,
    /// Accept network address requests but never answer them, like an absent device.
    #[arg(long)]
    silent_address_requests: bool,
    /// What the coordinator's address manager knows about the emulated device: both
    /// directions, only short address to IEEE, or nothing because the firmware lacks the
    /// lookup commands (answered with an MT RPC error).
    #[arg(long, default_value="full", value_parser=["full","nwk-only","unsupported"])]
    address_manager: String,
    /// Write the bound listen address to this file once listening, replacing it atomically,
    /// so a caller can listen on port 0 and learn the port without a selection race.
    #[arg(long)]
    ready_file: Option<std::path::PathBuf>,
    #[arg(long, default_value = "127.0.0.1:9090")]
    listen: SocketAddr,
    #[arg(long)]
    fragment: bool,
    /// Every connection starts inside a frame, as a serial bridge forwards a frame already
    /// under way: one byte, then a false start byte whose length the next frame completes.
    #[arg(long)]
    attach_mid_frame: bool,
    /// The coordinator's data buffers are held by other traffic: each AF data request is
    /// answered ZBufferFull (0x11) this many times in a row before one is taken.
    #[arg(long, default_value_t = 0)]
    buffer_full: u32,
    /// After the first On/Off command to endpoint 2, a device the address manager does not
    /// know (0x5678) sends a report; while the host looks it up, the relay sends this many
    /// temperature reports before the lookup is answered.
    #[arg(long, default_value_t = 0)]
    lookup_burst: u32,
    /// After its first announcement the device announces itself this many times more, each
    /// time at a new address from 0x2001.
    #[arg(long, default_value_t = 0)]
    announce_storm: u16,
    /// Append one line here for each host connection the coordinator accepts.
    #[arg(long)]
    connections: Option<std::path::PathBuf>,
    #[arg(long)]
    corrupt_first_response: bool,
    #[arg(long)]
    drop_first_toggle_reply: bool,
    #[arg(long)]
    reject_first_group_removal: bool,
    #[arg(long, default_value_t = 0)]
    response_delay_ms: u64,
    #[arg(long, default_value_t = 6754)]
    pan_id: u16,
    /// Z-Stack build revision in the SYS version reply; builds from 20210708 can pair
    /// through a single router.
    #[arg(long, default_value_t = 1)]
    build: u32,
    #[arg(long)]
    announce_once: bool,
    /// Like a sleeping device that wakes up: answer an unanswered address request with an
    /// unsolicited on/off report from the device instead.
    #[arg(long)]
    wake_report: bool,
    /// Like a sleepy device that never acknowledges the coordinator's reply while a burst of
    /// reports arrives: after the first On/Off command to endpoint 2 it sends a Poll Control
    /// check-in and 100 temperature reports; the coordinator's Check-in Response is accepted,
    /// and its delivery is confirmed as failed after the last report.
    #[arg(long)]
    reply_flood: bool,
    /// Key material of the modelled NV memory a coordinator backup reads (a private file).
    #[arg(long)]
    backup_input: Option<std::path::PathBuf>,
    /// Product byte of the SYS version reply: 1 is Z-Stack 3.x.0, 2 is Z-Stack 3.0.x.
    #[arg(long, default_value_t = 1)]
    product: u8,
    /// NV structure layout of the modelled firmware: packed (8051) or aligned (ARM).
    #[arg(long, default_value="aligned", value_parser=["packed","aligned"])]
    nv_layout: String,
    /// Identify as an Aqara gas detector (LUMI lumi.sensor_gas.acn02) with the Lumi cluster
    /// on endpoint 1.
    #[arg(long)]
    lumi_gas: bool,
    /// Append each manufacturer-specific Write Attributes request here as its cluster and
    /// attribute records (hex), and answer it with success.
    #[arg(long)]
    write_audit: Option<std::path::PathBuf>,
    /// The device behaves as a Zigbee 4.0 (Zigbee PRO 2023) device: its node descriptor
    /// reports stack revision 23, and after its identity is read it sends an APS-secured
    /// Keep Alive read and Poll Control check-in. The coordinator's answers on those
    /// clusters are recorded here with their APS security.
    #[arg(long)]
    zigbee4_device: Option<std::path::PathBuf>,
    /// A Green Power switch (fixtures/green_power.rs) answers the sink's broadcasts, which
    /// are recorded here; the coordinator's own proxy forwards what it hears itself.
    #[arg(long)]
    green_power: Option<std::path::PathBuf>,
    /// Green Power broadcasts: accepted and confirmed, refused, or accepted but never
    /// confirmed.
    #[arg(long, default_value = "normal", value_parser = ["normal", "refuse", "unconfirmed"])]
    green_power_broadcast: String,
    /// A Touchlink light (fixtures/touchlink.rs) waits on this channel for Inter-PAN frames.
    #[arg(long, value_parser = clap::value_parser!(u8).range(11..=26))]
    touchlink_target: Option<u8>,
    /// Every Inter-PAN frame the light receives and every Inter-PAN mode change, one per line.
    #[arg(long)]
    touchlink_audit: Option<std::path::PathBuf>,
    /// Touchlink faults: the light never answers scans, the firmware lacks Inter-PAN support
    /// (AF_INTER_PAN_CTL answered with an MT RPC error), or it refuses channel 20.
    #[arg(long, default_value = "normal", value_parser = ["normal", "silent", "no-interpan", "refuse-20"])]
    touchlink_mode: String,
    /// Endpoint 1 is also an OTA Upgrade client (fixtures/ota_reactive.rs).
    #[arg(long)]
    ota_client: bool,
    #[arg(long, default_value = "normal", value_parser = ["normal", "reject"])]
    ota_mode: String,
    /// Write the image bytes the OTA client received, for transfer integrity checks.
    #[arg(long)]
    ota_received: Option<std::path::PathBuf>,
    /// The OTA client is a sleepy device (fixtures/sleepy_ota.rs and sleepy_parent.rs) that
    /// wakes with a temperature report or a Poll Control check-in, writing what it did to the
    /// sleepy OTA log.
    #[arg(long, value_parser = sleepy_ota::Wake::parse, requires_all = ["sleepy_ota_log", "ota_client"])]
    sleepy_ota: Option<sleepy_ota::Wake>,
    #[arg(long)]
    sleepy_ota_log: Option<std::path::PathBuf>,
    /// How often the sleepy OTA client wakes, once it fell asleep.
    #[arg(long, default_value_t = 14_000)]
    sleepy_ota_period_ms: u64,
}
struct State {
    sleepy: Option<sleepy_parent::Sleepy>,
    color: color_fixture::Color,
    /// Active-endpoint requests to the device so far: each starts an interview.
    endpoint_requests: u32,
    reporting: reporting_fixture::Reports,
    levels: BTreeMap<u8, u8>,
    switches: BTreeMap<u8, bool>,
    groups: std::collections::BTreeSet<(u8, u16)>,
    bindings: std::collections::BTreeSet<Vec<u8>>,
    scenes: BTreeMap<(u8, u16, u8), scene_fixture::Scene>,
    dropped: bool,
    rejected_removal: bool,
    table_written: bool,
    powered_off: bool,
    announced: bool,
    channel: u8,
    pending_channel: Option<(std::time::Instant, u8)>,
    /// Like Z-Stack, endpoint registrations last until the coordinator resets, not per host.
    endpoints: std::collections::BTreeSet<u8>,
    nv: Option<znp_nv::Nv>,
    backup: Option<znp_backup::Store>,
    green_power: green_power_fixture::Fixture,
    touchlink: touchlink_fixture::Target,
    /// The channel of Inter-PAN mode while the radio is in it.
    interpan: Option<u8>,
    /// AF_INTER_PAN_CTL registered endpoint 12 for Inter-PAN frames.
    interpan_endpoint: bool,
    ota: ota_fixture::Client,
    /// The `--reply-flood` burst was sent; it is sent once per emulator process.
    reply_flooded: bool,
    /// ZBufferFull answers given in a row (`--buffer-full`).
    refused: u32,
    /// The `--lookup-burst` stranger report was sent; once per emulator process.
    stranger_sent: bool,
}
/// The device's Basic character strings: manufacturer name (4), model identifier (5), date
/// code (6) and software build (0x4000), by `--identity` and `--lumi-gas`.
fn basic_text(cli: &Cli, attribute: u16) -> &'static str {
    match (cli.identity.as_str(), attribute, cli.lumi_gas) {
        ("long", 4, _) => "zeesm lighting",
        ("long", 5, _) => "ZNP E27 globe light 470lm A",
        ("long", 6, _) => "20230504",
        ("long", _, _) => "1.0.0021",
        ("maximum", 4, _) => "zeesm emulated manufacturer name",
        ("maximum", 5, _) => "ZNP model identifier of 32 chars",
        ("maximum", 6, _) => "20261001-0042-AB",
        ("maximum", _, _) => "1.2.3-build.4567",
        ("kajplats", 4, _) => "LED Light0x07C2",
        ("kajplats", 5, _) => "KAJPLATS E27 WS globe 470lm",
        (_, 0x4000, _) => "1.2.3",
        (_, 6, _) => "20261001",
        (_, 4, true) => "LUMI",
        (_, _, true) => "lumi.sensor_gas.acn02",
        (_, 4, false) => "zeesm protocol fixture",
        _ => "ZNP two-channel relay",
    }
}
fn hex64(value: &str) -> Result<u64, String> {
    if value.len() != 16 {
        return Err("expected 16 hexadecimal digits".into());
    }
    u64::from_str_radix(value, 16).map_err(|e| e.to_string())
}
#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let cli = Arc::new(Cli::parse());
    if !cli.listen.ip().is_loopback() {
        bail!("protocol emulator must bind loopback");
    }
    let listener = TcpListener::bind(cli.listen).await?;
    if let Some(path) = &cli.ready_file {
        let temporary = path.with_extension("partial");
        std::fs::write(&temporary, listener.local_addr()?.to_string())?;
        std::fs::rename(&temporary, path)?;
    }
    let state = Arc::new(Mutex::new(State {
        endpoint_requests: 0,
        reporting: Default::default(),
        color: color_fixture::Color::default(),
        levels: BTreeMap::from([(1, 127)]),
        switches: BTreeMap::from([(1, false), (2, false)]),
        ota: ota_fixture::Client::default(),
        sleepy: cli
            .sleepy_ota
            .zip(cli.sleepy_ota_log.clone())
            .map(|(wake, log)| {
                sleepy_parent::Sleepy::new(
                    wake,
                    std::time::Duration::from_millis(cli.sleepy_ota_period_ms),
                    log,
                )
            }),
        groups: Default::default(),
        bindings: Default::default(),
        scenes: Default::default(),
        dropped: false,
        rejected_removal: false,
        table_written: false,
        powered_off: false,
        announced: false,
        channel: 15,
        pending_channel: None,
        endpoints: Default::default(),
        nv: cli.formation.as_deref().map(|mode| {
            let neighbour =
                cli.beaconing_pan
                    .zip(cli.beaconing_channel)
                    .map(|(pan_id, channel)| znp_nv::Neighbour {
                        channel,
                        pan_id,
                        extended_pan_id: cli.beaconing_extended_pan.map(u64::to_le_bytes),
                    });
            znp_nv::Nv::new(
                mode,
                cli.product == 2,
                neighbour,
                cli.full_host_protocol,
                cli.table_sizes,
                cli.ieee,
            )
        }),
        // Formation mode models its own NV memory; otherwise the running network's NV memory
        // is modelled for backups, with generated keys unless a private input names them.
        backup: match cli.formation {
            Some(_) => None,
            None => Some(znp_backup::Store::new(
                cli.backup_input.as_deref(),
                cli.product,
                &cli.nv_layout,
                cli.pan_id,
            )?),
        },
        green_power: Default::default(),
        touchlink: touchlink_fixture::Target::new(
            cli.touchlink_target.unwrap_or(0),
            cli.touchlink_mode == "silent",
            cli.touchlink_audit.clone(),
        ),
        interpan: None,
        interpan_endpoint: false,
        reply_flooded: false,
        refused: 0,
        stranger_sent: false,
    }));
    loop {
        let (stream, _) = listener.accept().await?;
        if [&cli.power_off_after_restore, &cli.power_off_after_formation]
            .into_iter()
            .flatten()
            .any(|m| m.exists())
        {
            continue;
        }
        if let Some(path) = &cli.connections {
            use std::io::Write as _;
            let mut file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)?;
            writeln!(file, "connected")?;
        }
        stream.set_nodelay(true)?;
        let cli = cli.clone();
        let state = state.clone();
        tokio::spawn(async move {
            let _ = serve(stream, cli, state).await;
        });
    }
}
async fn send(
    stream: &mut tokio::net::tcp::OwnedWriteHalf,
    cli: &Cli,
    frame: Frame,
    corrupt: bool,
) -> Result<()> {
    let mut bytes = frame.encode()?;
    if corrupt {
        *bytes.last_mut().unwrap() ^= 1;
    }
    if cli.fragment {
        for b in bytes {
            stream.write_all(&[b]).await?;
            tokio::task::yield_now().await;
        }
    } else {
        stream.write_all(&bytes).await?;
    }
    Ok(())
}
fn response(f: &Frame, payload: Vec<u8>) -> Frame {
    Frame {
        kind: SRSP,
        subsystem: f.subsystem,
        command: f.command,
        payload,
    }
}
fn indication(subsystem: u8, command: u8, payload: Vec<u8>) -> Frame {
    Frame {
        kind: AREQ,
        subsystem,
        command,
        payload,
    }
}
fn incoming(cluster: u16, endpoint: u8, zcl: Vec<u8>) -> Frame {
    incoming_secured(cluster, endpoint, zcl, false)
}
/// AF_INCOMING_MSG; `secured` sets SecurityUse, as for a frame with APS security.
fn incoming_secured(cluster: u16, endpoint: u8, zcl: Vec<u8>, secured: bool) -> Frame {
    incoming_from(0x1234, cluster, endpoint, zcl, secured)
}
/// AF_INCOMING_MSG from the device at `source`.
fn incoming_from(source: u16, cluster: u16, endpoint: u8, zcl: Vec<u8>, secured: bool) -> Frame {
    let mut p = vec![0, 0];
    p.extend(cluster.to_le_bytes());
    p.extend(source.to_le_bytes());
    p.extend([endpoint, 1, 0, 200, u8::from(secured)]);
    p.extend(0u32.to_le_bytes());
    p.extend([0, zcl.len() as u8]);
    p.extend(zcl);
    // Z-Stack 3.x trailer: MAC source address and result radius.
    p.extend(source.to_le_bytes());
    p.push(0);
    indication(AF, 0x81, p)
}
/// The device the address manager does not know (`--lookup-burst`).
const STRANGER: u16 = 0x5678;
/// `count` temperature reports from the relay's endpoint 1, from 21.00 °C up.
fn report_burst(count: u32) -> Vec<Frame> {
    (0..count)
        .map(|i| {
            let [lo, hi] = (2100 + i as i16).to_le_bytes();
            incoming(0x0402, 1, vec![0x18, i as u8, 0x0a, 0, 0, 0x29, lo, hi])
        })
        .collect()
}
/// AF_INCOMING_MSG of a Green Power cluster frame from a proxy's Green Power endpoint to the
/// coordinator's.
fn green_power_incoming(source: u16, zcl: Vec<u8>) -> Frame {
    let mut p = vec![0, 0];
    p.extend(0x21u16.to_le_bytes());
    p.extend(source.to_le_bytes());
    p.extend([242, 242, 0, 200, 0]);
    p.extend(0u32.to_le_bytes());
    p.extend([0, zcl.len() as u8]);
    p.extend(zcl);
    p.extend(source.to_le_bytes());
    p.push(0);
    indication(AF, 0x81, p)
}
/// The `--reply-flood` burst from the device's endpoint 1, one AF_INCOMING_MSG each: a Poll
/// Control check-in, then 100 Temperature Measurement reports from 20.00 to 20.99 °C.
fn reply_flood() -> Vec<Frame> {
    let mut frames = vec![incoming(0x0020, 1, vec![0x19, 0x51, 0x00])];
    for (seq, value) in (0u8..100).zip(2000i16..) {
        let [lo, hi] = value.to_le_bytes();
        let report = vec![0x18, seq, 0x0a, 0, 0, 0x29, lo, hi];
        frames.push(incoming(0x0402, 1, report));
    }
    frames
}
/// Ends the connection's frame reader with the connection.
struct Reader(tokio::task::JoinHandle<()>);
impl Drop for Reader {
    fn drop(&mut self) {
        self.0.abort();
    }
}
/// When the sleepy OTA client next wakes, collects or loses a frame.
async fn sleepy_event(state: &Mutex<State>) -> Option<tokio::time::Instant> {
    state.lock().await.sleepy.as_ref()?.next_event()
}
async fn serve(stream: TcpStream, cli: Arc<Cli>, state: Arc<Mutex<State>>) -> Result<()> {
    let (mut reader, mut stream) = stream.into_split();
    if cli.attach_mid_frame {
        // The end of a frame already under way: one byte, then a start byte whose length (5)
        // the first frame the host gets completes, so its checksum fails.
        stream.write_all(&[0x5a, 0xfe, 0x05, 0x21, 0x01]).await?;
    }
    // Frames are read by their own task, so the sleepy client's timer can interrupt the wait.
    let (frames, mut requests) = tokio::sync::mpsc::channel(16);
    let _reader = Reader(tokio::spawn(async move {
        let mut deframer = wire::Deframer::new();
        loop {
            let frame = deframer.read(&mut reader).await;
            let failed = frame.is_err();
            if frames.send(frame).await.is_err() || failed {
                break;
            }
        }
    }));
    let mut first = true;
    let mut announced = false;
    loop {
        let next = sleepy_event(&state).await;
        let f = tokio::select! {
            f = requests.recv() => match f {
                Some(f) => f?,
                None => return Ok(()),
            },
            _ = async {
                match next {
                    Some(at) => tokio::time::sleep_until(at).await,
                    None => std::future::pending::<()>().await,
                }
            } => {
                let frames = {
                    let mut s = state.lock().await;
                    let s = &mut *s;
                    match s.sleepy.as_mut() {
                        Some(sleepy) => sleepy.tick(tokio::time::Instant::now(), &mut s.ota)?,
                        None => vec![],
                    }
                };
                for (cluster, zcl) in frames {
                    send(&mut stream, &cli, incoming(cluster, 1, zcl), false).await?;
                }
                continue;
            }
        };
        if f.kind == AREQ && f.subsystem == SYS && f.command == 0 {
            // Soft reset: RAM state (endpoints, Inter-PAN mode) is lost and the host reconnects.
            let mut s = state.lock().await;
            let formed = s.nv.as_ref().is_some_and(|nv| nv.started());
            if let Some(nv) = s.nv.as_mut() {
                nv.reset();
            }
            s.endpoints.clear();
            s.interpan = None;
            s.interpan_endpoint = false;
            if let Some(marker) = &cli.power_off_after_restore
                && s.table_written
                && !s.powered_off
            {
                s.powered_off = true;
                std::fs::write(marker, b"")?;
            }
            if let Some(marker) = &cli.power_off_after_formation
                && formed
                && !s.table_written
                && !s.powered_off
            {
                s.powered_off = true;
                std::fs::write(marker, b"")?;
            }
            if !cli.full_host_protocol {
                return Ok(());
            }
            // SYS_RESET_IND: reason, transport revision, product, major, minor and maintenance
            // release, on the same connection.
            drop(s);
            let reset = indication(SYS, 0x80, vec![0, 2, cli.product, 2, 7, 1]);
            send(&mut stream, &cli, reset, false).await?;
            continue;
        }
        if f.kind != SREQ {
            bail!("SREQ required");
        }
        // A slow link delays every answer, NV and table replies included.
        if cli.response_delay_ms > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(cli.response_delay_ms)).await;
        }
        let modelled = {
            let mut s = state.lock().await;
            if s.nv
                .as_ref()
                .is_some_and(|nv| nv.formation_unanswered(f.subsystem, f.command))
            {
                continue;
            }
            s.table_written |= f.subsystem == SYS && f.command == 0x34;
            match s.nv.as_mut() {
                Some(nv) => nv.reply(f.subsystem, f.command, &f.payload)?,
                None => None,
            }
        };
        if let Some(payload) = modelled {
            send(&mut stream, &cli, response(&f, payload), false).await?;
            // Callbacks the reply started (formation progress, the started state).
            let callbacks = match state.lock().await.nv.as_mut() {
                Some(nv) => nv.take_callbacks(),
                None => vec![],
            };
            for (subsystem, command, payload) in callbacks {
                send(
                    &mut stream,
                    &cli,
                    indication(subsystem, command, payload),
                    false,
                )
                .await?;
            }
            continue;
        }
        let backed = {
            let s = state.lock().await;
            match s.backup.as_ref() {
                Some(b) => b.reply(f.subsystem, f.command, &f.payload, s.channel)?,
                None => None,
            }
        };
        if let Some(payload) = backed {
            send(&mut stream, &cli, response(&f, payload), false).await?;
            continue;
        }
        if cli.buffer_full > 0 && (f.subsystem, f.command) == (AF, 1) {
            let mut s = state.lock().await;
            if s.refused < cli.buffer_full {
                // ZBufferFull: the coordinator did not take the request.
                s.refused += 1;
                drop(s);
                send(&mut stream, &cli, response(&f, vec![0x11]), false).await?;
                continue;
            }
            s.refused = 0;
        }
        if cli.lookup_burst > 0
            && (f.subsystem, f.command) == (UTIL, 0x41)
            && f.payload == STRANGER.to_le_bytes()
        {
            // The relay's reports arrive while the host waits for the lookup's answer: the
            // address manager knows nothing at the stranger's address.
            for frame in report_burst(cli.lookup_burst) {
                send(&mut stream, &cli, frame, false).await?;
            }
            send(&mut stream, &cli, response(&f, vec![0; 8]), false).await?;
            continue;
        }
        if cli.address_manager == "unsupported"
            && f.subsystem == UTIL
            && [0x40, 0x41].contains(&f.command)
        {
            // MT RPC error: command not recognized, naming the request header.
            let error = Frame {
                kind: SRSP,
                subsystem: 0,
                command: 0,
                payload: vec![2, (SREQ << 5) | UTIL, f.command],
            };
            send(&mut stream, &cli, error, false).await?;
            continue;
        }
        if cli.touchlink_mode == "no-interpan" && f.subsystem == AF && f.command == 0x10 {
            // MT RPC error: firmware built without INTER_PAN.
            let error = Frame {
                kind: SRSP,
                subsystem: 0,
                command: 0,
                payload: vec![2, (SREQ << 5) | AF, f.command],
            };
            send(&mut stream, &cli, error, false).await?;
            continue;
        }
        let mut afterwards = vec![];
        let off_channel = state.lock().await.interpan.is_some();
        // The address Z-Stack answers with: the modelled NV memory's EXTADDR, as of the last
        // reset or write.
        let own = state
            .lock()
            .await
            .nv
            .as_ref()
            .map_or(cli.ieee, znp_nv::Nv::address);
        let payload = match (f.subsystem, f.command) {
            (SYS, 1) => vec![0x59, 0x07],
            (SYS, 2) => {
                let mut version = vec![2, cli.product, 3, 0, 0];
                version.extend(cli.build.to_le_bytes());
                version
            }
            (SYS, 4) => own.to_le_bytes().to_vec(),
            // Device traffic cannot reach the network while the radio is in Inter-PAN mode.
            (AF, 1) if off_channel => vec![0x01],
            // The Touchlink endpoint: endpoint 12 with the Touchlink profile.
            (AF, 0) if f.payload == [12, 0x5e, 0xc0, 0x05, 0, 0, 0, 0, 0] => {
                vec![if state.lock().await.endpoints.insert(12) {
                    0
                } else {
                    0xb8
                }]
            }
            (AF, 0x10) => {
                // AF_INTER_PAN_CTL: 0 restores the network channel, 1 sets a channel, 2 names
                // the Inter-PAN endpoint, 3 checks.
                let mut s = state.lock().await;
                match f.payload.as_slice() {
                    [0] => {
                        s.interpan = None;
                        s.touchlink.record("restore")?;
                        vec![0]
                    }
                    [1, 20] if cli.touchlink_mode == "refuse-20" => {
                        s.touchlink.record("refused channel 20")?;
                        vec![1]
                    }
                    [1, channel] if (11..=26).contains(channel) => {
                        s.interpan = Some(*channel);
                        s.touchlink.record(&format!("channel {channel}"))?;
                        vec![0]
                    }
                    [2, 12] => {
                        s.interpan_endpoint = s.endpoints.contains(&12);
                        vec![if s.interpan_endpoint { 0 } else { 1 }]
                    }
                    _ => bail!("unexpected Inter-PAN control request"),
                }
            }
            (AF, 0x02) => {
                // AF_DATA_REQUEST_EXT: address mode and address, endpoint 0xFE, PAN 0xFFFF,
                // source endpoint 12, cluster, transaction, options, radius, length, data.
                let p = &f.payload;
                if p.len() < 20 || p.len() != 20 + usize::from(wire::u16_at(p, 18)?) {
                    bail!("invalid extended data request");
                }
                let mut s = state.lock().await;
                let Some(channel) = s.interpan else {
                    bail!("extended data request outside Inter-PAN mode");
                };
                if !s.interpan_endpoint
                    || p[9] != 0xfe
                    || wire::u16_at(p, 10)? != 0xffff
                    || p[12] != 12
                    || wire::u16_at(p, 13)? != 0x1000
                {
                    bail!("extended data request is not a Touchlink Inter-PAN frame");
                }
                let to = match p[0] {
                    2 if wire::u16_at(p, 1)? == 0xffff => touchlink_fixture::To::Broadcast,
                    3 => touchlink_fixture::To::Ieee(u64::from_le_bytes(p[1..9].try_into()?)),
                    _ => bail!("unexpected Inter-PAN destination"),
                };
                let reply = if cli.touchlink_target.is_some() {
                    s.touchlink.receive(channel, to, &p[20..])?
                } else {
                    None
                };
                if let Some(zcl) = reply {
                    // AF_INCOMING_MSG_EXT from the light: group, cluster, IEEE address mode and
                    // address, endpoint, PAN, our endpoint, unicast, link quality, security,
                    // timestamp, sequence, length and data.
                    let mut m = vec![0, 0];
                    m.extend(0x1000u16.to_le_bytes());
                    m.push(3);
                    m.extend(touchlink_fixture::IEEE.to_le_bytes());
                    m.push(0xfe);
                    m.extend(0x5a5au16.to_le_bytes());
                    m.extend([12, 0, 180, 0]);
                    m.extend(0u32.to_le_bytes());
                    m.push(0);
                    m.extend((zcl.len() as u16).to_le_bytes());
                    m.extend(zcl);
                    afterwards.push(indication(AF, 0x82, m));
                }
                vec![0]
            }
            (ZDO, 0x37) => {
                // MgmtNWKUpdateReq: destination, mode, channel mask, scan duration, count, manager.
                if f.payload.len() == 11
                    && (1..=5).contains(&f.payload[7])
                    && f.payload[..3] == [0, 0, 0x02]
                {
                    // Energy scan: Mgmt_NWK_Update_notify from the coordinator itself.
                    let mask = u32::from_le_bytes(f.payload[3..7].try_into()?);
                    if cli.scan_mode == "reject" {
                        send(&mut stream, &cli, response(&f, vec![1]), false).await?;
                        continue;
                    }
                    const ENERGY: [u8; 16] = [
                        150, 160, 140, 130, 40, 175, 190, 180, 165, 35, 100, 120, 110, 90, 30, 20,
                    ];
                    let mut p = vec![0, 0, 0];
                    p.extend(mask.to_le_bytes());
                    p.extend([12, 0, 0, 0]);
                    let values: Vec<u8> = (11..=26)
                        .filter(|c| mask & (1 << c) != 0)
                        .map(|c| ENERGY[c - 11])
                        .collect();
                    p.push(values.len() as u8);
                    p.extend(values);
                    afterwards.push(indication(ZDO, 0xb8, p));
                    vec![0]
                } else {
                    if f.payload.len() != 11 || f.payload[7] != 0xfe {
                        bail!("unsupported network update request");
                    }
                    let mask = u32::from_le_bytes(f.payload[3..7].try_into()?);
                    let channel = mask.trailing_zeros() as u8;
                    if mask.count_ones() != 1 || !(11..=26).contains(&channel) {
                        bail!("invalid channel change mask");
                    }
                    let destination = (wire::u16_at(&f.payload, 0)?, f.payload[2]);
                    if destination != (0xffff, 0x0f) && destination != (0, 0x02) {
                        bail!("unexpected channel change destination");
                    }
                    if cli.channel_mode == "reject" {
                        vec![1]
                    } else {
                        let mut s = state.lock().await;
                        if destination == (0, 0x02) && cli.channel_mode == "normal" {
                            s.pending_channel = Some((
                                std::time::Instant::now() + std::time::Duration::from_secs(1),
                                channel,
                            ));
                        }
                        vec![0]
                    }
                }
            }
            (ZDO, 0x50) => {
                let channel = {
                    let mut s = state.lock().await;
                    if let Some((at, channel)) = s.pending_channel
                        && at <= std::time::Instant::now()
                    {
                        s.channel = channel;
                        s.pending_channel = None;
                    }
                    s.channel
                };
                let mut p = vec![0, 0, 9];
                p.extend(cli.pan_id.to_le_bytes());
                p.extend([0xff, 0xff]);
                p.extend(own.to_le_bytes());
                p.extend(0u64.to_le_bytes());
                p.push(channel);
                p
            }
            // The Green Power endpoint: GP profile, GP Combo Basic, the Green Power cluster as
            // server and client.
            (AF, 0) if f.payload == [242, 0xe0, 0xa1, 0x66, 0, 0, 0, 1, 0x21, 0, 1, 0x21, 0] => {
                vec![if state.lock().await.endpoints.insert(242) {
                    0
                } else {
                    0xb8
                }]
            }
            // A Green Power cluster broadcast from and to the Green Power endpoint, without
            // APS acknowledgement.
            (AF, 1)
                if f.payload.len() > 10
                    && f.payload[..4] == [0xfd, 0xff, 242, 242]
                    && wire::u16_at(&f.payload, 4)? == 0x21 =>
            {
                if f.payload[7] != 0 || f.payload.len() != 10 + f.payload[9] as usize {
                    bail!("invalid Green Power broadcast");
                }
                if cli.green_power_broadcast == "refuse" {
                    send(&mut stream, &cli, response(&f, vec![1]), false).await?;
                    continue;
                }
                if cli.green_power_broadcast == "normal" {
                    afterwards.push(indication(AF, 0x80, vec![0, 242, f.payload[6]]));
                }
                if cli.green_power.is_some() {
                    let mut s = state.lock().await;
                    let deliveries = s
                        .green_power
                        .broadcast(&f.payload[10..], cli.green_power.as_deref())?;
                    for (sequence, delivery) in deliveries.iter().enumerate() {
                        let (source, zcl) = match delivery {
                            green_power_fixture::Delivery::Direct(d) => {
                                match green_power_fixture::own_proxy(d, 40 + sequence as u8) {
                                    Some(zcl) => (0x0000, zcl),
                                    None => continue,
                                }
                            }
                            green_power_fixture::Delivery::Tunneled(zcl) => {
                                (green_power_fixture::PROXY, zcl.clone())
                            }
                        };
                        afterwards.push(green_power_incoming(source, zcl));
                    }
                }
                vec![0]
            }
            (AF, 0) => {
                // Endpoint 1, Home Automation, configuration tool: server clusters Keep Alive,
                // OTA Upgrade and Time; client clusters On/Off, Temperature and Poll Control.
                if f.payload
                    != [
                        1, 4, 1, 5, 0, 0, 0, 3, 0x25, 0, 0x19, 0, 0x0a, 0, 3, 6, 0, 2, 4, 0x20, 0,
                    ]
                {
                    bail!("invalid endpoint registration");
                }
                let mut state = state.lock().await;
                if !state.endpoints.insert(*f.payload.first().unwrap_or(&0)) {
                    // ZApsDuplicateEntry: registered by an earlier host session.
                    vec![0xb8]
                } else {
                    if !announced && (!cli.announce_once || !state.announced) {
                        if let Some(nv) = state.nv.as_mut() {
                            nv.join(0x00124b0000000001, 0x1234);
                        }
                        let mut p = vec![0x34, 0x12, 0x34, 0x12];
                        p.extend(0x00124b0000000001u64.to_le_bytes());
                        p.push(0x8e);
                        afterwards.push(indication(ZDO, 0xc1, p));
                        for address in (0x2001..).take(usize::from(cli.announce_storm)) {
                            let [lo, hi] = u16::to_le_bytes(address);
                            let mut p = vec![lo, hi, lo, hi];
                            p.extend(0x00124b0000000001u64.to_le_bytes());
                            p.push(0x8e);
                            afterwards.push(indication(ZDO, 0xc1, p));
                        }
                        announced = true;
                        state.announced = true;
                    }
                    vec![0]
                }
            }
            (AF, 4) => {
                let endpoint = *f.payload.first().unwrap_or(&0);
                vec![if state.lock().await.endpoints.remove(&endpoint) {
                    0
                } else {
                    2
                }]
            }
            (ZDO, 2) => {
                if f.payload.len() != 4 {
                    bail!("invalid node descriptor request");
                }
                let address = wire::u16_at(&f.payload, 0)?;
                // Router, 2.4 GHz, mains-powered FFD with receiver on, manufacturer 0x1234,
                // 82-byte buffers; the server mask carries the stack compliance revision.
                let revision: u16 = if cli.zigbee4_device.is_some() { 23 } else { 22 };
                let mut p = address.to_le_bytes().to_vec();
                p.push(0);
                p.extend(address.to_le_bytes());
                p.extend([0x01, 0x40, 0x8e, 0x34, 0x12, 0x52, 0x52, 0x00]);
                p.extend((revision << 9).to_le_bytes());
                p.extend([0x52, 0x00, 0x00]);
                afterwards.push(indication(ZDO, 0x82, p));
                vec![0]
            }
            (ZDO, 5) => {
                if f.payload.len() != 4 {
                    bail!("invalid active endpoint request");
                }
                let address = wire::u16_at(&f.payload, 0)?;
                let eps = if address == 0 {
                    vec![1]
                } else if cli.green_power_proxy {
                    vec![1, 2, 242]
                } else {
                    vec![1, 2]
                };
                let mut p = address.to_le_bytes().to_vec();
                p.push(0);
                p.extend(address.to_le_bytes());
                p.push(eps.len() as u8);
                p.extend(eps);
                let dropped = address != 0 && {
                    let mut state = state.lock().await;
                    state.endpoint_requests += 1;
                    state.endpoint_requests <= cli.drop_endpoint_requests
                };
                if !dropped {
                    afterwards.push(indication(ZDO, 0x85, p));
                }
                vec![0]
            }
            (ZDO, 4) => {
                if f.payload.len() != 5 {
                    bail!("invalid simple descriptor request");
                }
                let address = wire::u16_at(&f.payload, 0)?;
                let endpoint = f.payload[4];
                let clusters: Vec<u16> = if endpoint == 1 {
                    if cli.lumi_gas {
                        vec![0, 3, 0x0500, 0xfcc0]
                    } else if cli.standard_capabilities {
                        vec![0, 1, 4, 5, 6, 8, 1024, 1026, 1029, 1030]
                    } else {
                        vec![0, 4, 5, 6, 1026]
                    }
                } else {
                    vec![4, 5, 6]
                };
                let mut clusters = clusters.to_vec();
                if endpoint == 1 && cli.color_capabilities.is_some() {
                    clusters.push(0x0300);
                }
                let mut desc = vec![endpoint, 0x04, 0x01, 0x00, 0x01, 0, clusters.len() as u8];
                for c in clusters {
                    desc.extend(c.to_le_bytes());
                }
                let mut outputs: Vec<u16> = if cli.button_events {
                    vec![6, 8]
                } else {
                    vec![]
                };
                if endpoint == 1 && cli.ota_client {
                    outputs.push(0x19);
                }
                desc.push(outputs.len() as u8);
                for c in outputs {
                    desc.extend(c.to_le_bytes());
                }
                let mut p = address.to_le_bytes().to_vec();
                p.push(0);
                p.extend(address.to_le_bytes());
                p.push(desc.len() as u8);
                p.extend(desc);
                afterwards.push(indication(ZDO, 0x84, p));
                vec![0]
            }
            // UTIL_ASSOC_FIND_DEVICE: Z-Stack writes its associated-device structure as it is in
            // memory, 36 bytes on ARM (aligned) and 28 on 8051 (packed); hosts tell the layouts
            // apart by the length. No device is associated with the coordinator itself here.
            (UTIL, 0x49) => {
                let aligned = cli.formation.is_some() || cli.nv_layout == "aligned";
                vec![0; if aligned { 36 } else { 28 }]
            }
            // UTIL_GET_DEVICE_INFO: status, IEEE address, short address, device types it can
            // be (coordinator, router, end device), ZDO state and no associated devices.
            (UTIL, 0x00) => {
                let started = state
                    .lock()
                    .await
                    .nv
                    .as_ref()
                    .is_none_or(znp_nv::Nv::started);
                let mut info = vec![0];
                info.extend(own.to_le_bytes());
                info.extend(if started { [0, 0] } else { [0xfe, 0xff] });
                info.extend([0x07, if started { 9 } else { 0 }, 0]);
                info
            }
            (UTIL, 0x40) => {
                let known = cli.address_manager == "full"
                    && f.payload == 0x00124b0000000001u64.to_le_bytes();
                (if known { 0x1234u16 } else { 0xfffe })
                    .to_le_bytes()
                    .to_vec()
            }
            (UTIL, 0x41) => {
                if f.payload == 0x1234u16.to_le_bytes() {
                    0x00124b0000000001u64.to_le_bytes().to_vec()
                } else {
                    vec![0; 8]
                }
            }
            (ZDO, 0) => {
                if f.payload.len() != 10 {
                    bail!("invalid network address request");
                }
                if !cli.silent_address_requests {
                    // ZDO_NWK_ADDR_RSP: Status, IEEE, NWK, StartIndex, NumAssocDev.
                    let mut p = vec![0];
                    p.extend_from_slice(&f.payload[..8]);
                    p.extend([0x34, 0x12, 0, 0]);
                    afterwards.push(indication(ZDO, 0x80, p));
                } else if cli.wake_report {
                    let on = state
                        .lock()
                        .await
                        .switches
                        .get(&1)
                        .copied()
                        .unwrap_or(false);
                    afterwards.push(incoming(
                        6,
                        1,
                        vec![0x18, 0x01, 0x0a, 0, 0, 0x10, u8::from(on)],
                    ));
                }
                vec![0]
            }
            (ZDO, 0x21) | (ZDO, 0x22) => {
                if f.payload.len() != 23 {
                    bail!("invalid binding request length");
                }
                let length = match f.payload[13] {
                    1 => 14,
                    3 => 21,
                    _ => bail!("invalid binding destination mode"),
                };
                let entry = f.payload[2..2 + length].to_vec();
                let mut state = state.lock().await;
                if f.command == 0x21 {
                    state.bindings.insert(entry);
                } else {
                    state.bindings.remove(&entry);
                }
                let mut p = f.payload[..2].to_vec();
                p.push(0);
                afterwards.push(indication(ZDO, f.command + 0x80, p));
                vec![0]
            }
            (ZDO, 0x31) => {
                if f.payload != [0, 0, 0] {
                    bail!("invalid neighbor table request");
                }
                let mut p = vec![0, 0, 0, 1, 0, 1];
                p.extend(own.to_le_bytes());
                p.extend(0x00124b0000000001u64.to_le_bytes());
                p.extend([0x34, 0x12, 0x12, 0, 1, 201]);
                afterwards.push(indication(ZDO, 0xb1, p));
                vec![0]
            }
            (ZDO, 0x33) => {
                if f.payload.len() != 3 {
                    bail!("invalid binding table request");
                }
                let index = f.payload[2] as usize;
                let state = state.lock().await;
                let entries = state
                    .bindings
                    .iter()
                    .skip(index)
                    .take(1)
                    .collect::<Vec<_>>();
                let mut p = f.payload[..2].to_vec();
                p.extend([
                    0,
                    state.bindings.len() as u8,
                    index as u8,
                    entries.len() as u8,
                ]);
                for entry in entries {
                    p.extend(entry);
                }
                afterwards.push(indication(ZDO, 0xb3, p));
                vec![0]
            }
            (ZDO, 0x34) => {
                if f.payload.len() != 11 || f.payload[..2] != [0x34, 0x12] {
                    bail!("invalid leave target");
                }
                if let Some(status) = lifecycle_fixture::leave(
                    &cli.leave_response,
                    cli.leave_audit.as_deref(),
                    &f.payload[2..],
                )? {
                    afterwards.push(indication(ZDO, 0xb4, vec![0x34, 0x12, status]));
                    let rejoin = f.payload[10] & 0x80 != 0;
                    if status == 0 && !rejoin && cli.leave_indication {
                        let mut p = vec![0x34, 0x12];
                        p.extend(0x00124b0000000001u64.to_le_bytes());
                        p.extend([0, 0, 0]);
                        afterwards.push(indication(ZDO, 0xc9, p));
                    }
                }
                vec![0]
            }
            (ZDO, 0x36) => {
                // MgmtPermitJoinReq: address mode, destination, duration, TC significance.
                if f.payload.len() != 5 {
                    bail!("invalid permit join request");
                }
                let seconds = lifecycle_fixture::permit_payload(&f.payload[3..])?;
                let audit = cli.pairing_audit.as_deref();
                match (f.payload[0], wire::u16_at(&f.payload, 1)?) {
                    (2, 0) => {
                        lifecycle_fixture::pairing(audit, seconds)?;
                        afterwards.push(indication(ZDO, 0xb6, vec![0, 0, 0]));
                    }
                    // Broadcasts get no response.
                    (0x0f, 0xfffc) => lifecycle_fixture::pairing_broadcast(audit, seconds)?,
                    (2, 0x1234) => {
                        lifecycle_fixture::pairing_router(audit, 0x1234, seconds)?;
                        afterwards.push(indication(ZDO, 0xb6, vec![0x34, 0x12, 0]));
                    }
                    _ => bail!("unexpected permit join destination"),
                }
                vec![0]
            }
            (0x0f, 4) => {
                // BDB_ADD_INSTALLCODE: format, IEEE address, then a 16-byte install code with
                // its CRC (format 1) or a link key (format 2).
                if f.payload.len() < 9 {
                    bail!("truncated install code request");
                }
                let ieee = u64::from_le_bytes(f.payload[1..9].try_into()?);
                let kind = match (f.payload[0], f.payload.len() - 9) {
                    (1, 18) if zeesm::install_code::check(&f.payload[9..]).is_ok() => "code 18",
                    (2, 16) => "key",
                    _ => bail!("unsupported install code"),
                };
                lifecycle_fixture::install_code(cli.pairing_audit.as_deref(), ieee, kind)?;
                vec![0]
            }
            (AF, 1) => {
                if f.payload.len() < 13 || f.payload.len() != 10 + f.payload[9] as usize {
                    bail!("invalid AF data request");
                }
                let endpoint = f.payload[2];
                let cluster = wire::u16_at(&f.payload, 4)?;
                let transaction = f.payload[6];
                // Options: APS acknowledgement (0x10), optionally APS security (0x40).
                let options = f.payload[7];
                if options & !0x40 != 0x10 {
                    bail!("invalid AF options");
                }
                let zcl = &f.payload[10..];
                let seq = zcl[1];
                let command = zcl[2];
                if cli.button_events
                    && endpoint == 1
                    && cluster == 6
                    && zcl[0] & 3 == 0
                    && command == 0
                {
                    for (cluster, endpoint, bytes) in button_fixture::frames(
                        cli.button_default_responses,
                        cli.button_response_audit.as_deref(),
                    )? {
                        let mut frame = incoming(cluster, endpoint, bytes);
                        if cli.button_delivery == "broadcast" {
                            frame.payload[8] = 1;
                        }
                        if cli.button_delivery == "group" {
                            frame.payload[0] = 1;
                        }
                        afterwards.push(frame);
                    }
                }
                let mut values = state.lock().await;
                let values = &mut *values;
                if let Some(sleepy) = values.sleepy.as_mut().filter(|_| {
                    endpoint == 1
                        && matches!(cluster, sleepy_parent::OTA | sleepy_ota::POLL_CONTROL)
                }) {
                    // The sleepy client's parent holds the frame until the device polls.
                    afterwards.push(indication(AF, 0x80, vec![0, f.payload[3], transaction]));
                    let now = tokio::time::Instant::now();
                    for (cluster, frame) in sleepy.hold(now, cluster, zcl, &mut values.ota)? {
                        afterwards.push(incoming(cluster, 1, frame));
                    }
                } else if cli.reply_flood
                    && values.reply_flooded
                    && wire::u16_at(&f.payload, 0)? == 0x1234
                    && endpoint == 1
                    && cluster == 0x0020
                    && zcl[0] & 0x0f == 0x01
                    && zcl[2..] == [0, 0, 0, 0]
                {
                    // The sleepy device never acknowledges the Check-in Response and answers
                    // nothing: the request is accepted, its delivery fails with MAC_NO_ACK
                    // (0xE9). Every report of the burst was written before this request was read.
                    let confirm = vec![0xe9, f.payload[3], transaction];
                    afterwards.push(indication(AF, 0x80, confirm));
                } else if endpoint == 1
                    && matches!(cluster, 0x0020 | 0x0025)
                    && cli.zigbee4_device.is_some()
                    && zcl[0] & 3 == if cluster == 0x0025 { 0 } else { 1 }
                {
                    // The coordinator's answer to a trust-center check: record it with its
                    // APS security, confirm delivery and answer nothing.
                    if let Some(path) = &cli.zigbee4_device {
                        use std::io::Write as _;
                        let mut file = std::fs::OpenOptions::new()
                            .create(true)
                            .append(true)
                            .open(path)?;
                        writeln!(
                            file,
                            "{cluster:04x} encrypted={} {}",
                            options & 0x40 != 0,
                            hex::encode(zcl)
                        )?;
                    }
                    afterwards.push(indication(AF, 0x80, vec![0, f.payload[3], transaction]));
                } else if button_fixture::response(
                    cli.button_response_audit.as_deref(),
                    cluster,
                    endpoint,
                    zcl,
                )? {
                    afterwards.push(indication(AF, 0x80, vec![0, f.payload[3], transaction]));
                } else if zcl[0] & 0x07 == 0x04 && zcl.len() >= 5 && zcl[4] == 0x02 {
                    // A manufacturer-specific Write Attributes request: recorded, then
                    // answered with one success status.
                    if let Some(path) = &cli.write_audit {
                        use std::io::Write as _;
                        let mut file = std::fs::OpenOptions::new()
                            .create(true)
                            .append(true)
                            .open(path)?;
                        writeln!(file, "{cluster:04x} {}", hex::encode(&zcl[5..]))?;
                    }
                    afterwards.push(indication(AF, 0x80, vec![0, f.payload[3], transaction]));
                    afterwards.push(incoming(
                        cluster,
                        endpoint,
                        vec![0x1c, zcl[1], zcl[2], zcl[3], 0x04, 0x00],
                    ));
                } else if cli.ota_client && cluster == 0x19 && endpoint == 1 {
                    afterwards.push(indication(AF, 0x80, vec![0, f.payload[3], transaction]));
                    for frame in
                        values
                            .ota
                            .react(zcl, &cli.ota_mode, cli.ota_received.as_deref())?
                    {
                        afterwards.push(incoming(cluster, endpoint, frame));
                    }
                } else if cluster == 6 && zcl[0] & 3 == 1 && command <= 2 {
                    let value = values.switches.entry(endpoint).or_default();
                    *value = match command {
                        0 => false,
                        1 => true,
                        _ => !*value,
                    };
                    let on = *value;
                    if command == 2 && cli.drop_first_toggle_reply && !values.dropped {
                        values.dropped = true;
                        return Ok(());
                    }
                    afterwards.push(indication(AF, 0x80, vec![0, f.payload[3], transaction]));
                    afterwards.push(incoming(
                        cluster,
                        endpoint,
                        vec![0x18, seq, 0x0b, command, 0],
                    ));
                    afterwards.push(incoming(
                        cluster,
                        endpoint,
                        vec![0x18, seq, 0x0a, 0, 0, 0x10, u8::from(on)],
                    ));
                    if cli.reply_flood
                        && !values.reply_flooded
                        && endpoint == 2
                        && wire::u16_at(&f.payload, 0)? == 0x1234
                    {
                        // After its answer the device sends its burst, once per process.
                        values.reply_flooded = true;
                        afterwards.extend(reply_flood());
                    }
                    if cli.lookup_burst > 0 && !values.stranger_sent && endpoint == 2 {
                        values.stranger_sent = true;
                        afterwards.push(incoming_from(
                            STRANGER,
                            6,
                            1,
                            vec![0x18, seq, 0x0a, 0, 0, 0x10, 1],
                            false,
                        ));
                    }
                } else if cluster == 8
                    && zcl[0] & 3 == 1
                    && matches!(command, 0 | 4)
                    && cli.standard_capabilities
                {
                    if zcl.len() != 6 || zcl[3] == 255 {
                        bail!("invalid move-to-level command");
                    }
                    let level = zcl[3];
                    values.levels.insert(endpoint, level);
                    afterwards.push(indication(AF, 0x80, vec![0, f.payload[3], transaction]));
                    afterwards.push(incoming(
                        cluster,
                        endpoint,
                        vec![0x18, seq, 0x0b, command, 0],
                    ));
                    if !cli.unreported_level {
                        afterwards.push(incoming(
                            cluster,
                            endpoint,
                            vec![0x18, seq, 0x0a, 0, 0, 0x20, level],
                        ));
                    }
                    if command == 4 {
                        values.switches.insert(endpoint, level != 0);
                        afterwards.push(incoming(
                            6,
                            endpoint,
                            vec![0x18, seq, 0x0a, 0, 0, 0x10, u8::from(level != 0)],
                        ));
                    }
                } else if cluster == 768
                    && endpoint == 1
                    && zcl[0] & 3 == 1
                    && cli.color_capabilities.is_some()
                {
                    afterwards.push(indication(AF, 0x80, vec![0, f.payload[3], transaction]));
                    for frame in values.color.command(
                        zcl,
                        cli.color_capabilities.unwrap(),
                        &cli.color_command_mode,
                    )? {
                        afterwards.push(incoming(cluster, endpoint, frame));
                    }
                } else if cluster == 4 && zcl[0] & 3 == 1 && matches!(command, 0 | 2 | 3) {
                    let mut data = vec![0x19, seq, command];
                    if command == 2 {
                        if zcl.len() != 6 || zcl[3] != 1 {
                            bail!("invalid get group membership request");
                        }
                        let group = wire::u16_at(zcl, 4)?;
                        let present = values.groups.contains(&(endpoint, group));
                        data.extend([0xff, u8::from(present)]);
                        if present {
                            data.extend(group.to_le_bytes());
                        }
                    } else {
                        if zcl.len() != if command == 0 { 6 } else { 5 } {
                            bail!("invalid group mutation");
                        }
                        let group = wire::u16_at(zcl, 3)?;
                        let mut status = 0;
                        if command == 0 {
                            values.groups.insert((endpoint, group));
                        } else if cli.reject_first_group_removal && !values.rejected_removal {
                            values.rejected_removal = true;
                            status = 0x89;
                        } else if !values.groups.remove(&(endpoint, group)) {
                            status = 0x8b;
                        }
                        data.push(status);
                        data.extend(group.to_le_bytes());
                    }
                    afterwards.push(indication(AF, 0x80, vec![0, f.payload[3], transaction]));
                    afterwards.push(incoming(cluster, endpoint, data));
                } else if cluster == 5 && zcl[0] & 3 == 1 && matches!(command, 0 | 1 | 2 | 4 | 5) {
                    if zcl.len() < 6 {
                        bail!("truncated scene request");
                    }
                    let group = wire::u16_at(zcl, 3)?;
                    let scene = zcl[5];
                    let key = (endpoint, group, scene);
                    let mut status = 0;
                    if command == 0 {
                        let value = scene_fixture::Scene::parse(
                            zcl,
                            endpoint,
                            cli.standard_capabilities,
                            cli.color_capabilities.unwrap_or(0),
                        )?;
                        if cli.scene_response_mode == "reject" {
                            status = 0x87;
                        } else if !values.groups.contains(&(endpoint, group)) {
                            status = 0x8b;
                        } else {
                            values.scenes.insert(key, value);
                        }
                    } else if command == 2 {
                        if values.scenes.remove(&key).is_none() {
                            status = 0x8b;
                        }
                    } else if command == 4 {
                        // Store Scene: the endpoint's own state now.
                        if cli.scene_response_mode == "reject" {
                            status = 0x87;
                        } else if !values.groups.contains(&(endpoint, group)) {
                            status = 0x8b;
                        } else {
                            let level = (endpoint == 1 && cli.standard_capabilities)
                                .then(|| values.levels.get(&endpoint).copied())
                                .flatten();
                            let c = &values.color;
                            let color = (endpoint == 1 && cli.color_capabilities.unwrap_or(0) != 0)
                                .then_some((c.x, c.y, c.hue, c.saturation, c.mired, c.mode));
                            let on = values.switches.get(&endpoint).copied();
                            values
                                .scenes
                                .insert(key, scene_fixture::Scene::current(on, level, color));
                        }
                    } else if !values.scenes.contains_key(&key) {
                        status = 0x8b;
                    }
                    if command == 5 && status == 0 {
                        let stored = values.scenes[&key].clone();
                        if let Some(on) = stored.on {
                            values.switches.insert(
                                endpoint,
                                if cli.scene_response_mode == "recall-mismatch" {
                                    !on
                                } else {
                                    on
                                },
                            );
                        }
                        if let Some(level) = stored.level {
                            values.levels.insert(endpoint, level);
                        }
                        if let Some((x, y)) = stored.xy {
                            values.color.x = x;
                            values.color.y = y;
                            values.color.mode = 1;
                        }
                        if let Some((hue, saturation)) = stored.hs {
                            values.color.hue = hue;
                            values.color.saturation = saturation;
                            values.color.mode = 0;
                        }
                        if let Some(mired) = stored.mired {
                            values.color.mired = mired;
                            values.color.mode = 2;
                        }
                    }
                    let mut data = if command == 5 {
                        vec![0x18, seq, 0x0b, 5, status]
                    } else {
                        let mut p = vec![0x19, seq, command, status];
                        p.extend(group.to_le_bytes());
                        p.push(scene);
                        p
                    };
                    if command == 1 && status == 0 {
                        data.extend([0, 0, 0]);
                        data.extend(values.scenes[&key].view(&cli.scene_response_mode));
                    }
                    afterwards.push(indication(AF, 0x80, vec![0, f.payload[3], transaction]));
                    afterwards.push(incoming(cluster, endpoint, data));
                    if command == 5 && status == 0 {
                        afterwards.push(incoming(
                            6,
                            endpoint,
                            vec![
                                0x18,
                                seq,
                                0x0a,
                                0,
                                0,
                                0x10,
                                u8::from(values.switches[&endpoint]),
                            ],
                        ));
                    }
                } else if zcl[0] & 3 == 0 && matches!(command, 6 | 8) {
                    afterwards.push(indication(AF, 0x80, vec![0, f.payload[3], transaction]));
                    if let Some(data) = values.reporting.exchange(
                        endpoint,
                        cluster,
                        zcl,
                        cli.reject_reporting,
                        cli.mismatch_reporting_readback,
                        cli.drop_reporting_readback,
                    )? {
                        afterwards.push(incoming(cluster, endpoint, data));
                    }
                } else if zcl[0] & 3 == 0 && command == 0 {
                    let mut data = vec![0x18, seq, 1];
                    for attribute in zcl[3..].as_chunks::<2>().0 {
                        let id = u16::from_le_bytes([attribute[0], attribute[1]]);
                        data.extend(attribute);
                        match (cluster, id) {
                            (6, 0) => data.extend([
                                0,
                                0x10,
                                u8::from(*values.switches.get(&endpoint).unwrap_or(&false)),
                            ]),
                            (1026, 0) => data.extend(if cli.invalid_standard_values {
                                [0, 0x29, 0, 0x80]
                            } else {
                                [0, 0x29, 0x66, 0x08]
                            }),
                            (1, 33) => data.extend([
                                0,
                                0x20,
                                if cli.invalid_standard_values {
                                    255
                                } else {
                                    110
                                },
                            ]),
                            (8, 0) => data.extend([
                                0,
                                0x20,
                                if cli.invalid_standard_values {
                                    255
                                } else {
                                    *values.levels.get(&endpoint).unwrap_or(&127)
                                },
                            ]),
                            (1029, 0) => data.extend(if cli.invalid_standard_values {
                                [0, 0x21, 255, 255]
                            } else {
                                [0, 0x21, 0xc6, 0x11]
                            }),
                            (1024, 0) => data.extend(if cli.invalid_standard_values {
                                [0, 0x21, 255, 255]
                            } else {
                                [0, 0x21, 0x21, 0x4e]
                            }),
                            (1030, 0) => data.extend([0, 0x18, 1]),
                            (0x0300, _) => data.extend(values.color.read(
                                id,
                                cli.color_capabilities.unwrap_or(0),
                                &cli.color_metadata_mode,
                                cli.invalid_standard_values,
                            )),
                            (0, 4) | (0, 5) | (0, 6) | (0, 0x4000) => {
                                let text = basic_text(&cli, id);
                                data.extend([0, 0x42, text.len() as u8]);
                                data.extend(text.as_bytes());
                            }
                            // The application version of the long and maximum identities.
                            (0, 1) if cli.identity != "fixture" => data.extend([0, 0x20, 0x21]),
                            _ => data.push(0x86),
                        }
                    }
                    afterwards.push(indication(AF, 0x80, vec![0, f.payload[3], transaction]));
                    let attributes: Vec<u16> = zcl[3..]
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|a| u16::from_le_bytes([a[0], a[1]]))
                        .collect();
                    // The interview this read belongs to: the first is the join interview.
                    let interview = values.endpoint_requests;
                    let unanswered = cli.frame_room.is_some_and(|room| data.len() > room)
                        || cluster == 0
                            && (interview > 1 && cli.drop_reinterview_identity
                                || interview == 1 && cli.drop_join_identity
                                || cli.drop_version_reads
                                    && attributes.iter().any(|a| matches!(a, 1 | 6 | 0x4000)));
                    if cluster == 0
                        && let Some(path) = &cli.read_audit
                    {
                        use std::io::Write as _;
                        let ids: Vec<String> =
                            attributes.iter().map(|a| format!("{a:04x}")).collect();
                        let outcome = if unanswered { "unanswered" } else { "answered" };
                        let mut file = std::fs::OpenOptions::new()
                            .create(true)
                            .append(true)
                            .open(path)?;
                        writeln!(file, "{} {outcome}", ids.join(" "))?;
                    }
                    if !unanswered {
                        afterwards.push(incoming(cluster, endpoint, data));
                    }
                    // A Zigbee 4.0 device checks its trust center after its identity is read:
                    // a Keep Alive read of the base and jitter, then a Poll Control check-in,
                    // both with APS security.
                    if cluster == 0 && endpoint == 1 && cli.zigbee4_device.is_some() {
                        afterwards.push(incoming_secured(
                            0x0025,
                            1,
                            vec![0x00, 0x51, 0x00, 0, 0, 1, 0],
                            true,
                        ));
                        afterwards.push(incoming_secured(0x0020, 1, vec![0x09, 0x52, 0x00], true));
                    }
                } else {
                    afterwards.push(indication(AF, 0x80, vec![0, f.payload[3], transaction]));
                    afterwards.push(incoming(
                        cluster,
                        endpoint,
                        vec![0x18, seq, 0x0b, command, 0x81],
                    ));
                }
                vec![0]
            }
            _ => bail!("unsupported protocol fixture request"),
        };
        // An unrelated indication before SRSP exercises asynchronous interleaving.
        if f.subsystem == SYS && f.command == 1 {
            send(&mut stream, &cli, indication(ZDO, 0xc0, vec![9]), false).await?;
        }
        send(
            &mut stream,
            &cli,
            response(&f, payload),
            first && cli.corrupt_first_response,
        )
        .await?;
        first = false;
        for frame in afterwards {
            send(&mut stream, &cli, frame, false).await?;
        }
    }
}
