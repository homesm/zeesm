#[path = "fixtures/color.rs"]
mod color_fixture;
#[path = "fixtures/lifecycle.rs"]
mod lifecycle_fixture;
#[path = "fixtures/scenes.rs"]
mod scene_fixture;
// Independent deCONZ SLIP fixture, with a separate frame codec and firmware queues.
#[path = "fixtures/button.rs"]
mod button_fixture;
#[path = "fixtures/ota_reactive.rs"]
mod ota_fixture;
#[path = "fixtures/reporting.rs"]
mod reporting_fixture;
use anyhow::{Result, bail};
use clap::Parser;
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    net::SocketAddr,
    sync::Arc,
};
use tokio::sync::Mutex;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};
#[derive(Parser)]
struct Cli {
    /// Channel-change behavior: apply the written mask on reconnect, refuse writes, or ignore.
    #[arg(long, default_value="normal", value_parser=["normal","reject","ignore"])]
    channel_mode: String,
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
    /// Leave the Basic reads of every interview after the first unanswered. An interview
    /// starts with its active-endpoint request.
    #[arg(long)]
    drop_reinterview_identity: bool,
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
    /// Write the bound listen address to this file once listening, replacing it atomically,
    /// so a caller can listen on port 0 and learn the port without a selection race.
    #[arg(long)]
    ready_file: Option<std::path::PathBuf>,
    #[arg(long, default_value = "127.0.0.1:9092")]
    listen: SocketAddr,
    #[arg(long)]
    fragment: bool,
    #[arg(long)]
    drop_first_toggle_reply: bool,
    /// Like a sleepy device that never acknowledges the coordinator's reply while a burst of
    /// reports arrives: after the first On/Off command to endpoint 2 it sends a Poll Control
    /// check-in and 100 temperature reports; the coordinator's Check-in Response is accepted,
    /// and its delivery is confirmed as failed after the last report.
    #[arg(long)]
    reply_flood: bool,
    #[arg(long)]
    reject_first_group_removal: bool,
    #[arg(long)]
    announce_once: bool,
    #[arg(long, default_value_t = 6754)]
    pan_id: u16,
    #[arg(long)]
    corrupt_first_response: bool,
    #[arg(long)]
    wrong_command: bool,
    #[arg(long)]
    queue_fixture: bool,
    #[arg(long, default_value_t = 0)]
    response_delay_ms: u64,
    /// Start offline with the reset identity that zigpy-deconz writes, for network creation.
    #[arg(long)]
    blank: bool,
    /// Refuse the first network-connect request after creation writes (an interrupted attempt).
    #[arg(long)]
    fail_first_connect: bool,
    /// Endpoint 1 is also an OTA Upgrade client (fixtures/ota_reactive.rs).
    #[arg(long)]
    ota_client: bool,
    #[arg(long, default_value = "normal", value_parser = ["normal", "reject"])]
    ota_mode: String,
    /// Write the image bytes the OTA client received, for transfer integrity checks.
    #[arg(long)]
    ota_received: Option<std::path::PathBuf>,
    /// The radio's own MAC address (hexadecimal), as a replacement radio would have another.
    #[arg(long, value_parser = parse_ieee, default_value = "00124b000000c0db")]
    ieee: u64,
    /// The NWK frame counter the radio starts with.
    #[arg(long, default_value_t = 0x1000)]
    frame_counter: u32,
    /// Firmware without the NWK frame counter parameter (0x27), which it neither reports nor
    /// takes.
    #[arg(long)]
    no_frame_counter: bool,
    /// Frames the network sends each time it connects, advancing the NWK frame counter.
    #[arg(long, default_value_t = 0)]
    traffic: u32,
    /// The first connects of the network read its network key back wrong until it connects
    /// again, one each.
    #[arg(long, default_value_t = 0)]
    readback_faults: u32,
    /// Appends the NWK counters each connect of the network uses: from (inclusive) and to
    /// (exclusive), twice, as the EZSP emulator writes NWK and APS.
    #[arg(long)]
    counter_log: Option<std::path::PathBuf>,
}
fn parse_ieee(value: &str) -> Result<u64, std::num::ParseIntError> {
    u64::from_str_radix(value.trim_start_matches("0x"), 16)
}
struct State {
    color: color_fixture::Color,
    /// Active-endpoint requests to the device so far: each starts an interview.
    interviews: u32,
    reporting: reporting_fixture::Reports,
    levels: BTreeMap<u8, u8>,
    switches: BTreeMap<u8, bool>,
    groups: BTreeSet<(u8, u16)>,
    bindings: BTreeSet<Vec<u8>>,
    scenes: BTreeMap<(u8, u16, u8), scene_fixture::Scene>,
    dropped: bool,
    rejected_removal: bool,
    announced: bool,
    channel: u8,
    channel_mask: u32,
    nwk_update_id: u8,
    channel_broadcasts: u8,
    radio: Radio,
    ota: ota_fixture::Client,
    /// The `--reply-flood` burst was sent; it is sent once per emulator process.
    reply_flooded: bool,
}
/// Persistent network parameters, written by creation and read back independently.
struct Radio {
    net: u8,
    /// The MAC address parameter (0x01), which a restore may write while offline.
    mac: u64,
    pan: u16,
    address: u16,
    aps_ext: [u8; 8],
    nwk_ext: [u8; 8],
    coordinator: u8,
    predefined: u8,
    tc: [u8; 8],
    /// Trust-center link keys by partner address (parameter 0x19); the firmware's default for
    /// any other partner is the well-known key.
    link_keys: BTreeMap<[u8; 8], [u8; 16]>,
    security: u8,
    key: [u8; 16],
    endpoint: Option<Vec<u8>>,
    connect_failures: u8,
    /// The NWK frame counter (parameter 0x27): every frame the connected network sends uses one.
    frame_counter: u32,
    /// Connects left whose network key reads back wrong (`--readback-faults`).
    readback_faults: u32,
    /// The network key reads back wrong until the network connects again.
    faulty: bool,
}
const WELL_KNOWN_LINK_KEY: &[u8; 16] = b"ZigBeeAlliance09";
impl Radio {
    /// The network connected: a fault is taken, and its traffic uses counters, which the
    /// counter log records.
    fn connected(&mut self, cli: &Cli) -> Result<()> {
        self.faulty = self.readback_faults > 0;
        self.readback_faults = self.readback_faults.saturating_sub(1);
        let from = self.frame_counter;
        self.frame_counter = from.wrapping_add(cli.traffic);
        if let Some(path) = &cli.counter_log {
            use std::io::Write;
            let to = self.frame_counter;
            writeln!(
                std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(path)?,
                "{from} {to} {from} {to}"
            )?;
        }
        Ok(())
    }
}
impl Radio {
    fn new(cli: &Cli) -> Self {
        if cli.blank {
            Self {
                net: 0,
                mac: cli.ieee,
                pan: 0xffff,
                address: 0xffff,
                aps_ext: [0xff; 8],
                nwk_ext: [0xff; 8],
                coordinator: 0,
                predefined: 0,
                tc: [0xff; 8],
                link_keys: BTreeMap::new(),
                security: 0,
                key: [0xff; 16],
                endpoint: None,
                connect_failures: u8::from(cli.fail_first_connect),
                frame_counter: cli.frame_counter,
                readback_faults: cli.readback_faults,
                faulty: false,
            }
        } else {
            Self {
                net: 2,
                mac: cli.ieee,
                pan: cli.pan_id,
                address: 0,
                aps_ext: cli.ieee.to_le_bytes(),
                nwk_ext: cli.ieee.to_le_bytes(),
                coordinator: 1,
                predefined: 1,
                tc: cli.ieee.to_le_bytes(),
                link_keys: BTreeMap::new(),
                security: 3,
                key: [0x5a; 16],
                endpoint: Some(vec![0, 1, 4, 1, 5, 0, 0, 0, 0]),
                connect_failures: 0,
                frame_counter: cli.frame_counter,
                readback_faults: cli.readback_faults,
                faulty: false,
            }
        }
    }
}
#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let cli = Arc::new(Cli::parse());
    if !cli.listen.ip().is_loopback() {
        bail!("emulator must bind loopback");
    }
    let listener = TcpListener::bind(cli.listen).await?;
    if let Some(path) = &cli.ready_file {
        let temporary = path.with_extension("partial");
        std::fs::write(&temporary, listener.local_addr()?.to_string())?;
        std::fs::rename(&temporary, path)?;
    }
    let state = Arc::new(Mutex::new(State {
        interviews: 0,
        reporting: Default::default(),
        color: color_fixture::Color::default(),
        levels: BTreeMap::from([(1, 127)]),
        switches: BTreeMap::from([(1, false), (2, false)]),
        ota: ota_fixture::Client::default(),
        groups: Default::default(),
        bindings: Default::default(),
        scenes: Default::default(),
        dropped: false,
        rejected_removal: false,
        announced: false,
        channel: 15,
        channel_mask: 1 << 15,
        nwk_update_id: 0,
        channel_broadcasts: 0,
        radio: Radio::new(&cli),
        reply_flooded: false,
    }));
    loop {
        let (stream, _) = listener.accept().await?;
        let state = state.clone();
        stream.set_nodelay(true)?;
        let cli = cli.clone();
        tokio::spawn(async move {
            let _ = serve(stream, cli, state).await;
        });
    }
}
async fn read(stream: &mut TcpStream) -> Result<Vec<u8>> {
    let mut raw = Vec::new();
    loop {
        match stream.read_u8().await? {
            0xc0 if raw.is_empty() => continue,
            0xc0 => break,
            0xdb => raw.push(match stream.read_u8().await? {
                0xdc => 0xc0,
                0xdd => 0xdb,
                _ => bail!("invalid escape"),
            }),
            b => raw.push(b),
        }
        if raw.len() > 514 {
            bail!("frame too large");
        }
    }
    if raw.len() < 7 {
        bail!("short frame");
    }
    let n = raw.len() - 2;
    if u16::from_le_bytes([raw[3], raw[4]]) as usize != n {
        bail!("invalid length");
    }
    let sum: u16 = raw[..n]
        .iter()
        .map(|b| *b as u16)
        .fold(0, u16::wrapping_add);
    if sum.wrapping_add(u16::from_le_bytes([raw[n], raw[n + 1]])) != 0 {
        bail!("invalid checksum");
    }
    raw.truncate(n);
    Ok(raw)
}
fn frame(command: u8, sequence: u8, status: u8, payload: &[u8]) -> Vec<u8> {
    let mut raw = vec![command, sequence, status];
    raw.extend(((payload.len() + 5) as u16).to_le_bytes());
    raw.extend(payload);
    raw
}
fn data_frame(command: u8, sequence: u8, status: u8, payload: &[u8]) -> Vec<u8> {
    let mut p = (payload.len() as u16).to_le_bytes().to_vec();
    p.extend(payload);
    frame(command, sequence, status, &p)
}
async fn send(stream: &mut TcpStream, cli: &Cli, raw: &[u8], corrupt: bool) -> Result<()> {
    let mut raw = raw.to_vec();
    let sum = raw.iter().map(|b| *b as u16).fold(0, u16::wrapping_add);
    raw.extend((0u16.wrapping_sub(sum) ^ u16::from(corrupt)).to_le_bytes());
    let mut wire = vec![0xc0];
    for b in raw {
        if b == 0xc0 {
            wire.extend([0xdb, 0xdc]);
        } else if b == 0xdb {
            wire.extend([0xdb, 0xdd]);
        } else {
            wire.push(b);
        }
    }
    wire.push(0xc0);
    if cli.fragment {
        for b in wire {
            stream.write_all(&[b]).await?;
            tokio::task::yield_now().await;
        }
    } else {
        stream.write_all(&wire).await?;
    }
    Ok(())
}
fn flags(net: u8, confirms: &VecDeque<Vec<u8>>, indications: &VecDeque<Vec<u8>>) -> u8 {
    0x20 | net
        | if confirms.is_empty() { 0 } else { 4 }
        | if indications.is_empty() { 0 } else { 8 }
}
async fn serve(mut stream: TcpStream, cli: Arc<Cli>, state: Arc<Mutex<State>>) -> Result<()> {
    let mut first = true;
    let mut queued = false;
    let mut announced = false;
    let mut confirms = VecDeque::new();
    let mut indications = VecDeque::new();
    // Failed confirmations held back until every indication queued before them was read.
    let mut withheld = VecDeque::new();
    loop {
        let p = read(&mut stream).await?;
        let mut net = {
            let mut s = state.lock().await;
            // Every APS request of a connected network goes out secured with the next counter.
            if p[0] == 0x12 && s.radio.net == 2 {
                s.radio.frame_counter = s.radio.frame_counter.wrapping_add(1);
            }
            s.radio.net
        };
        if cli.response_delay_ms > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(cli.response_delay_ms)).await;
        }
        if cli.queue_fixture && !queued && p[0] == 0x0a {
            for id in [7, 8] {
                confirms.push_back(vec![id, 2, 0x34, 0x12, 1, 1, 0]);
                let mut incoming = vec![2, 0, 0, 1, 4, 0x34, 0x12];
                incoming.extend(0x00124b0000000001u64.to_le_bytes());
                incoming.extend([
                    1, 4, 1, 6, 0, 7, 0, 0x18, id, 0x0a, 0, 0, 0x10, 1, 0, 0, 200, 216,
                ]);
                indications.push_back(incoming);
            }
            queued = true;
        }
        let mut response = match p[0] {
            7 => frame(7, p[1], 0, &[flags(net, &confirms, &indications), 0, 0]),
            0x0d => frame(0x0d, p[1], 0, &0x26780700u32.to_le_bytes()),
            0x0a => {
                if p.len() < 8 || u16::from_le_bytes([p[5], p[6]]) as usize != p.len() - 7 {
                    bail!("invalid parameter request");
                }
                let mut value = vec![p[7]];
                match p[7] {
                    1 => value.extend(state.lock().await.radio.mac.to_le_bytes()),
                    0x27 if !cli.no_frame_counter => {
                        value.extend(state.lock().await.radio.frame_counter.to_le_bytes())
                    }
                    0x19 => {
                        let partner: [u8; 8] = p
                            .get(8..16)
                            .and_then(|v| v.try_into().ok())
                            .ok_or_else(|| anyhow::anyhow!("link key partner required"))?;
                        let key = state
                            .lock()
                            .await
                            .radio
                            .link_keys
                            .get(&partner)
                            .copied()
                            .unwrap_or(*WELL_KNOWN_LINK_KEY);
                        value.extend(partner);
                        value.extend(key);
                    }
                    0x22 => value.extend([0x0b, 1]),
                    9 => value.push(state.lock().await.radio.coordinator),
                    7 => value.extend(state.lock().await.radio.address.to_le_bytes()),
                    5 => value.extend(state.lock().await.radio.pan.to_le_bytes()),
                    8 => value.extend(state.lock().await.radio.nwk_ext),
                    0x0b => value.extend(state.lock().await.radio.aps_ext),
                    0x0a => value.extend(state.lock().await.channel_mask.to_le_bytes()),
                    0x0e => value.extend(state.lock().await.radio.tc),
                    0x10 => value.push(state.lock().await.radio.security),
                    0x15 => value.push(state.lock().await.radio.predefined),
                    0x18 => {
                        if p.len() != 9 || p[8] != 0 {
                            bail!("network key index required");
                        }
                        value.push(0);
                        let key = {
                            let s = state.lock().await;
                            let mut key = s.radio.key;
                            if s.radio.faulty {
                                key[0] ^= 1;
                            }
                            key
                        };
                        value.extend(key);
                    }
                    0x1c => value.push(state.lock().await.channel),
                    0x24 => value.push(state.lock().await.nwk_update_id),
                    0x13 => {
                        if p.get(8) != Some(&0) {
                            bail!("endpoint index required");
                        }
                        let mut state = state.lock().await;
                        let Some(endpoint) = state.radio.endpoint.clone() else {
                            send(&mut stream, &cli, &data_frame(0x0a, p[1], 4, &[]), false).await?;
                            continue;
                        };
                        value.extend(&endpoint);
                        if state.radio.net == 2
                            && !announced
                            && (!cli.announce_once || !state.announced)
                        {
                            let mut a = vec![42, 0x34, 0x12];
                            a.extend(0x00124b0000000001u64.to_le_bytes());
                            a.push(0x8e);
                            indications.push_back(received(0, 0x13, 0, a));
                            announced = true;
                            state.announced = true;
                        }
                    }
                    _ => {
                        send(&mut stream, &cli, &data_frame(0x0a, p[1], 4, &[]), false).await?;
                        continue;
                    }
                }
                data_frame(0x0a, p[1], 0, &value)
            }
            0x0b if p.len() >= 9 && [0x0a, 0x24].contains(&p[7]) => {
                if cli.channel_mode == "reject" {
                    data_frame(0x0b, p[1], 1, &[p[7]])
                } else {
                    let mut s = state.lock().await;
                    if p[7] == 0x0a && p.len() == 12 {
                        s.channel_mask = u32::from_le_bytes(p[8..12].try_into()?);
                    } else if p[7] == 0x24 && p.len() == 9 {
                        s.nwk_update_id = p[8];
                    } else {
                        bail!("invalid channel parameter write");
                    }
                    data_frame(0x0b, p[1], 0, &[p[7]])
                }
            }
            0x08 => {
                // Change network state; reconnecting applies a written single-channel mask.
                let target = *p
                    .get(5)
                    .ok_or_else(|| anyhow::anyhow!("missing network state"))?;
                let mut s = state.lock().await;
                if target == 2 && s.radio.connect_failures > 0 && s.radio.pan != 0xffff {
                    s.radio.connect_failures -= 1;
                    frame(0x08, p[1], 1, &[target])
                } else {
                    if target == 2
                        && cli.channel_mode == "normal"
                        && s.channel_mask.count_ones() == 1
                    {
                        s.channel = s.channel_mask.trailing_zeros() as u8;
                    }
                    // A network forms only from a complete identity; reset values stay offline.
                    let was = s.radio.net;
                    if target == 0 || (s.radio.pan != 0xffff && s.radio.address == 0) {
                        s.radio.net = target;
                    }
                    if target == 2 && was != 2 && s.radio.net == 2 {
                        s.radio.connected(&cli)?;
                    }
                    if target == 2 && s.radio.net == 2 {
                        s.radio.nwk_ext = if s.radio.aps_ext == [0; 8] {
                            s.radio.mac.to_le_bytes()
                        } else {
                            s.radio.aps_ext
                        };
                    }
                    net = s.radio.net;
                    frame(0x08, p[1], 0, &[target])
                }
            }
            0x12 if p.len() >= 20 && p[9] == 2 => {
                // NWK broadcast from the ZDO endpoint: Mgmt_NWK_Update_req to every device or
                // Mgmt_Permit_Joining_req to all routers.
                let data = &p[7..];
                if data[1] != 0 || data[5] != 0 || data[6..8] != [0, 0] || data[10] != 0 {
                    bail!("unsupported broadcast");
                }
                let size = u16::from_le_bytes([data[11], data[12]]) as usize;
                if data.len() != 15 + size {
                    bail!("invalid broadcast length");
                }
                match (&data[3..5], &data[8..10]) {
                    ([0xfc, 0xff], [0x36, 0]) if size == 3 => {
                        let seconds = lifecycle_fixture::permit_payload(&data[14..16])?;
                        let audit = cli.pairing_audit.as_deref();
                        lifecycle_fixture::pairing_broadcast(audit, seconds)?;
                    }
                    ([0xff, 0xff], [0x38, 0]) if size == 7 && data[13 + 5] == 0xfe => {
                        state.lock().await.channel_broadcasts += 1;
                    }
                    _ => bail!("invalid broadcast"),
                }
                // Like every APS request response, this one starts with the device state.
                data_frame(
                    0x12,
                    p[1],
                    0,
                    &[flags(net, &confirms, &indications), data[0]],
                )
            }
            0x0b if p.len() >= 9 && p[7] == 0x27 && cli.no_frame_counter => {
                data_frame(0x0b, p[1], 4, &[p[7]])
            }
            0x0b if p.len() >= 9
                && [1, 5, 7, 9, 0x0b, 0x0e, 0x10, 0x13, 0x15, 0x18, 0x19, 0x27].contains(&p[7]) =>
            {
                let mut s = state.lock().await;
                // Identity parameters change only while the network is offline.
                if s.radio.net != 0 {
                    data_frame(0x0b, p[1], 1, &[p[7]])
                } else {
                    let v = &p[8..];
                    let r = &mut s.radio;
                    match (p[7], v.len()) {
                        (1, 8) => r.mac = u64::from_le_bytes(v.try_into()?),
                        (5, 2) => r.pan = u16::from_le_bytes([v[0], v[1]]),
                        (7, 2) => r.address = u16::from_le_bytes([v[0], v[1]]),
                        (9, 1) => r.coordinator = v[0],
                        (0x0b, 8) => r.aps_ext.copy_from_slice(v),
                        (0x0e, 8) => r.tc.copy_from_slice(v),
                        (0x10, 1) if v[0] <= 3 => r.security = v[0],
                        (0x13, 9..) if v[0] == 0 => r.endpoint = Some(v.to_vec()),
                        (0x15, 1) => r.predefined = v[0],
                        (0x18, 17) if v[0] == 0 => r.key.copy_from_slice(&v[1..]),
                        (0x19, 24) => {
                            r.link_keys.insert(v[..8].try_into()?, v[8..].try_into()?);
                        }
                        (0x27, 4) => r.frame_counter = u32::from_le_bytes(v.try_into()?),
                        _ => bail!("invalid network parameter write"),
                    }
                    data_frame(0x0b, p[1], 0, &[p[7]])
                }
            }
            0x0b => {
                if p.len() < 9 || ![0x21, 0x26].contains(&p[7]) {
                    bail!("unsupported parameter write");
                }
                if p[7] == 0x21 {
                    if p.len() != 9 {
                        bail!("invalid permit join request");
                    }
                    lifecycle_fixture::pairing(cli.pairing_audit.as_deref(), p[8])?;
                }
                data_frame(0x0b, p[1], 0, &[p[7]])
            }
            0x12 => {
                if p.len() < 28 || u16::from_le_bytes([p[5], p[6]]) as usize != p.len() - 7 {
                    bail!("invalid APS frame length");
                }
                let data = &p[7..];
                if data[1] != 0
                    || data[2] != 3
                    || (data[3..11] != 0x00124b0000000001u64.to_le_bytes()
                        && data[3..11] != 0x00124b000000c0dbu64.to_le_bytes())
                {
                    bail!("invalid APS destination");
                }
                let endpoint = data[11];
                let profile = u16::from_le_bytes([data[12], data[13]]);
                let cluster = u16::from_le_bytes([data[14], data[15]]);
                let source = data[16];
                let size = u16::from_le_bytes([data[17], data[18]]) as usize;
                // Transmit options: APS acknowledgement, optionally with APS security (0x01).
                if data.len() != 21 + size || size > 127 || data[19 + size] & !1 != 4 {
                    bail!("invalid APS payload/options");
                }
                let rf = &data[19..19 + size];
                let mut afterwards = vec![];
                let mut confirm_status = 0;
                if profile == 0 && source == 0 && endpoint == 0 {
                    let p = rf;
                    let mut reply = vec![p[0], 0];
                    match cluster {
                        0x34 => {
                            match lifecycle_fixture::leave(
                                &cli.leave_response,
                                cli.leave_audit.as_deref(),
                                &p[1..],
                            )? {
                                Some(status) => reply[1] = status,
                                None => reply.clear(),
                            }
                        }
                        0x36 => {
                            let seconds = lifecycle_fixture::permit_payload(&p[1..])?;
                            let audit = cli.pairing_audit.as_deref();
                            lifecycle_fixture::pairing_router(audit, 0x1234, seconds)?;
                        }
                        0 => {
                            if p.len() != 11 {
                                bail!("invalid address request");
                            }
                            reply.extend(&p[1..9]);
                            reply.extend([0x34, 0x12, 0, 0]);
                        }
                        2 => {
                            if p.len() != 3 || p[1..] != [0x34, 0x12] {
                                bail!("invalid node descriptor request");
                            }
                            // Router, 2.4 GHz, mains-powered FFD, manufacturer 0x1234, 82-byte
                            // buffers, stack compliance revision 22 (Zigbee 3.0).
                            reply.extend([0x34, 0x12, 0x01, 0x40, 0x8e, 0x34, 0x12, 0x52, 0x52]);
                            reply.extend([0x00, 0x00, 0x2c, 0x52, 0x00, 0x00]);
                        }
                        5 => {
                            if p.len() != 3 || p[1..] != [0x34, 0x12] {
                                bail!("invalid active endpoint request");
                            }
                            state.lock().await.interviews += 1;
                            reply.extend([0x34, 0x12, 2, 1, 2]);
                        }
                        4 => {
                            if p.len() != 4 || p[1..3] != [0x34, 0x12] || ![1, 2].contains(&p[3]) {
                                bail!("invalid simple descriptor request");
                            }
                            let clusters: &[u16] = if p[3] == 1 {
                                if cli.standard_capabilities {
                                    &[0, 1, 4, 5, 6, 8, 1024, 1026, 1029, 1030]
                                } else {
                                    &[0, 4, 5, 6, 1026]
                                }
                            } else {
                                &[4, 5, 6]
                            };
                            let mut clusters = clusters.to_vec();
                            if p[3] == 1 && cli.color_capabilities.is_some() {
                                clusters.push(0x0300);
                            }
                            let mut desc = vec![p[3], 4, 1, 0, 1, 0, clusters.len() as u8];
                            for c in clusters {
                                desc.extend(c.to_le_bytes());
                            }
                            let mut outputs: Vec<u16> = if cli.button_events {
                                vec![6, 8]
                            } else {
                                vec![]
                            };
                            if p[3] == 1 && cli.ota_client {
                                outputs.push(0x19);
                            }
                            desc.push(outputs.len() as u8);
                            for c in outputs {
                                desc.extend(c.to_le_bytes());
                            }
                            reply.extend([0x34, 0x12, desc.len() as u8]);
                            reply.extend(desc);
                        }
                        0x21 | 0x22 => {
                            let mode = *p
                                .get(12)
                                .ok_or_else(|| anyhow::anyhow!("truncated binding"))?;
                            let len = match mode {
                                1 => 14,
                                3 => 21,
                                _ => bail!("invalid binding mode"),
                            };
                            if p.len() != len + 1 {
                                bail!("invalid binding length");
                            }
                            let mut values = state.lock().await;
                            if cluster == 0x21 {
                                values.bindings.insert(p[1..].to_vec());
                            } else {
                                values.bindings.remove(&p[1..]);
                            }
                        }
                        0x31 => {
                            if p.len() != 2 || p[1] != 0 {
                                bail!("invalid neighbor table request");
                            }
                            reply.extend([1, 0, 1]);
                            reply.extend(0x00124b000000c0dbu64.to_le_bytes());
                            reply.extend(0x00124b0000000001u64.to_le_bytes());
                            reply.extend([0x34, 0x12, 0x12, 0, 1, 201]);
                        }
                        0x33 => {
                            if p.len() != 2 {
                                bail!("invalid binding table request");
                            }
                            let values = state.lock().await;
                            let entries = values
                                .bindings
                                .iter()
                                .skip(p[1] as usize)
                                .take(1)
                                .collect::<Vec<_>>();
                            reply.extend([values.bindings.len() as u8, p[1], entries.len() as u8]);
                            for entry in entries {
                                reply.extend(entry);
                            }
                        }
                        _ => bail!("unsupported ZDO fixture request"),
                    }
                    if !reply.is_empty() {
                        afterwards.push(received(0, cluster | 0x8000, 0, reply));
                    }
                } else if profile == 0x0104
                    && source == 1
                    && (1..=240).contains(&endpoint)
                    && rf.len() >= 3
                {
                    let zcl = rf;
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
                                frame[1..3].copy_from_slice(&[0xfd, 0xff]);
                            }
                            if cli.button_delivery == "group" {
                                frame[0] = 1;
                                frame[1] = 1;
                            }
                            afterwards.push(frame);
                        }
                    }
                    let mut values = state.lock().await;
                    if button_fixture::response(
                        cli.button_response_audit.as_deref(),
                        cluster,
                        endpoint,
                        zcl,
                    )? {
                    } else if cli.reply_flood
                        && values.reply_flooded
                        && data[3..11] == 0x00124b0000000001u64.to_le_bytes()
                        && endpoint == 1
                        && cluster == 0x0020
                        && zcl[0] & 0x0f == 0x01
                        && zcl[2..] == [0, 0, 0, 0]
                    {
                        // The sleepy device never acknowledges the Check-in Response and
                        // answers nothing: confirm status 0xE9, MAC no acknowledgement.
                        confirm_status = 0xe9;
                    } else if cli.ota_client && cluster == 0x19 && endpoint == 1 {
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
                            && data[3..11] == 0x00124b0000000001u64.to_le_bytes()
                        {
                            // After its answer the device sends its burst, once per process.
                            values.reply_flooded = true;
                            afterwards.extend(reply_flood());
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

                        afterwards.push(incoming(
                            cluster,
                            endpoint,
                            vec![0x18, seq, 0x0b, command, 0],
                        ));
                        afterwards.push(incoming(
                            cluster,
                            endpoint,
                            vec![0x18, seq, 0x0a, 0, 0, 0x20, level],
                        ));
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
                            let group = word(zcl, 4)?;
                            let present = values.groups.contains(&(endpoint, group));
                            data.extend([0xff, u8::from(present)]);
                            if present {
                                data.extend(group.to_le_bytes());
                            }
                        } else {
                            if zcl.len() != if command == 0 { 6 } else { 5 } {
                                bail!("invalid group mutation");
                            }
                            let group = word(zcl, 3)?;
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
                        afterwards.push(incoming(cluster, endpoint, data));
                    } else if cluster == 5
                        && zcl[0] & 3 == 1
                        && matches!(command, 0 | 1 | 2 | 4 | 5)
                    {
                        if zcl.len() < 6 {
                            bail!("truncated scene request");
                        }
                        let group = word(zcl, 3)?;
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
                                let color = (endpoint == 1
                                    && cli.color_capabilities.unwrap_or(0) != 0)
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
                                (0, 4) | (0, 5) | (0, 0x4000) => {
                                    let text = if id == 0x4000 {
                                        "1.2.3"
                                    } else if id == 4 {
                                        "zeesm protocol fixture"
                                    } else {
                                        "deCONZ two-channel relay"
                                    };
                                    data.extend([0, 0x42, text.len() as u8]);
                                    data.extend(text.as_bytes());
                                }
                                _ => data.push(0x86),
                            }
                        }
                        if !(cluster == 0 && values.interviews > 1 && cli.drop_reinterview_identity)
                        {
                            afterwards.push(incoming(cluster, endpoint, data));
                        }
                    } else {
                        afterwards.push(incoming(
                            cluster,
                            endpoint,
                            vec![0x18, seq, 0x0b, command, 0x81],
                        ));
                    }
                } else {
                    bail!("invalid explicit request");
                }

                let mut confirmation = vec![data[0], 3];
                confirmation.extend(&data[3..11]);
                confirmation.extend([endpoint, source, confirm_status, 0, 0, 0, 0]);
                if confirm_status != 0 && !indications.is_empty() {
                    // The failure follows the device's reports still queued for the host.
                    withheld.push_back(confirmation);
                } else {
                    confirms.push_back(confirmation);
                }
                indications.extend(afterwards);
                data_frame(
                    0x12,
                    p[1],
                    0,
                    &[flags(net, &confirms, &indications), data[0]],
                )
            }
            4 | 0x17 => {
                let mut body = if p[0] == 4 {
                    confirms.pop_front()
                } else {
                    if p[5..] != [1, 0, 4] {
                        bail!("both source addresses required");
                    }
                    indications.pop_front()
                }
                .ok_or_else(|| anyhow::anyhow!("empty firmware queue"))?;
                // Withheld failures become readable once the last indication before them is.
                if indications.is_empty() {
                    confirms.append(&mut withheld);
                }
                body.insert(0, flags(net, &confirms, &indications));
                data_frame(p[0], p[1], 0, &body)
            }
            _ => bail!("unsupported request"),
        };
        if cli.wrong_command {
            response[0] ^= 1;
        }
        if first {
            send(
                &mut stream,
                &cli,
                &frame(0x0e, 99, 0, &[flags(net, &confirms, &indications), 0]),
                false,
            )
            .await?;
        }
        send(
            &mut stream,
            &cli,
            &response,
            first && cli.corrupt_first_response,
        )
        .await?;
        first = false;
        if !confirms.is_empty() || !indications.is_empty() {
            send(
                &mut stream,
                &cli,
                &frame(0x0e, 99, 0, &[flags(net, &confirms, &indications), 0]),
                false,
            )
            .await?;
        }
    }
}

