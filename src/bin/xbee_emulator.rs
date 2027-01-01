#[path = "fixtures/color.rs"]
mod color_fixture;
#[path = "fixtures/lifecycle.rs"]
mod lifecycle_fixture;
#[path = "fixtures/scenes.rs"]
mod scene_fixture;
// Independent Digi API fixture. Framing deliberately does not use the daemon codec.
#[path = "fixtures/button.rs"]
mod button_fixture;
#[path = "fixtures/ota_reactive.rs"]
mod ota_fixture;
#[path = "fixtures/reporting.rs"]
mod reporting_fixture;
use anyhow::{Result, bail};
use clap::Parser;
use std::{
    collections::{BTreeMap, BTreeSet},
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
    /// Channel-change behavior: follow the broadcast and scan-channel write, refuse, or ignore.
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
    #[arg(long, default_value = "127.0.0.1:9091")]
    listen: SocketAddr,
    #[arg(long,default_value_t=2,value_parser=clap::value_parser!(u8).range(1..=2))]
    api_mode: u8,
    #[arg(long)]
    fragment: bool,
    #[arg(long)]
    drop_first_toggle_reply: bool,
    #[arg(long)]
    misaddress_first_toggle_reply: bool,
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
    #[arg(long, default_value_t = 0)]
    response_delay_ms: u64,
    /// Start as a factory router-role radio that is not in any network, for network creation.
    #[arg(long)]
    blank: bool,
    /// Lose power at the first queued-parameter write: the queue is discarded unapplied.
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
    pending_channel: Option<(std::time::Instant, u8)>,
    channel_broadcasts: u8,
    radio: Radio,
    ota: ota_fixture::Client,
    /// The `--reply-flood` burst was sent; it is sent once per emulator process.
    reply_flooded: bool,
}
/// Persistent network parameters; queued values apply together with the next immediate command.
struct Radio {
    ce: u8,
    ai: u8,
    id: u64,
    ii: u16,
    op: u64,
    oi: u16,
    zs: u8,
    ee: u8,
    eo: u8,
    nj: u8,
    sc: u16,
    ky: Vec<u8>,
    nk: Vec<u8>,
    queue: Vec<([u8; 2], Vec<u8>)>,
    forming: u8,
    power_failures: u8,
}
const IEEE: u64 = 0x0013a200407e1113;
impl Radio {
    fn new(cli: &Cli) -> Self {
        let mut r = Self {
            ce: 1,
            ai: 0,
            id: IEEE,
            ii: cli.pan_id,
            op: IEEE,
            oi: cli.pan_id,
            zs: 2,
            ee: 1,
            eo: 2,
            nj: 0,
            sc: 1 << 4,
            ky: vec![],
            nk: vec![],
            queue: vec![],
            forming: 0,
            power_failures: u8::from(cli.fail_first_connect),
        };
        if cli.blank {
            (r.ce, r.ai, r.id, r.ii, r.op, r.oi) = (0, 0x22, 0, 0xffff, 0, 0xffff);
            (r.zs, r.ee, r.eo, r.nj, r.sc) = (0, 0, 0, 0xff, 0x7fff);
        }
        r
    }
    /// Apply queued values; enabling the coordinator role forms the configured network.
    fn apply(&mut self, channel: &mut u8) -> Result<bool> {
        let mut form = false;
        for (command, v) in std::mem::take(&mut self.queue) {
            match (&command, v.len()) {
                (b"ID", 8) => self.id = u64::from_be_bytes(v.try_into().unwrap()),
                (b"II", 2) => self.ii = u16::from_be_bytes([v[0], v[1]]),
                (b"ZS", 1) => self.zs = v[0],
                (b"SC", 2) => self.sc = u16::from_be_bytes([v[0], v[1]]),
                (b"EE", 1) => self.ee = v[0],
                (b"EO", 1) => self.eo = v[0],
                (b"KY", 16) => self.ky = v,
                (b"NK", 16) => self.nk = v,
                (b"NJ", 1) => self.nj = v[0],
                (b"CE", 1) => {
                    form |= v[0] == 1 && self.ce == 0;
                    self.ce = v[0];
                }
                _ => bail!("invalid queued parameter"),
            }
        }
        if form {
            if self.sc == 0 || self.ii == 0xffff || self.id == 0 || self.nk.len() != 16 {
                bail!("incomplete fixture formation");
            }
            *channel = 11 + self.sc.trailing_zeros() as u8;
            (self.op, self.oi, self.ai, self.forming) = (self.id, self.ii, 0xff, 2);
        }
        Ok(form)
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
        pending_channel: None,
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
async fn read(stream: &mut TcpStream, escaped: bool) -> Result<Vec<u8>> {
    if stream.read_u8().await? != 0x7e {
        bail!("delimiter required");
    }
    let mut body = Vec::new();
    let mut length = None;
    let mut escape = false;
    loop {
        let mut b = stream.read_u8().await?;
        if escaped && !escape && b == 0x7d {
            escape = true;
            continue;
        }
        if escape {
            b ^= 0x20;
            escape = false;
        }
        body.push(b);
        if body.len() == 2 {
            let n = u16::from_be_bytes([body[0], body[1]]) as usize;
            if !(1..=512).contains(&n) {
                bail!("invalid frame length");
            }
            length = Some(n);
        }
        if length.is_some_and(|n| body.len() == n + 3) {
            break;
        }
    }
    if body[2..].iter().fold(0u8, |a, b| a.wrapping_add(*b)) != 0xff {
        bail!("checksum mismatch");
    }
    Ok(body[2..body.len() - 1].to_vec())
}
async fn send(stream: &mut TcpStream, cli: &Cli, data: &[u8], corrupt: bool) -> Result<()> {
    let mut body = (data.len() as u16).to_be_bytes().to_vec();
    body.extend(data);
    body.push(
        0xffu8.wrapping_sub(data.iter().fold(0u8, |a, b| a.wrapping_add(*b))) ^ u8::from(corrupt),
    );
    let mut bytes = vec![0x7e];
    for b in body {
        if cli.api_mode == 2 && [0x7e, 0x7d, 0x11, 0x13].contains(&b) {
            bytes.extend([0x7d, b ^ 0x20]);
        } else {
            bytes.push(b);
        }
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

fn word(p: &[u8], offset: usize) -> Result<u16> {
    if p.len() < offset + 2 {
        bail!("truncated fixture field");
    }
    Ok(u16::from_le_bytes([p[offset], p[offset + 1]]))
}
fn received(endpoint: u8, cluster: u16, profile: u16, payload: Vec<u8>) -> Vec<u8> {
    let mut f = vec![0x91];
    f.extend(
        if cluster == 0x8031 {
            0x0013a200407e1113u64
        } else {
            0x00124b0000000001u64
        }
        .to_be_bytes(),
    );
    f.extend(if cluster == 0x8031 { 0u16 } else { 0x1234u16 }.to_be_bytes());
    f.extend([endpoint, if profile == 0 { 0 } else { 1 }]);
    f.extend(cluster.to_be_bytes());
    f.extend(profile.to_be_bytes());
    f.push(1);
    f.extend(payload);
    f
}
fn incoming(cluster: u16, endpoint: u8, payload: Vec<u8>) -> Vec<u8> {
    received(endpoint, cluster, 0x0104, payload)
}
/// The `--reply-flood` burst from the device's endpoint 1, one Explicit RX Indicator each: a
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
async fn serve(mut stream: TcpStream, cli: Arc<Cli>, state: Arc<Mutex<State>>) -> Result<()> {
    let mut first = true;
    let mut announced = false;
    loop {
        let request = read(&mut stream, cli.api_mode == 2).await?;
        if cli.response_delay_ms > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(cli.response_delay_ms)).await;
        }
        let mut afterwards = vec![];
        if request[0] == 9 && request.len() >= 4 {
            let mut s = state.lock().await;
            if s.radio.power_failures > 0 {
                s.radio.power_failures -= 1;
                s.radio.queue.clear();
                bail!("fixture power loss");
            }
            s.radio
                .queue
                .push(([request[2], request[3]], request[4..].to_vec()));
            send(
                &mut stream,
                &cli,
                &[0x88, request[1], request[2], request[3], 0],
                false,
            )
            .await?;
            continue;
        }
        if request[0] == 0x24 {
            // Register Joining Device: 64-bit address, reserved 0xFFFE, key options, then a
            // 16-byte install code with its CRC (options 1) or a link key (options 0).
            if request.len() < 13 || request[10..12] != [0xff, 0xfe] {
                bail!("invalid joining device registration");
            }
            let key = &request[13..];
            let kind = match request[12] {
                1 if key.len() == 18 && zeesm::install_code::check(key).is_ok() => "code 18",
                0 if key.len() == 16 => "key",
                _ => bail!("unsupported joining device registration"),
            };
            let ieee = u64::from_be_bytes(request[2..10].try_into()?);
            lifecycle_fixture::install_code(cli.pairing_audit.as_deref(), ieee, kind)?;
            send(&mut stream, &cli, &[0xa4, request[1], 0], false).await?;
            continue;
        }
        if request[0] == 8 {
            let mut s = state.lock().await;
            let mut channel = s.channel;
            if s.radio.apply(&mut channel)? {
                afterwards.push(vec![0x8a, 6]);
            }
            s.channel = channel;
        }
        let response = if request[0] == 8 && request.len() >= 4 {
            let command = &request[2..4];
            let value = match command {
                b"VR" => vec![0x40, 0x6d],
                b"AP" => vec![cli.api_mode],
                b"NP" => vec![0, 84],
                b"AI" => {
                    let mut s = state.lock().await;
                    if s.radio.forming > 0 {
                        s.radio.forming -= 1;
                        if s.radio.forming == 0 {
                            s.radio.ai = 0;
                        }
                        vec![0xff]
                    } else {
                        vec![s.radio.ai]
                    }
                }
                b"CE" => vec![state.lock().await.radio.ce],
                b"MY" => {
                    let s = state.lock().await;
                    if s.radio.ce == 1 && s.radio.ai == 0 {
                        vec![0, 0]
                    } else {
                        vec![0xff, 0xfe]
                    }
                }
                b"WR" if request.len() == 4 => vec![],
                // Network reset: a router leaves; a coordinator forms again from its settings.
                b"NR" if request.len() == 5 && request[4] == 0 => {
                    let mut s = state.lock().await;
                    let r = &mut s.radio;
                    if r.ce == 0 {
                        (r.ai, r.op, r.oi) = (0x22, 0, 0xffff);
                        afterwards.push(vec![0x8a, 3]);
                    } else {
                        (r.op, r.oi, r.ai, r.forming) = (r.id, r.ii, 0xff, 2);
                        afterwards.push(vec![0x8a, 6]);
                    }
                    vec![]
                }
                b"II" if request.len() == 4 => state.lock().await.radio.ii.to_be_bytes().to_vec(),
                b"ID" if request.len() == 4 => state.lock().await.radio.id.to_be_bytes().to_vec(),
                b"ZS" if request.len() == 4 => vec![state.lock().await.radio.zs],
                b"EE" if request.len() == 4 => vec![state.lock().await.radio.ee],
                b"EO" if request.len() == 4 => vec![state.lock().await.radio.eo],
                // Digi firmware never returns the configured network key.
                b"NK" if request.len() == 4 => vec![0],
                b"NJ" if request.len() == 4 => vec![state.lock().await.radio.nj],
                // Energy detect: strongest signal per channel 11-26 as -dBm magnitudes.
                b"ED" if request.len() == 5 && (1..=3).contains(&request[4]) => {
                    vec![
                        57, 54, 61, 63, 85, 49, 45, 50, 56, 81, 67, 61, 64, 70, 87, 89,
                    ]
                }
                b"CH" => {
                    let mut s = state.lock().await;
                    if let Some((at, channel)) = s.pending_channel
                        && at <= std::time::Instant::now()
                    {
                        s.channel = channel;
                        s.pending_channel = None;
                    }
                    vec![s.channel]
                }
                b"SC" => {
                    if request.len() != 6 {
                        bail!("invalid scan channel write");
                    }
                    let mask = u16::from_be_bytes([request[4], request[5]]);
                    if mask.count_ones() != 1 {
                        bail!("scan channels must name one channel");
                    }
                    if cli.channel_mode == "reject" {
                        send(&mut stream, &cli, &[0x88, request[1], b'S', b'C', 1], false).await?;
                        continue;
                    }
                    let mut s = state.lock().await;
                    if cli.channel_mode == "normal" && s.channel_broadcasts > 0 {
                        s.pending_channel = Some((
                            std::time::Instant::now() + std::time::Duration::from_secs(1),
                            11 + mask.trailing_zeros() as u8,
                        ));
                    }
                    vec![]
                }
                b"SH" => vec![0, 0x13, 0xa2, 0],
                b"SL" => vec![0x40, 0x7e, 0x11, 0x13],
                b"OP" => state.lock().await.radio.op.to_be_bytes().to_vec(),
                b"OI" => state.lock().await.radio.oi.to_be_bytes().to_vec(),
                b"AO" => {
                    if request.get(4) != Some(&1) {
                        bail!("explicit output without ZDO pass through required");
                    }
                    let mut state = state.lock().await;
                    if !announced && (!cli.announce_once || !state.announced) {
                        let mut p = vec![42, 0x34, 0x12];
                        p.extend(0x00124b0000000001u64.to_le_bytes());
                        p.push(0x8e);
                        afterwards.push(received(0, 0x13, 0, p));
                        announced = true;
                        state.announced = true;
                    }
                    vec![]
                }
                b"NJ" => {
                    if request.len() != 5 {
                        bail!("invalid permit join request");
                    }
                    lifecycle_fixture::pairing(cli.pairing_audit.as_deref(), request[4])?;
                    state.lock().await.radio.nj = request[4];
                    vec![]
                }
                _ => bail!("unsupported AT command"),
            };
            let mut response = vec![0x88, request[1], command[0], command[1], 0];
            response.extend(value);
            if cli.wrong_command {
                response[2] ^= 1;
            }
            response
        } else if request[0] == 0x11
            && request.len() >= 21
            && request[2..10] == 0xffffu64.to_be_bytes()
        {
            // Broadcast Mgmt_NWK_Update_req from the ZDO endpoint.
            let cluster = u16::from_be_bytes([request[14], request[15]]);
            let payload = &request[20..];
            if request[10..12] != [0xff, 0xfe]
                || cluster != 0x38
                || payload.len() != 7
                || payload[5] != 0xfe
            {
                bail!("unsupported broadcast");
            }
            state.lock().await.channel_broadcasts += 1;
            vec![0x8b, request[1], 0xff, 0xfe, 0, 0, 0]
        } else if request[0] == 0x11
            && request.len() >= 21
            && request[2..10] == 0xfffcu64.to_be_bytes()
        {
            // Broadcast Mgmt_Permit_Joining_req to all routers from the ZDO endpoint.
            let cluster = u16::from_be_bytes([request[14], request[15]]);
            let payload = &request[20..];
            if request[10..12] != [0xff, 0xfc]
                || request[12..14] != [0, 0]
                || cluster != 0x36
                || payload.len() != 3
            {
                bail!("unsupported router broadcast");
            }
            let seconds = lifecycle_fixture::permit_payload(&payload[1..])?;
            lifecycle_fixture::pairing_broadcast(cli.pairing_audit.as_deref(), seconds)?;
            vec![0x8b, request[1], 0xff, 0xfc, 0, 0, 0]
        } else if request[0] == 0x11 && request.len() >= 21 {
            if request[10..12] != [0x12, 0x34]
                && request[10..12] != [0xff, 0xfe]
                && request[10..12] != [0, 0]
            {
                bail!("incorrect fixture destination");
            }
            let cluster = u16::from_be_bytes([request[14], request[15]]);
            let profile = u16::from_be_bytes([request[16], request[17]]);
            let mut delivery = 0;
            if profile == 0 && request[12..14] == [0, 0] {
                let p = &request[20..];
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
                        reply.extend(0x0013a200407e1113u64.to_le_bytes());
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
                && request[12] == 1
                && (1..=240).contains(&request[13])
                && request.len() >= 23
            {
                let endpoint = request[13];
                let cluster = u16::from_be_bytes([request[14], request[15]]);
                let zcl = &request[20..];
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
                        if cli.button_delivery != "unicast" {
                            frame[17] |= 2;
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
                    && request[2..10] == 0x00124b0000000001u64.to_be_bytes()
                    && endpoint == 1
                    && cluster == 0x0020
                    && zcl[0] & 0x0f == 0x01
                    && zcl[2..] == [0, 0, 0, 0]
                {
                    // The sleepy device never acknowledges the Check-in Response and answers
                    // nothing: delivery status 0x21, network ACK failure.
                    delivery = 0x21;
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
                    if command == 2 && cli.misaddress_first_toggle_reply && !values.dropped {
                        values.dropped = true;
                        let mut wrong =
                            incoming(cluster, endpoint, vec![0x18, seq, 0x0b, command, 0]);
                        wrong[8] ^= 1;
                        send(
                            &mut stream,
                            &cli,
                            &[0x8b, request[1], 0x12, 0x34, 0, 0, 0],
                            false,
                        )
                        .await?;
                        send(&mut stream, &cli, &wrong, false).await?;
                        continue;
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
                        && request[2..10] == 0x00124b0000000001u64.to_be_bytes()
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
                } else if cluster == 5 && zcl[0] & 3 == 1 && matches!(command, 0 | 1 | 2 | 4 | 5) {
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
                                    "XBee two-channel relay"
                                };
                                data.extend([0, 0x42, text.len() as u8]);
                                data.extend(text.as_bytes());
                            }
                            _ => data.push(0x86),
                        }
                    }
                    if !(cluster == 0 && values.interviews > 1 && cli.drop_reinterview_identity) {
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
            // A failed delivery follows the burst's reports: all of them were written before
            // this request was read.
            vec![0x8b, request[1], request[10], request[11], 0, delivery, 0]
        } else {
            bail!("unsupported API frame");
        };
        if first {
            send(
                &mut stream,
                &cli,
                &[0x88, 0, 0x56, 0x52, 0, 0xff, 0xff],
                false,
            )
            .await?;
            send(&mut stream, &cli, &[0x8a, 2], false).await?;
        }
        send(
            &mut stream,
            &cli,
            &response,
            first && cli.corrupt_first_response,
        )
        .await?;
        first = false;
        for frame in afterwards {
            send(&mut stream, &cli, &frame, false).await?;
        }
    }
}