fn word(p: &[u8], offset: usize) -> Result<u16> {
    if p.len() < offset + 2 {
        bail!("truncated fixture field");
    }
    Ok(u16::from_le_bytes([p[offset], p[offset + 1]]))
}
fn received(endpoint: u8, cluster: u16, profile: u16, payload: Vec<u8>) -> Vec<u8> {
    let mut data = vec![2, 0, 0, if profile == 0 { 0 } else { 1 }, 4];
    data.extend(if cluster == 0x8031 {
        [0, 0]
    } else {
        [0x34, 0x12]
    });
    data.extend(
        if cluster == 0x8031 {
            0x00124b000000c0dbu64
        } else {
            0x00124b0000000001u64
        }
        .to_le_bytes(),
    );
    data.push(endpoint);
    data.extend(profile.to_le_bytes());
    data.extend(cluster.to_le_bytes());
    data.extend((payload.len() as u16).to_le_bytes());
    data.extend(payload);
    data.extend([0, 0, 200, 0, 0, 0, 0, 216]);
    data
}
fn incoming(cluster: u16, endpoint: u8, payload: Vec<u8>) -> Vec<u8> {
    received(endpoint, cluster, 0x0104, payload)
}
/// The `--reply-flood` burst from the device's endpoint 1, one APS data indication each: a
/// Poll Control check-in, then 100 Temperature Measurement reports from 20.00 to 20.99 °C.
fn reply_flood() -> Vec<Vec<u8>> {
    let mut frames = vec![incoming(0x0020, 1, vec![0x19, 0x51, 0x00])];
    for (seq, value) in (0u8..100).zip(2000i16..) {
        let [lo, hi] = value.to_le_bytes();
        let report = vec![0x18, seq, 0x0a, 0, 0, 0x29, lo, hi];
        frames.push(incoming(0x0402, 1, report));
    }
    frames
}
