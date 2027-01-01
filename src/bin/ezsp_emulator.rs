#[path = "fixtures/color.rs"]
mod color_fixture;
#[path = "fixtures/lifecycle.rs"]
mod lifecycle_fixture;
#[path = "fixtures/ezsp_restore.rs"]
mod restore_fixture;
#[path = "fixtures/scenes.rs"]
mod scene_fixture;
#[path = "fixtures/ezsp_security.rs"]
mod security_fixture;
// Independent ASH/NCP fixture. Link loss and duplicate frames are explicit fault modes.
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
use anyhow::{Result, bail, ensure};
use clap::Parser;
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    net::SocketAddr,
    sync::Arc,
    time::Duration,
};
use tokio::sync::Mutex;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};
#[derive(Parser)]
struct Cli {
    #[arg(long)]
    restore_audit: Option<std::path::PathBuf>,
    #[arg(long, default_value="normal", value_parser=["normal","reject-key","child-token-mismatch","low-counter","wrong-readback-key","small-table","token-layout","ahead-counters","lost-readback","occupied","no-aps-counter","hidden-ahead-counters"])]
    restore_mode: String,
    /// Frames a restored network sends each time networking starts on it (formation, or
    /// networkInit after a reset), advancing both outgoing counters.
    #[arg(long, default_value_t = 0)]
    traffic: u32,
    /// The first formations of a restore export a wrong network key at readback, one each;
    /// an erase keeps the rest, unlike `--restore-mode wrong-readback-key`.
    #[arg(long, default_value_t = 0)]
    readback_faults: u32,
    /// Appends the outgoing counters each networking start of a restored network uses.
    #[arg(long)]
    counter_log: Option<std::path::PathBuf>,
    #[arg(long, default_value="normal", value_parser=["normal","reject","changed-network","truncated"])]
    power_mode: String,
    /// Channel-change behavior: follow the broadcast, refuse it, or accept it without moving.
    #[arg(long, default_value="normal", value_parser=["normal","reject","ignore"])]
    channel_mode: String,
    /// Energy scan: report every channel, refuse the scan, or stop after the first eight
    /// channels so the host has to scan the rest again.
    #[arg(long, default_value="normal", value_parser=["normal","reject","partial"])]
    scan_mode: String,
    #[arg(long)]
    security_input: Option<std::path::PathBuf>,
    #[arg(long, default_value="normal", value_parser=["normal","alternate","changed-key","truncated-key","key-denied","missing-counter","duplicate-key","wrong-trust-center","transient","transient-last","green-power","oversized","counter-regression","aps-counter-regression","changed-child","stopped-counter-regression","stopped-token-layout","stopped-identity-changed","receive-counter-reset","zigbee4-keys","authentication-token","key-table-nearly-full"])]
    backup_mode: String,
    #[arg(long,default_value_t=0,value_parser=clap::value_parser!(u64).range(0..=1000))]
    backup_delay_ms: u64,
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
    /// Record trust-center join policy and transient joining-key changes.
    #[arg(long)]
    trust_center_audit: Option<std::path::PathBuf>,
    #[arg(long)]
    ready_file: Option<std::path::PathBuf>,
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
    #[arg(long, default_value="normal", value_parser=["normal","reject"])]
    ota_mode: String,
    #[arg(long)]
    ota_received: Option<std::path::PathBuf>,
    /// The fixture device is a sleepy OTA client (fixtures/sleepy_ota.rs and sleepy_parent.rs)
    /// that wakes with a temperature report or a Poll Control check-in, writing what it did to
    /// the sleepy OTA log.
    #[arg(long, value_parser = sleepy_ota::Wake::parse, requires = "sleepy_ota_log")]
    sleepy_ota: Option<sleepy_ota::Wake>,
    #[arg(long)]
    sleepy_ota_log: Option<std::path::PathBuf>,
    /// How often the sleepy OTA client wakes, once it fell asleep.
    #[arg(long, default_value_t = 14_000)]
    sleepy_ota_period_ms: u64,
    #[arg(long, default_value="unicast", value_parser=["unicast", "broadcast", "group"])]
    button_delivery: String,
    #[arg(long)]
    invalid_standard_values: bool,
    #[arg(long, default_value = "127.0.0.1:9093")]
    listen: SocketAddr,
    /// Also serve the parts of the EZSP host protocol that other host applications (bellows)
    /// use and zeesm's backend does not: custom frames, values, configuration values and
    /// policies the fixtures do not model are answered with an error status or a default
    /// instead of ending the session; any endpoint registration is accepted; networkInit needs
    /// no endpoint registered in the same session and reports a blank radio as NOT_JOINED;
    /// stackStatusHandler reports the network up after networkInit and formNetwork and down
    /// after leaveNetwork; the board's manufacturing strings, the NCP's restored-EUI64 token
    /// key (absent here), child entries past the table and the address table are answered.
    #[arg(long)]
    full_host_protocol: bool,
    #[arg(long)]
    fragment: bool,
    #[arg(long)]
    echo_fixture: bool,
    #[arg(long, default_value_t = 19)]
    protocol_version: u8,
    #[arg(long)]
    drop_first_toggle_reply: bool,
    #[arg(long)]
    reject_first_group_removal: bool,
    #[arg(long)]
    announce_once: bool,
    /// After the first start, the device comes back with a trust-center rejoin report
    /// (trustCenterJoinHandler) instead of an announcement: `secured` (status 0) or
    /// `trust-center` (status 3, the network key sent again).
    #[arg(long, default_value = "announce", value_parser = ["announce", "secured", "trust-center"])]
    rejoin: String,
    /// The device's Basic manufacturer name and model identifier, as `manufacturer:model`
    /// (the protocol fixture's own names by default).
    #[arg(long, value_parser = device_identity)]
    device_identity: Option<(String, String)>,
    /// After it accepts a network leave, the device announces itself again at its address
    /// 1.5 s later, as a device that left joins back; the NCP reports no leave.
    #[arg(long)]
    return_after_leave: bool,
    /// The device leaves the network by itself once this file exists (checked every 100 ms
    /// once the device has no announcement still to send, then deleted): the NCP reports it
    /// left (trustCenterJoinHandler, status 2). With `--return-after-leave` it announces itself
    /// again 1.5 s later.
    #[arg(long)]
    leave_file: Option<std::path::PathBuf>,
    /// The device that left (`--leave-file`) announces itself again 1.5 s after the network
    /// next permits joining, as a device that is reset or powered again while it may join.
    #[arg(long)]
    return_when_permitted: bool,
    /// While this file exists, the device's answer to an Active Endpoints request (an
    /// interview's second step) waits, and the file then says `held`; the answer goes out once
    /// the file is gone (checked every 50 ms).
    #[arg(long)]
    hold_interview: Option<std::path::PathBuf>,
    /// The device resets when it leaves: its group memberships, bindings and stored scenes
    /// are gone when it returns.
    #[arg(long)]
    reset_on_leave: bool,
    /// Attribute reports sent right after networkInit, before the device announcement, to
    /// fill the host's callback queue while it is still attaching.
    #[arg(long, default_value_t = 0, value_parser = clap::value_parser!(u16).range(0..=120))]
    attach_reports: u16,
    /// Pause before each of those reports, so the response queued behind them arrives late.
    #[arg(long, default_value_t = 0)]
    attach_report_delay_ms: u64,
    /// Never answer this EZSP command (frame ID), like an NCP that lost a request.
    #[arg(long)]
    unanswered: Option<u16>,
    /// After version negotiation, send an attribute report every this many milliseconds.
    #[arg(long, default_value_t = 0)]
    chatter_ms: u64,
    /// Like a sleeping child the NCP address table no longer holds: the address lookup
    /// fails, and the device wakes and sends an unsolicited on/off report instead.
    #[arg(long)]
    sleeping_device: bool,
    /// Like a router several hops away the NCP tables no longer hold: the address lookup
    /// fails, and the device answers a broadcast network address request itself, in a frame
    /// whose sender the NCP cannot name.
    #[arg(long)]
    unknown_router: bool,
    #[arg(long, default_value_t = 6754)]
    pan_id: u16,
    #[arg(long)]
    wrong_command: bool,
    #[arg(long)]
    stale_sequence: bool,
    #[arg(long)]
    overflow_response: bool,
    /// After the first On/Off command to endpoint 2, the response to that command carries
    /// the overflow bit, as an NCP that dropped a frame for lack of buffers.
    #[arg(long)]
    overflow_once: bool,
    /// A sleepy device that never acknowledges the coordinator's reply: after the first
    /// On/Off command to endpoint 2 it sends a Poll Control check-in and 100 temperature
    /// reports, and the NCP reports the Check-in Response undelivered after them.
    #[arg(long)]
    reply_flood: bool,
    /// What lookupEui64ByNodeId answers for the fixture device: its EUI64, a failure (no
    /// NCP table holds a device several hops away), or, after the first On/Off command to
    /// endpoint 2, another device's EUI64 (its address was taken over); that device's first
    /// frame from the address then follows the command's answers.
    #[arg(long, default_value = "normal", value_parser = ["normal", "not-found", "taken-over"])]
    address_lookup: String,
    /// Every lookupEui64ByNodeId request, one line each with the address it names.
    #[arg(long)]
    lookup_audit: Option<std::path::PathBuf>,
    /// Every ACK the NCP sends carries nRdy, as an NCP whose receive buffers are full.
    #[arg(long)]
    not_ready_acks: bool,
    /// Once the network is up, the NCP sends one ACK with the reserved bit 4 set (and an intact
    /// CRC) before its real ACK.
    #[arg(long)]
    reserved_control_once: bool,
    #[arg(long)]
    no_network: bool,
    #[arg(long)]
    drop_first_ack: bool,
    #[arg(long)]
    never_ack: bool,
    #[arg(long)]
    duplicate_first_response: bool,
    #[arg(long)]
    corrupt_first_response: bool,
    #[arg(long)]
    nak_first_frame: bool,
    /// Firmware without the token interface: the restored-EUI64 stack token is unavailable.
    #[arg(long)]
    no_restored_eui: bool,
    /// Never answer a read of the restored-EUI64 token, as a link lost mid-request.
    #[arg(long)]
    silent_restored_eui: bool,
    /// Delay the token factory reset that erasing a radio starts with.
    #[arg(long, default_value_t = 0, value_parser = clap::value_parser!(u64).range(0..=30000))]
    erase_delay_ms: u64,
    /// The radio's factory address (EUI64), hexadecimal.
    #[arg(long, default_value = "00124b0001abcdef", value_parser = factory_address)]
    ieee: u64,
    /// The device behaves as a Zigbee 4.0 (Zigbee PRO 2023) device: its node descriptor
    /// reports stack revision 23, and after its identity is read it sends an APS-secured
    /// Keep Alive read and Poll Control check-in. The coordinator's answers on those
    /// clusters are recorded here with their APS security.
    #[arg(long)]
    zigbee4_device: Option<std::path::PathBuf>,
    /// A Green Power switch (fixtures/green_power.rs) answers the sink's broadcasts, which
    /// are recorded here.
    #[arg(long)]
    green_power: Option<std::path::PathBuf>,
    /// Green Power broadcasts: accepted, or refused with an error status.
    #[arg(long, default_value = "normal", value_parser = ["normal", "refuse"])]
    green_power_broadcast: String,
    /// The EmberZNet stack version the version command reports, as four hex digits.
    #[arg(long, default_value = "8432", value_parser = hex16)]
    stack_version: u16,
    /// A Touchlink light (fixtures/touchlink.rs) waits on this channel for Inter-PAN frames.
    #[arg(long, value_parser = clap::value_parser!(u8).range(11..=26))]
    touchlink_target: Option<u8>,
    /// Every Inter-PAN frame the light receives and every radio channel change, one per line.
    #[arg(long)]
    touchlink_audit: Option<std::path::PathBuf>,
    /// Touchlink faults: the light never answers scans, or the radio refuses raw frames on
    /// channel 20.
    #[arg(long, default_value = "normal", value_parser = ["normal", "silent", "refuse-20"])]
    touchlink_mode: String,
}
fn factory_address(value: &str) -> Result<u64, String> {
    u64::from_str_radix(value, 16).map_err(|_| "invalid address".into())
}
struct State {
    ota: ota_fixture::Client,
    sleepy: Option<sleepy_parent::Sleepy>,
    restored: Option<restore_fixture::Restored>,
    transmit_power_dbm: i8,
    power_written: bool,
    security: security_fixture::Security,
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
    /// When the device that left announces itself again (`--return-after-leave`).
    return_at: Option<tokio::time::Instant>,
    /// The device that left waits for the network to permit joining (`--return-when-permitted`).
    returns_when_permitted: bool,
    /// The device left by itself (`--leave-file`) and has not announced itself again: it hears
    /// nothing, so every unicast to it is undelivered.
    gone: bool,
    /// Answers to the device's Active Endpoints requests, held while `--hold-interview`'s file
    /// exists.
    held: Vec<Vec<u8>>,
    channel: u8,
    nwk_update_id: u8,
    /// A broadcast channel change the stack applies after its propagation delay.
    pending_channel: Option<(std::time::Instant, u8, u8)>,
    channel_broadcasts: u8,
    energy_scans: u32,
    /// The stand-in digest of the last install code hashed, until a transient key uses it.
    hashed: Option<[u8; 16]>,
    /// The one-time custom address manufacturing token; it replaces the factory address.
    custom_address: Option<u64>,
    /// The rewritable restored-EUI64 stack token; blank is None. It precedes the others.
    restored_address: Option<u64>,
    green_power: green_power_fixture::Fixture,
    touchlink: touchlink_fixture::Target,
    /// The channel setLogicalAndRadioChannel moved the radio to, while it differs from the
    /// network's.
    radio_channel: Option<u8>,
    /// The host MAC filters (EZSP_VALUE_MAC_FILTER_LIST); a reset clears them.
    mac_filters: Vec<u16>,
    /// The first On/Off command to endpoint 2 started the fault modes that wait for it.
    triggered: bool,
    /// lookupEui64ByNodeId names another device for the fixture's address.
    taken_over: bool,
    /// The device that took the address over has been heard (`--address-lookup taken-over`).
    takeover_heard: bool,
    /// The next response carries the overflow bit.
    overflow_next: bool,
}
impl State {
    fn address(&self, cli: &Cli) -> u64 {
        self.restored_address
            .or(self.custom_address)
            .unwrap_or(cli.ieee)
    }
    /// The fixtures report the radio's current address as its trust-center address.
    fn sync_address(&mut self, cli: &Cli) {
        let address = self.address(cli);
        self.security.ieee = address;
        if let Some(r) = self.restored.as_mut() {
            r.ieee = address;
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
        ota: ota_fixture::Client::default(),
        sleepy: cli
            .sleepy_ota
            .zip(cli.sleepy_ota_log.clone())
            .map(|(wake, log)| {
                sleepy_parent::Sleepy::new(
                    wake,
                    Duration::from_millis(cli.sleepy_ota_period_ms),
                    log,
                )
            }),
        restored: cli.no_network.then(|| {
            restore_fixture::Restored::new(&cli.restore_mode, cli.ieee).with_attempts(
                cli.traffic,
                cli.readback_faults,
                cli.counter_log.clone(),
            )
        }),
        transmit_power_dbm: 5,
        power_written: false,
        security: security_fixture::Security::load(cli.security_input.as_deref())?
            .with_address(cli.ieee),
        interviews: 0,
        reporting: Default::default(),
        color: color_fixture::Color::default(),
        levels: BTreeMap::from([(1, 127)]),
        switches: BTreeMap::from([(1, false), (2, false)]),
        groups: Default::default(),
        bindings: Default::default(),
        scenes: Default::default(),
        dropped: false,
        rejected_removal: false,
        announced: false,
        return_at: None,
        returns_when_permitted: false,
        gone: false,
        held: Vec::new(),
        channel: 15,
        nwk_update_id: 0,
        pending_channel: None,
        channel_broadcasts: 0,
        energy_scans: 0,
        hashed: None,
        custom_address: None,
        restored_address: None,
        green_power: Default::default(),
        touchlink: touchlink_fixture::Target::new(
            cli.touchlink_target.unwrap_or(0),
            cli.touchlink_mode == "silent",
            cli.touchlink_audit.clone(),
        ),
        radio_channel: None,
        mac_filters: vec![],
        triggered: false,
        taken_over: false,
        takeover_heard: false,
        overflow_next: false,
    }));
    loop {
        let (stream, _) = listener.accept().await?;
        if let Some(r) = state.lock().await.restored.as_mut()
            && std::mem::take(&mut r.drop_next_session)
        {
            drop(stream);
            continue;
        }
        stream.set_nodelay(true)?;
        let cli = cli.clone();
        let state = state.clone();
        tokio::spawn(async move {
            let _ = serve(stream, cli, state).await;
        });
    }
}
fn crc(bytes: &[u8]) -> u16 {
    let mut result = 0xffffu16;
    for byte in bytes {
        result = result.rotate_left(8);
        result ^= *byte as u16;
        result ^= (result & 0xff) >> 4;
        result ^= result << 12;
        result ^= (result & 0xff) << 5;
    }
    result
}
fn whiten(bytes: &mut [u8]) {
    let mut value = 0x42u8;
    for b in bytes {
        *b ^= value;
        let low = value & 1;
        value >>= 1;
        if low != 0 {
            value ^= 0xb8;
        }
    }
}
async fn read<R: tokio::io::AsyncRead + Unpin>(stream: &mut R) -> Result<(u8, Vec<u8>)> {
    let mut bytes = vec![];
    let mut escape = false;
    loop {
        let b = stream.read_u8().await?;
        match b {
            0x1a => {
                bytes.clear();
                escape = false;
                continue;
            }
            0x7e if bytes.is_empty() => continue,
            0x7e => break,
            0x7d => {
                escape = true;
                continue;
            }
            0x11 | 0x13 => continue,
            _ => {}
        }
        bytes.push(if escape { b ^ 0x20 } else { b });
        escape = false;
        if bytes.len() > 223 {
            bail!("oversized ASH frame");
        }
    }
    if bytes.len() < 3 {
        bail!("short ASH frame");
    }
    let n = bytes.len() - 2;
    if crc(&bytes[..n]) != u16::from_be_bytes([bytes[n], bytes[n + 1]]) {
        bail!("ASH CRC failed");
    }
    bytes.truncate(n);
    let control = bytes.remove(0);
    if control < 0x80 {
        whiten(&mut bytes);
    }
    Ok((control, bytes))
}
async fn send<W: tokio::io::AsyncWrite + Unpin>(
    stream: &mut W,
    cli: &Cli,
    control: u8,
    data: &[u8],
    corrupt: bool,
) -> Result<()> {
    let mut raw = vec![control];
    raw.extend(data);
    if control < 0x80 {
        whiten(&mut raw[1..]);
    }
    raw.extend((crc(&raw) ^ u16::from(corrupt)).to_be_bytes());
    let mut bytes = vec![];
    for b in raw {
        if [0x7e, 0x7d, 0x11, 0x13, 0x18, 0x1a].contains(&b) {
            bytes.extend([0x7d, b ^ 0x20]);
        } else {
            bytes.push(b);
        }
    }
    bytes.push(0x7e);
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
struct Reader(tokio::task::JoinHandle<()>);
impl Drop for Reader {
    fn drop(&mut self) {
        self.0.abort();
    }
}
async fn serve(stream: TcpStream, cli: Arc<Cli>, state: Arc<Mutex<State>>) -> Result<()> {
    let (mut reader, mut writer) = stream.into_split();
    let (tx, mut rx) = tokio::sync::mpsc::channel(64);
    let _reader = Reader(tokio::spawn(async move {
        loop {
            let r = read(&mut reader).await;
            let failed = r.is_err();
            if tx.send(r).await.is_err() || failed {
                break;
            }
        }
    }));
    let mut received = 0u8;
    let mut sent = 0u8;
    let mut count = 0u8;
    let mut pending = None::<(u8, Vec<u8>)>;
    let mut queue = VecDeque::<Vec<u8>>::new();
    let mut blocked = false;
    let mut dropped = false;
    let mut rejected = false;
    let mut corrupted = false;
    let mut duplicate = false;
    let mut negotiated = false;
    let mut endpoint = false;
    let mut network = false;
    // `--reserved-control-once`: the ACK with the reserved bit, still to be sent.
    let mut reserved_pending = cli.reserved_control_once;
    let mut retry = tokio::time::Instant::now() + Duration::from_secs(5);
    let mut announce = None::<tokio::time::Instant>;
    // Frames still queued ahead of the attach reports, and reports still to pace.
    let mut flood_before = 0usize;
    let mut flood_left = 0u16;
    let mut chatter = tokio::time::Instant::now();
    let mut leave_check = tokio::time::Instant::now();
    let mut hold_check = tokio::time::Instant::now();
    loop {
        tokio::select! {
            _=tokio::time::sleep_until(hold_check),if cli.hold_interview.is_some()=>{
                hold_check=tokio::time::Instant::now()+Duration::from_millis(50);
                if cli.hold_interview.as_deref().is_some_and(|path|!path.exists()){
                    let mut s=state.lock().await;
                    queue.extend(s.held.drain(..));
                }
            },
            // A device that has an announcement still to send leaves after it.
            _=tokio::time::sleep_until(leave_check),if network&&cli.leave_file.is_some()&&announce.is_none()=>{
                leave_check=tokio::time::Instant::now()+Duration::from_millis(100);
                if let Some(path)=cli.leave_file.as_deref()&&path.exists(){
                    std::fs::remove_file(path)?;
                    // Node 0x1234, the fixture device, status 2 (device left), decision (no action), parent 0.
                    let mut p=vec![0x34,0x12];p.extend(0x00124b0000000001u64.to_le_bytes());p.extend([2,3,0,0]);queue.push_back(ezsp(99,0x24,true,p));
                    if cli.return_after_leave{announce=Some(tokio::time::Instant::now()+Duration::from_millis(1500));}
                    {let mut s=state.lock().await;s.gone=true;if cli.return_when_permitted{s.returns_when_permitted=true;}}
                }
            },
            frame=rx.recv()=>{
                let Some(frame)=frame else{return Ok(());};let(control,payload)=frame?;
                if control==0xc0{{let mut s=state.lock().await;if let Some(r)=s.restored.as_mut(){r.reset();}s.mac_filters.clear();}received=0;sent=0;count=0;pending=None;queue.clear();negotiated=false;endpoint=false;network=false;announce=None;flood_before=0;flood_left=0;writer.write_all(&[0x1a]).await?;send(&mut writer,&cli,0xc1,&[2,11],false).await?;continue;}
                if let Some((number,_))=&pending&&control&7==(number+1)&7{pending=None;}
                if control&0xe0==0xa0{if let Some((number,data))=&pending{send(&mut writer,&cli,(number<<4)|8|received,data,false).await?;}continue;}
                if control<0x80 {
                let number=(control>>4)&7;
                if cli.nak_first_frame&&!rejected{rejected=true;send(&mut writer,&cli,0xa0|received,&[],false).await?;continue;}
                if number==received{
                    received=(received+1)&7;count=count.wrapping_add(1);
                    if cli.echo_fixture{let mut response=vec![payload[0],0x80,count];response.extend(&payload[3..]);queue.push_back(response);}
                    else{let (frames,started)=command(&cli,&state,&payload,&mut negotiated,&mut endpoint,&mut network).await?;queue.extend(frames);if let Some(at)=state.lock().await.return_at.take(){announce=Some(at);}
                    if started{announce=Some(tokio::time::Instant::now()+Duration::from_millis(250));flood_before=queue.len();flood_left=cli.attach_reports;for seq in 0..cli.attach_reports{queue.push_back(indication(&cli,(1,1026,0x0104,vec![0x18,seq as u8,0x0a,0,0,0x29,0x66,0x08])));}}}
                    if cli.never_ack||cli.drop_first_ack&&!dropped{dropped=true;blocked=true;continue;}
                }else if control&8==0{bail!("duplicate ASH transmission lacked retransmit flag");}
                if cli.never_ack{continue;}blocked=false;
                if reserved_pending&&network{reserved_pending=false;send(&mut writer,&cli,0x90|received,&[],false).await?;}
                send(&mut writer,&cli,if cli.not_ready_acks{0x88}else{0x80}|received,&[],false).await?;
                if let Some((number,data))=&pending{send(&mut writer,&cli,(number<<4)|8|received,data,false).await?;}
                }
            },
            _=async{if let Some(time)=announce{tokio::time::sleep_until(time).await}else{std::future::pending::<()>().await}}=>{
                announce=None;let mut s=state.lock().await;
                if s.announced&&cli.rejoin!="announce"{
                    s.gone=false;
                    // Node 0x1234, the fixture device, status, decision (no action), parent 0.
                    let mut p=vec![0x34,0x12];p.extend(0x00124b0000000001u64.to_le_bytes());p.extend([if cli.rejoin=="secured"{0}else{3},3,0,0]);queue.push_back(ezsp(99,0x24,true,p));
                }else if !cli.announce_once||!s.announced{s.announced=true;s.gone=false;let mut p=vec![17,0x34,0x12];p.extend(0x00124b0000000001u64.to_le_bytes());p.push(0x8e);queue.push_back(indication(&cli,(0,0x13,0,p)));}
            },
            _=async{match sleepy_event(&state).await{Some(at)=>tokio::time::sleep_until(at).await,None=>std::future::pending::<()>().await}},if negotiated=>{
                let mut s=state.lock().await;let s=&mut *s;
                if let Some(sleepy)=s.sleepy.as_mut(){for (cluster,frame) in sleepy.tick(tokio::time::Instant::now(),&mut s.ota)?{if queue.len()<64{queue.push_back(indication(&cli,incoming(cluster,1,frame)));}}}
            },
            _=tokio::time::sleep_until(chatter),if cli.chatter_ms>0&&negotiated=>{chatter=tokio::time::Instant::now()+Duration::from_millis(cli.chatter_ms);if queue.len()<64{queue.push_back(indication(&cli,(1,1026,0x0104,vec![0x18,0,0x0a,0,0,0x29,0x66,0x08])));}},
            _=tokio::time::sleep_until(retry),if pending.is_some()=>{if let Some((number,data))=&pending{send(&mut writer,&cli,(number<<4)|8|received,data,false).await?;}retry=tokio::time::Instant::now()+Duration::from_millis(800);}
        }
        if queue.len() > 128 {
            bail!("fixture queue overflow");
        }
        if pending.is_none()
            && !blocked
            && let Some(data) = queue.pop_front()
        {
            if flood_before > 0 {
                flood_before -= 1;
            } else if flood_left > 0 {
                flood_left -= 1;
                tokio::time::sleep(Duration::from_millis(cli.attach_report_delay_ms)).await;
            }
            let corrupt = cli.corrupt_first_response && !corrupted;
            corrupted |= corrupt;
            send(&mut writer, &cli, (sent << 4) | received, &data, corrupt).await?;
            if cli.duplicate_first_response && !duplicate {
                duplicate = true;
                send(&mut writer, &cli, (sent << 4) | 8 | received, &data, false).await?;
            }
            pending = Some((sent, data));
            sent = (sent + 1) & 7;
            retry = tokio::time::Instant::now() + Duration::from_millis(800);
        }
    }
}
/// When the sleepy OTA client next wakes, collects or loses a frame.
async fn sleepy_event(state: &Mutex<State>) -> Option<tokio::time::Instant> {
    state.lock().await.sleepy.as_ref()?.next_event()
}
/// Record the coordinator's answers to the Zigbee 4.0 device's trust-center checks.
fn zigbee4_audit(cli: &Cli, line: &str) -> Result<()> {
    if let Some(path) = &cli.zigbee4_device {
        use std::io::Write;
        writeln!(
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)?,
            "{line}"
        )?;
    }
    Ok(())
}
/// Record trust-center policy and joining-key changes.
fn trust_center_audit(cli: &Cli, line: &str) -> Result<()> {
    if let Some(path) = &cli.trust_center_audit {
        use std::io::Write;
        writeln!(
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)?,
            "{line}"
        )?;
    }
    Ok(())
}
/// The `EmberMacFilterMatchData` value a raw MAC data frame matches on an NCP whose network
/// PAN is `pan`: destination PAN (local 0x0001, broadcast 0x0002), source PAN (none 0x0000,
/// another 0x0004, local 0x0008), destination (broadcast short 0x0000, unicast short 0x0010,
/// unicast long 0x0020) and source (long 0x0000, short 0x0080, none 0x0100). None for a frame
/// that is not a data frame or names another destination PAN.
fn filter_class(frame: &[u8], pan: u16) -> Option<u16> {
    let control = u16::from_le_bytes([*frame.first()?, *frame.get(1)?]);
    if control & 0x07 != 1 {
        return None;
    }
    let destination_mode = (control >> 10) & 3;
    let source_mode = (control >> 14) & 3;
    let mut at = 3;
    let mut class = 0;
    let destination_pan = u16::from_le_bytes([*frame.get(at)?, *frame.get(at + 1)?]);
    at += 2;
    class |= match destination_pan {
        0xffff => 0x0002,
        p if p == pan => 0x0001,
        _ => return None,
    };
    class |= match destination_mode {
        2 => {
            let short = u16::from_le_bytes([*frame.get(at)?, *frame.get(at + 1)?]);
            at += 2;
            if short == 0xffff { 0x0000 } else { 0x0010 }
        }
        3 => {
            at += 8;
            0x0020
        }
        _ => return None,
    };
    if source_mode != 0 && control & 0x40 == 0 {
        let source_pan = u16::from_le_bytes([*frame.get(at)?, *frame.get(at + 1)?]);
        class |= if source_pan == pan { 0x0008 } else { 0x0004 };
    }
    class |= match source_mode {
        3 => 0x0000,
        2 => 0x0080,
        _ => 0x0100,
    };
    Some(class)
}
fn status(cli: &Cli, value: u32) -> Vec<u8> {
    if cli.protocol_version == 13 {
        vec![value as u8]
    } else {
        value.to_le_bytes().to_vec()
    }
}
/// stackStatusHandler's status: network up or down (EmberStatus on EZSP 13, sl_status after).
fn stack_status(cli: &Cli, up: bool) -> Vec<u8> {
    status(
        cli,
        match (cli.protocol_version == 13, up) {
            (true, true) => 0x90,
            (true, false) => 0x91,
            (false, true) => 0x15,
            (false, false) => 0x16,
        },
    )
}
/// A manufacturing string token: 16 bytes, unused ones erased (0xFF).
fn mfg_string(text: &str) -> Vec<u8> {
    let mut token = vec![16];
    token.extend(text.bytes().take(16));
    token.resize(17, 0xff);
    token
}
/// `--full-host-protocol`: answers for requests the fixtures do not model, which other host
/// applications send; `None` leaves the request to the fixtures. Refusals use the status the
/// firmware reports for an unsupported request (SL_STATUS_NOT_SUPPORTED, or EmberStatus
/// ERR_FATAL on EZSP 13); values the fixtures do not hold read as 0.
fn host_reply(cli: &Cli, id: u16, p: &[u8], endpoint: &mut bool) -> Result<Option<Vec<u8>>> {
    let refused = || {
        status(
            cli,
            if cli.protocol_version == 13 {
                0x01
            } else {
                0x0f
            },
        )
    };
    let token = |p: &[u8]| (p.len() >= 8).then(|| u32::from_le_bytes([p[0], p[1], p[2], p[3]]));
    Ok(match id {
        // customFrame: no XNCP extension; an empty reply.
        0x47 => {
            let mut reply = refused();
            reply.push(0);
            Some(reply)
        }
        // getValue / setValue of values the fixtures do not model.
        0xaa if ![[0x0a], [0x23], [0x24]].iter().any(|known| p == known) => {
            let mut reply = refused();
            reply.push(0);
            Some(reply)
        }
        0xab if p
            .first()
            .is_some_and(|v| ![0x04, 0x09, 0x0a, 0x23, 0x24].contains(v)) =>
        {
            Some(refused())
        }
        // getConfigurationValue / setConfigurationValue of other configuration values.
        0x52 if p.len() == 1 && ![0x0d, 0x1e, 0x11, 0x41, 0x42].contains(&p[0]) => {
            let mut reply = status(cli, 0);
            reply.extend(0u16.to_le_bytes());
            Some(reply)
        }
        0x53 if p.len() == 3 && ![0x0c, 0x0d, 0x11, 0x12, 0x13, 0x36].contains(&p[0]) => {
            Some(status(cli, 0))
        }
        // setPolicy: policies and decisions the fixture does not audit.
        0x55 if p.len() == 2
            && ![[4, 0x40], [0, 0x02], [0, 0x03], [5, 0x51], [6, 0x60]].contains(&[p[0], p[1]]) =>
        {
            Some(status(cli, 0))
        }
        // addEndpoint: any endpoint layout.
        0x02 => {
            ensure!(p.len() >= 8, "endpoint registration width");
            *endpoint = true;
            Some(status(cli, 0))
        }
        // getMfgToken: the manufacturer and board name strings.
        0x0b if p == [0x01] => Some(mfg_string("zeesm")),
        0x0b if p == [0x02] => Some(mfg_string("EZSP emulator")),
        // get/setTokenData of the NCP firmware's restored-EUI64 key, which this NCP lacks (it
        // keeps the NVM3 key 0x1E12A instead).
        0x102 if token(p) == Some(0xe12a) => {
            let mut reply = refused();
            reply.extend(0u32.to_le_bytes());
            Some(reply)
        }
        0x103 if token(p) == Some(0xe12a) => Some(refused()),
        // getChildData past the two modelled entries: no child there.
        0x4a if p.len() == 1 && p[0] >= 2 => {
            let mut reply = status(
                cli,
                if cli.protocol_version == 13 {
                    0x93
                } else {
                    0x17
                },
            );
            reply.extend([0; 18]);
            Some(reply)
        }
        // getAddressTableInfo: the address table holds no entries.
        0x5e if p.len() == 1 => {
            let mut reply = refused();
            reply.extend([0; 10]);
            Some(reply)
        }
        _ => None,
    })
}
fn ezsp(sequence: u8, id: u16, callback: bool, data: Vec<u8>) -> Vec<u8> {
    let mut p = vec![
        sequence,
        if callback { 0x90 } else { 0x80 },
        1,
        id as u8,
        (id >> 8) as u8,
    ];
    p.extend(data);
    p
}
fn indication(cli: &Cli, packet: Received) -> Vec<u8> {
    indication_from(cli, packet, 0x00124b0000000001)
}
/// An incomingMessageHandler callback whose sender (0x1234, or the coordinator for 0x8031)
/// the NCP reports with `sender` as its EUI64 from EZSP 14 on.
fn indication_from(cli: &Cli, packet: Received, sender: u64) -> Vec<u8> {
    let (endpoint, cluster, profile, payload) = packet;
    let remote_command = profile == 0x0104
        && matches!(cluster, 6 | 8)
        && payload.first().is_some_and(|control| control & 3 == 1);
    let kind = if remote_command && cli.button_delivery == "broadcast" {
        4
    } else if remote_command && cli.button_delivery == "group" {
        2
    } else {
        0
    };
    // A Zigbee 4.0 device secures its trust-center checks (Keep Alive, Poll Control) with
    // APS encryption (option 0x0020).
    let encrypted =
        cli.zigbee4_device.is_some() && profile == 0x0104 && matches!(cluster, 0x0020 | 0x0025);
    let mut p = vec![kind];
    p.extend(profile.to_le_bytes());
    p.extend(cluster.to_le_bytes());
    p.extend([
        endpoint,
        if profile == 0 { 0 } else { 1 },
        if encrypted { 0x20 } else { 0 },
        0,
        u8::from(kind == 2),
        0,
        0,
    ]);
    if cli.protocol_version == 13 {
        p.extend([200, 216]);
        p.extend(if cluster == 0x8031 {
            [0, 0]
        } else {
            [0x34, 0x12]
        });
        p.extend([0xff, 0xff]);
    } else {
        p.extend(if cluster == 0x8031 {
            [0, 0]
        } else {
            [0x34, 0x12]
        });
        p.extend(if cluster == 0x8031 { cli.ieee } else { sender }.to_le_bytes());
        p.extend([0xff, 0xff, 200, 216, 0, 0, 0, 0]);
    }
    p.push(payload.len() as u8);
    p.extend(payload);
    // EmberZNet 9.1.1 (EZSP 19) follows the message contents with one more byte (0x02 in a
    // captured device announcement); its meaning is not documented in the host references.
    if cli.protocol_version >= 19 {
        p.push(2);
    }
    ezsp(99, 0x45, true, p)
}
/// The Green Power switch as the NCP reports it: gpepIncomingMessageHandler for a frame it
/// heard itself, or incomingMessageHandler for the proxy's (0x1234, the fixture router)
/// frame to endpoint 242.
fn green_power(cli: &Cli, delivery: &green_power_fixture::Delivery) -> Vec<u8> {
    use green_power_fixture::{Delivery, PROXY, SOURCE};
    match delivery {
        Delivery::Direct(d) => {
            // Status, GPD link (RSSI -64 dBm, good), MAC sequence, SrcID address with filler
            // and endpoint, security level and key type, not auto-commissioning, no
            // RxAfterTx, frame counter, command, MIC, no proxy table entry, payload.
            let mut p = vec![0, 23 | 0x80, d.counter as u8, 0];
            p.extend(SOURCE.to_le_bytes());
            p.extend(SOURCE.to_le_bytes());
            p.extend([0, d.level, d.key_type, 0, 0]);
            p.extend(if d.level >= 2 { d.counter } else { 0 }.to_le_bytes());
            p.push(d.command);
            p.extend(d.mic.to_le_bytes());
            p.extend([0xff, d.payload.len() as u8]);
            p.extend(&d.payload);
            // Later versions append the packet information.
            if cli.protocol_version >= 16 {
                p.extend([0xfe, 0xff]);
                p.extend([0xff; 8]);
                p.extend([0xff, 0xff, 200, 216, 0, 0, 0, 0]);
            }
            ezsp(99, 0xc5, true, p)
        }
        Delivery::Tunneled(zcl) => {
            let mut p = vec![0];
            p.extend(0xa1e0u16.to_le_bytes());
            p.extend(0x21u16.to_le_bytes());
            p.extend([242, 242, 0, 0, 0, 0, 0]);
            if cli.protocol_version == 13 {
                p.extend([200, 216]);
                p.extend(PROXY.to_le_bytes());
                p.extend([0xff, 0xff]);
            } else {
                p.extend(PROXY.to_le_bytes());
                p.extend(0x00124b0000000001u64.to_le_bytes());
                p.extend([0xff, 0xff, 200, 216, 0, 0, 0, 0]);
            }
            p.push(zcl.len() as u8);
            p.extend(zcl);
            if cli.protocol_version >= 19 {
                p.push(2);
            }
            ezsp(99, 0x45, true, p)
        }
    }
}
async fn command(
    cli: &Cli,
    state: &Arc<Mutex<State>>,
    packet: &[u8],
    negotiated: &mut bool,
    endpoint: &mut bool,
    network: &mut bool,
) -> Result<(Vec<Vec<u8>>, bool)> {
    let legacy = packet.len() == 4 && packet[2] == 0;
    let (id, p) = if legacy {
        (0, &packet[3..])
    } else {
        if packet.len() < 5 || packet[1] != 0 || packet[2] != 1 {
            bail!("invalid EZSP command header");
        }
        (word(packet, 3)?, &packet[5..])
    };
    if id == 0x77 && cli.erase_delay_ms > 0 {
        tokio::time::sleep(Duration::from_millis(cli.erase_delay_ms)).await;
    }
    if cli.unanswered == Some(id) {
        return Ok((vec![], false));
    }
    if !*negotiated && id != 0 {
        bail!("VERSION must precede commands");
    }
    // getTokenData/setTokenData of the restored-EUI64 stack token (NVM3 key 0x1E12A).
    if matches!(id, 0x102 | 0x103) && !legacy && p.len() >= 8 && p[..4] == 0x1e12au32.to_le_bytes()
    {
        if p[4..8] != [0; 4] {
            bail!("restored address token index");
        }
        if cli.silent_restored_eui {
            return Ok((vec![], false));
        }
        let mut s = state.lock().await;
        let reply = if cli.no_restored_eui {
            status(cli, 0x01)
        } else if id == 0x102 {
            if p.len() != 8 {
                bail!("token read width");
            }
            let mut r = status(cli, 0);
            r.extend(8u32.to_le_bytes());
            r.extend(s.restored_address.unwrap_or(u64::MAX).to_le_bytes());
            r
        } else {
            if p.len() != 20 || p[8..12] != 8u32.to_le_bytes() {
                bail!("restored address token width");
            }
            let address = u64::from_le_bytes(p[12..20].try_into()?);
            s.restored_address = (address != u64::MAX).then_some(address);
            s.sync_address(cli);
            status(cli, 0)
        };
        return Ok((vec![ezsp(packet[0], id, false, reply)], false));
    }
    if cli.full_host_protocol
        && let Some(reply) = host_reply(cli, id, p, endpoint)?
    {
        return Ok((vec![ezsp(packet[0], id, false, reply)], false));
    }
    let mut callbacks = vec![];
    let mut started = false;
    let security_response = {
        let mut state = state.lock().await;
        // Erasing a radio that holds its fixture network leaves it blank and restorable.
        if id == 0x77 && state.restored.is_none() {
            let address = state.address(cli);
            state.restored = Some(
                restore_fixture::Restored::new("normal", address).with_attempts(
                    cli.traffic,
                    cli.readback_faults,
                    cli.counter_log.clone(),
                ),
            );
        }
        let network_parameters = (cli.pan_id, state.transmit_power_dbm);
        let reply = if let Some(restored) = &mut state.restored {
            // EmberZNet 8.0 reports the security state only while networking runs.
            let answer = if id == 0x69 && cli.restore_mode == "no-aps-counter" && !*network {
                Some(status(cli, 0x17))
            } else {
                restored.reply(id, p, cli.protocol_version, &cli.restore_mode)?
            };
            if id == 0x1e && restored.formed {
                *network = true;
            }
            // Leaving or factory-resetting stops the running network.
            if matches!(id, 0x20 | 0x77) && !restored.formed {
                *network = false;
            }
            answer
        } else {
            None
        };
        if reply.is_some() {
            reply
        } else {
            state.security.reply(
                id,
                p,
                cli.protocol_version,
                &cli.backup_mode,
                network_parameters,
            )?
        }
    };
    // stackStatusHandler: the network a formation started is up, and leaving takes it down.
    if cli.full_host_protocol && security_response.is_some() {
        if id == 0x1e && *network {
            callbacks.push(ezsp(99, 0x19, true, stack_status(cli, true)));
        }
        if id == 0x20 && !*network {
            callbacks.push(ezsp(99, 0x19, true, stack_status(cli, false)));
        }
    }
    let security_write = matches!(id, 0x68 | 0x10e | 0x1e | 0xac | 0x103 | 0x0c)
        || (id == 0xab && p.first().is_some_and(|v| [0x0a, 0x23, 0x24].contains(v)));
    if security_write && let Some(path) = &cli.restore_audit {
        use std::io::Write;
        writeln!(
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)?,
            "{id:04x}"
        )?;
    }
    // Device traffic cannot reach the network while the radio is on a Touchlink channel.
    let off_channel = state.lock().await.radio_channel.is_some();
    let response = if let Some(response) = security_response {
        if cli.backup_delay_ms > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(cli.backup_delay_ms)).await;
        }
        response
    } else {
        match id {
            0 => {
                if p.len() != 1 {
                    bail!("invalid version request");
                }
                *negotiated = p[0] == cli.protocol_version;
                {
                    let [low, high] = cli.stack_version.to_le_bytes();
                    vec![cli.protocol_version, 2, low, high]
                }
            }
            0xab => match p {
                [4, 1, 0] => status(cli, 0),
                // EZSP_VALUE_MAC_FILTER_LIST: EmberZNet 9.1.1 takes one host filter and refuses
                // a longer list with SL_STATUS_INVALID_PARAMETER.
                [0x09, length, list @ ..]
                    if usize::from(*length) == list.len() && list.len() % 2 == 0 =>
                {
                    if list.len() > 2 {
                        status(cli, 0x21)
                    } else {
                        let mut s = state.lock().await;
                        s.mac_filters = list
                            .chunks(2)
                            .map(|f| u16::from_le_bytes([f[0], f[1]]))
                            .collect();
                        let line = match s.mac_filters.first() {
                            Some(filter) => format!("filter {filter:#06x}"),
                            None => "filter none".to_owned(),
                        };
                        s.touchlink.record(&line)?;
                        status(cli, 0)
                    }
                }
                _ => bail!("unsupported value"),
            },
            0x53 => {
                // Stack profile, security level, the address table and trust-center address
                // cache sizes, and the end-device settings: children, indirect transmission,
                // end-device timeout and transient key lifetime.
                if p.len() != 3 || ![0x0c, 0x0d, 0x05, 0x19, 0x11, 0x12, 0x13, 0x36].contains(&p[0])
                {
                    bail!("unsupported configuration value");
                }
                let value = u16::from_le_bytes([p[1], p[2]]);
                trust_center_audit(cli, &format!("config {:02x}={value}", p[0]))?;
                status(cli, 0)
            }
            0x55 => {
                // Message contents in callbacks, the trust-center join policy, or the
                // trust-center and application link key request policies.
                if p.len() != 2
                    || ![[4, 0x40], [0, 0x02], [0, 0x03], [5, 0x51], [6, 0x60]]
                        .contains(&[p[0], p[1]])
                {
                    bail!("unsupported policy");
                }
                match p[0] {
                    0 => trust_center_audit(cli, &format!("policy {:02x}", p[1]))?,
                    5 => trust_center_audit(cli, &format!("key requests {:02x}", p[1]))?,
                    6 => {
                        trust_center_audit(cli, &format!("application key requests {:02x}", p[1]))?
                    }
                    _ => {}
                }
                status(cli, 0)
            }
            0x0111 => {
                // importTransientKey: an EUI64, a key and the security-manager flags before
                // EZSP 14; the reply is an sl_status. The wildcard EUI64 carries the
                // well-known joining key; one device's EUI64 carries its install-code key,
                // which is audited by kind, never recorded.
                let flags = usize::from(cli.protocol_version < 14);
                if p.len() != 24 + flags {
                    bail!("unexpected transient key");
                }
                if p[..8] == [0xff; 8] {
                    if &p[8..24] != b"ZigBeeAlliance09" {
                        bail!("unexpected transient key");
                    }
                    trust_center_audit(cli, "transient key")?;
                } else {
                    let ieee = u64::from_le_bytes(p[..8].try_into()?);
                    let hashed = state.lock().await.hashed.take();
                    let kind = if hashed.is_some_and(|h| h[..] == p[8..24]) {
                        "derived"
                    } else {
                        "key"
                    };
                    lifecycle_fixture::install_code(cli.pairing_audit.as_deref(), ieee, kind)?;
                    trust_center_audit(cli, "install code key")?;
                }
                0u32.to_le_bytes().to_vec()
            }
            0x6f => {
                // aesMmoHash from an empty context, finalized, over an install code with its
                // CRC. The fixture answers with a stand-in digest (the first 16 bytes of
                // SHA-256, not AES-MMO) and remembers it for the transient key that follows.
                if p.len() < 22
                    || p[..20] != [0; 20]
                    || p[20] != 1
                    || p.len() != 22 + usize::from(p[21])
                    || zeesm::install_code::check(&p[22..]).is_err()
                {
                    bail!("unexpected install-code hash request");
                }
                let data = &p[22..];
                use sha2::{Digest, Sha256};
                let digest: [u8; 16] = Sha256::digest(data)[..16].try_into()?;
                state.lock().await.hashed = Some(digest);
                let mut reply = status(cli, 0);
                reply.extend(digest);
                reply.extend((data.len() as u32).to_le_bytes());
                reply
            }
            0x6b => {
                if !p.is_empty() {
                    bail!("clearTransientLinkKeys takes no parameters");
                }
                trust_center_audit(cli, "transient keys cleared")?;
                vec![]
            }
            2 => {
                // Endpoint 1, Home Automation, configuration tool: server clusters Keep Alive,
                // OTA Upgrade and Time; client clusters Basic, Groups, Scenes, On/Off,
                // Temperature and Poll Control.
                let registration = [
                    1, 4, 1, 5, 0, 0, 3, 6, 0x25, 0, 0x19, 0, 0x0a, 0, 0, 0, 4, 0, 5, 0, 6, 0, 2,
                    4, 0x20, 0,
                ];
                // Then the Green Power endpoint: GP profile, GP Combo Basic, the Green
                // Power cluster as server and client.
                let green_power = [242, 0xe0, 0xa1, 0x66, 0, 0, 1, 1, 0x21, 0, 0x21, 0];
                if *network || (p != registration && (p != green_power || !*endpoint)) {
                    bail!("invalid endpoint or registration after network start");
                }
                *endpoint = true;
                status(cli, 0)
            }
            0x17 => {
                // Other host applications register no endpoint again after a reset.
                if p != [0, 0] || (!*endpoint && !cli.full_host_protocol) {
                    bail!("invalid network initialization");
                }
                if state
                    .lock()
                    .await
                    .restored
                    .as_ref()
                    .is_some_and(|r| !r.formed)
                {
                    // NOT_JOINED: EmberStatus 0x93, sl_status 0x0017 from EZSP 14 on.
                    status(
                        cli,
                        if cli.protocol_version == 13 {
                            0x93
                        } else if cli.full_host_protocol {
                            // SL_STATUS_NOT_JOINED, as bellows reads a blank radio.
                            0x17
                        } else {
                            0x17
                        },
                    )
                } else {
                    *network = true;
                    if let Some(restored) = state.lock().await.restored.as_mut() {
                        restored.networking()?;
                    }
                    if cli.full_host_protocol {
                        // No fixture device announces itself to another application.
                        callbacks.push(ezsp(99, 0x19, true, stack_status(cli, true)));
                    } else {
                        started = true;
                    }
                    status(cli, 0)
                }
            }
            0x18 => vec![if *network { 2 } else { 0 }],
            0x26 => state.lock().await.address(cli).to_le_bytes().to_vec(),
            // getMfgToken(MFG_CUSTOM_EUI_64): unwritten tokens read as 0xFF.
            0x0b => {
                if p != [0x0c] {
                    bail!("unsupported manufacturing token");
                }
                let mut r = vec![8];
                r.extend(
                    state
                        .lock()
                        .await
                        .custom_address
                        .unwrap_or(u64::MAX)
                        .to_le_bytes(),
                );
                r
            }
            // setMfgToken(MFG_CUSTOM_EUI_64) succeeds once per radio.
            0x0c => {
                if p.len() != 10 || p[..2] != [0x0c, 8] {
                    bail!("unsupported manufacturing token write");
                }
                let mut s = state.lock().await;
                if s.custom_address.is_some() {
                    status(cli, 0x01)
                } else {
                    let address = u64::from_le_bytes(p[2..].try_into()?);
                    s.custom_address = Some(address);
                    s.sync_address(cli);
                    status(cli, 0)
                }
            }
            0x27 => vec![0, 0],
            0x99 => {
                if p.len() != 1 {
                    bail!("invalid power write width");
                }
                if cli.power_mode == "reject" {
                    status(cli, 0x02)
                } else {
                    let mut s = state.lock().await;
                    s.transmit_power_dbm = (p[0] as i8).clamp(-20, 20);
                    s.power_written = true;
                    status(cli, 0)
                }
            }
            0x28 => {
                let mut s = state.lock().await;
                if let Some((at, channel, id)) = s.pending_channel
                    && at <= std::time::Instant::now()
                {
                    s.channel = channel;
                    s.nwk_update_id = id;
                    s.pending_channel = None;
                }
                let mut p = status(cli, 0);
                p.push(1);
                p.extend(0x1122334455667788u64.to_le_bytes());
                p.extend(cli.pan_id.to_le_bytes());
                p.extend([
                    s.transmit_power_dbm as u8,
                    if s.power_written && cli.power_mode == "changed-network" {
                        16
                    } else {
                        s.radio_channel.unwrap_or(s.channel)
                    },
                    0,
                    0,
                    0,
                    s.nwk_update_id,
                ]);
                p.extend((1u32 << s.channel).to_le_bytes());
                if s.power_written && cli.power_mode == "truncated" {
                    p.pop();
                }
                p
            }
            0x33 => vec![82],
            // lookupNodeIdByEui64: EZSP 14 and later answer a status before the node ID.
            0x60 => {
                let known = p == 0x00124b0000000001u64.to_le_bytes()
                    && !cli.sleeping_device
                    && !cli.unknown_router;
                let mut r = if cli.protocol_version >= 14 {
                    status(cli, u32::from(!known))
                } else {
                    vec![]
                };
                if p == 0x00124b0000000001u64.to_le_bytes() && cli.sleeping_device {
                    let on = state
                        .lock()
                        .await
                        .switches
                        .get(&1)
                        .copied()
                        .unwrap_or(false);
                    callbacks.push(indication(
                        cli,
                        incoming(6, 1, vec![0x18, 0x01, 0x0a, 0, 0, 0x10, u8::from(on)]),
                    ));
                    r.extend([0xfe, 0xff]);
                } else if p != 0x00124b0000000001u64.to_le_bytes() || cli.unknown_router {
                    r.extend([0xff, 0xff]);
                } else {
                    r.extend([0x34, 0x12]);
                }
                r
            }
            0x61 => {
                if p != [0x34, 0x12] && p != [0, 0] {
                    bail!("unknown fixture address");
                }
                if let Some(path) = &cli.lookup_audit {
                    use std::io::Write;
                    writeln!(
                        std::fs::OpenOptions::new()
                            .create(true)
                            .append(true)
                            .open(path)?,
                        "lookup 0x{:04x}",
                        u16::from_le_bytes([p[0], p[1]])
                    )?;
                }
                let s = state.lock().await;
                if p == [0x34, 0x12] && cli.address_lookup == "not-found" {
                    // No NCP table holds a device several hops away: EMBER_ERR_FATAL on
                    // EZSP 13, SL_STATUS_NOT_FOUND later.
                    let mut r = status(
                        cli,
                        if cli.protocol_version == 13 {
                            0x01
                        } else {
                            0x2b
                        },
                    );
                    r.extend([0xff; 8]);
                    r
                } else {
                    let mut r = status(cli, 0);
                    r.extend(
                        if p == [0, 0] {
                            s.address(cli)
                        } else if s.taken_over {
                            0x00124b00000000ffu64
                        } else {
                            0x00124b0000000001u64
                        }
                        .to_le_bytes(),
                    );
                    r
                }
            }
            0x22 => {
                if p.len() != 1 {
                    bail!("invalid permit join duration");
                }
                lifecycle_fixture::pairing(cli.pairing_audit.as_deref(), p[0])?;
                let mut s = state.lock().await;
                if p[0] > 0 && s.returns_when_permitted {
                    s.returns_when_permitted = false;
                    s.return_at = Some(tokio::time::Instant::now() + Duration::from_millis(1500));
                }
                status(cli, 0)
            }
            0x34 if off_channel => status(cli, 0x70),
            0x34 => {
                let taglen = if cli.protocol_version == 13 { 1 } else { 2 };
                if p.len() < 15 + taglen || !([0, 0x34, 0x12] == p[..3] || [0, 0, 0] == p[..3]) {
                    bail!("invalid unicast destination");
                }
                let size = p[14 + taglen] as usize;
                if p.len() != 15 + taglen + size || size > 82 {
                    bail!("invalid unicast payload length");
                }
                let profile = word(p, 3)?;
                let cluster = word(p, 5)?;
                let source = p[7];
                let destination = p[8];
                // Retry and route discovery, optionally with APS encryption (0x0020).
                let options = word(p, 9)?;
                if options & !0x0020 != 0x0140 || p[11..14] != [0, 0, 0] {
                    bail!("invalid APS flags");
                }
                // A device that left answers nothing, and the NCP cannot deliver to it.
                let gone = p[..3] == [0, 0x34, 0x12] && state.lock().await.gone;
                let replies = if gone {
                    vec![]
                } else {
                    radio(
                        cli,
                        state,
                        destination,
                        source,
                        profile,
                        cluster,
                        &p[15 + taglen..],
                        options & 0x0020 != 0,
                    )
                    .await?
                };
                // `--hold-interview`: the answer to an Active Endpoints request waits.
                let replies = if profile == 0
                    && cluster == 0x0005
                    && cli
                        .hold_interview
                        .as_deref()
                        .is_some_and(std::path::Path::exists)
                {
                    let mut s = state.lock().await;
                    s.held
                        .extend(replies.into_iter().map(|r| indication(cli, r)));
                    if let Some(path) = cli.hold_interview.as_deref() {
                        std::fs::write(path, b"held")?;
                    }
                    vec![]
                } else {
                    replies
                };
                let mut header = p[3..14].to_vec();
                header[10] = 42;
                // EMBER_DELIVERY_FAILED for a device that left, and for the sleepy device, which
                // never acknowledges a Check-in Response.
                let zcl = &p[15 + taglen..];
                let delivered = if gone
                    || cli.reply_flood
                        && profile == 0x0104
                        && cluster == 0x0020
                        && zcl.first().is_some_and(|control| control & 3 == 1)
                        && zcl.get(2) == Some(&0)
                {
                    0x66
                } else {
                    0
                };
                let mut delivery = vec![];
                if cli.protocol_version >= 14 {
                    delivery.extend(status(cli, delivered));
                }
                delivery.extend(&p[..3]);
                delivery.extend(header);
                delivery.extend(&p[14..14 + taglen]);
                if cli.protocol_version == 13 {
                    delivery.extend(status(cli, delivered));
                }
                delivery.push(0);
                callbacks.push(ezsp(99, 0x3f, true, delivery));
                callbacks.extend(replies.into_iter().map(|r| indication(cli, r)));
                // `--address-lookup taken-over`: once another device holds the fixture's
                // address, the NCP reports its frames from 0x1234 with that device's EUI64.
                let mut s = state.lock().await;
                if s.taken_over && !s.takeover_heard {
                    s.takeover_heard = true;
                    let report = incoming(6, 1, vec![0x18, 0x77, 0x0a, 0, 0, 0x10, 1]);
                    callbacks.push(indication_from(cli, report, 0x00124b00000000ff));
                }
                drop(s);
                let mut r = status(cli, 0);
                r.push(42);
                r
            }
            0x36 => 'broadcast: {
                // sendBroadcast from the ZDO endpoint: Mgmt_NWK_Update_req to every device or
                // Mgmt_Permit_Joining_req to all routers; from the Green Power endpoint, the
                // sink's commands to proxies.
                let v14 = cli.protocol_version >= 14;
                let mut q = p;
                if v14 {
                    if q.get(..2) != Some(&[0xff, 0xff][..]) {
                        bail!("broadcast alias must be null");
                    }
                    q = &q[2..];
                }
                let destination = word(q, 0)?;
                q = &q[2..];
                if v14 {
                    q = &q[1..];
                }
                let aps = q
                    .get(..11)
                    .ok_or_else(|| anyhow::anyhow!("short APS frame"))?;
                // Green Power cluster frames from and to the Green Power endpoint.
                if word(aps, 0)? == 0xa1e0 {
                    let tag = if v14 { 3 } else { 2 };
                    let m = q
                        .get(11 + tag + 1..)
                        .filter(|m| Some(&(m.len() as u8)) == q.get(11 + tag))
                        .ok_or_else(|| anyhow::anyhow!("invalid broadcast payload"))?;
                    if destination != 0xfffd || word(aps, 2)? != 0x21 || aps[4..6] != [242, 242] {
                        bail!("invalid Green Power broadcast");
                    }
                    if cli.green_power_broadcast == "refuse" {
                        let mut r = status(cli, 0x01);
                        r.push(0);
                        break 'broadcast r;
                    }
                    if cli.green_power.is_some() {
                        let deliveries = state
                            .lock()
                            .await
                            .green_power
                            .broadcast(m, cli.green_power.as_deref())?;
                        callbacks.extend(deliveries.iter().map(|d| green_power(cli, d)));
                    }
                    let mut r = status(cli, 0);
                    r.push(0);
                    break 'broadcast r;
                }
                if word(aps, 0)? != 0 || aps[4..6] != [0, 0] {
                    bail!("unsupported broadcast");
                }
                let cluster = word(aps, 2)?;
                q = &q[11..];
                let tag = if v14 { 3 } else { 2 };
                let size = *q
                    .get(tag)
                    .ok_or_else(|| anyhow::anyhow!("short broadcast"))?
                    as usize;
                let Some(m) = q.get(tag + 1..).filter(|m| m.len() == size) else {
                    bail!("invalid broadcast payload");
                };
                if (destination, cluster) == (0xfffd, 0x0000) {
                    // NWK_addr_req for the fixture device: it answers for itself, from 0x1234.
                    if size != 11 {
                        bail!("invalid network address request");
                    }
                    if m[1..9] == 0x00124b0000000001u64.to_le_bytes() {
                        let mut answer = vec![m[0], 0];
                        answer.extend(&m[1..9]);
                        answer.extend([0x34, 0x12]);
                        callbacks.push(indication_from(cli, received(0, 0x8000, 0, answer), 0));
                    }
                    let mut r = status(cli, 0);
                    r.push(0);
                    r
                } else if (destination, cluster) == (0xfffc, 0x36) {
                    let seconds = lifecycle_fixture::permit_payload(&m[1..])?;
                    lifecycle_fixture::pairing_broadcast(cli.pairing_audit.as_deref(), seconds)?;
                    let mut r = status(cli, 0);
                    r.push(0);
                    r
                } else {
                    if (destination, cluster) != (0xffff, 0x38) || size != 7 {
                        bail!("invalid channel change payload");
                    }
                    let mask = u32::from_le_bytes(m[1..5].try_into()?);
                    let mut s = state.lock().await;
                    if mask.count_ones() != 1
                        || !(11..=26).contains(&mask.trailing_zeros())
                        || m[5] != 0xfe
                        || m[6] != s.nwk_update_id.wrapping_add(1)
                    {
                        bail!("invalid channel change request");
                    }
                    s.channel_broadcasts += 1;
                    if cli.channel_mode == "reject" {
                        status(cli, 0x02)
                    } else {
                        if cli.channel_mode == "normal" && s.pending_channel.is_none() {
                            s.pending_channel = Some((
                                std::time::Instant::now() + std::time::Duration::from_secs(2),
                                mask.trailing_zeros() as u8,
                                m[6],
                            ));
                        }
                        let mut r = status(cli, 0);
                        r.push(s.channel_broadcasts);
                        r
                    }
                }
            }
            0x1a => {
                // startScan(type, channel mask, duration): energy results follow as callbacks.
                if p.len() != 6 || p[0] != 0 || !(1..=5).contains(&p[5]) {
                    bail!("unsupported scan request");
                }
                let mask = u32::from_le_bytes(p[1..5].try_into()?);
                if mask & !0x07ff_f800 != 0 || mask == 0 {
                    bail!("invalid scan channel mask");
                }
                if cli.scan_mode == "reject" {
                    status(cli, 0x70)
                } else {
                    let mut s = state.lock().await;
                    s.energy_scans += 1;
                    let first = s.energy_scans == 1;
                    // Loud around Wi-Fi channels 1, 6 and 11; 25 and 26 stay quiet.
                    const RSSI: [i8; 16] = [
                        -58, -55, -60, -64, -84, -50, -46, -49, -55, -80, -66, -62, -65, -71, -86,
                        -88,
                    ];
                    for channel in (11u8..=26).filter(|c| mask & (1 << c) != 0) {
                        if cli.scan_mode == "partial" && first && channel > 18 {
                            break;
                        }
                        callbacks.push(ezsp(
                            99,
                            0x48,
                            true,
                            vec![channel, RSSI[channel as usize - 11] as u8],
                        ));
                    }
                    let mut done = vec![26];
                    done.extend(status(cli, 0));
                    callbacks.push(ezsp(99, 0x1c, true, done));
                    status(cli, 0)
                }
            }
            0xb9 => {
                // setLogicalAndRadioChannel: Touchlink moves the radio and moves it back.
                let [channel] = p else {
                    bail!("invalid channel request");
                };
                if !(11..=26).contains(channel) {
                    bail!("invalid radio channel {channel}");
                }
                let mut s = state.lock().await;
                s.radio_channel = (*channel != s.channel).then_some(*channel);
                s.touchlink.record(&format!("channel {channel}"))?;
                status(cli, 0)
            }
            0x51 => {
                // sendRawMessage: length, the MAC frame, priority and CCA.
                let length = usize::from(*p.first().unwrap_or(&0));
                if p.len() != length + 3 || p[length + 1] != 1 || p[length + 2] != 1 {
                    bail!("invalid raw message request");
                }
                let mut s = state.lock().await;
                let address = s.address(cli);
                let (to, zcl) =
                    touchlink_fixture::mac_request(&p[1..=length], address, cli.pan_id)?;
                let channel = s.radio_channel.unwrap_or(s.channel);
                if cli.touchlink_mode == "refuse-20" && channel == 20 {
                    status(cli, 0x70)
                } else {
                    let reply = if cli.touchlink_target.is_some() {
                        s.touchlink.receive(channel, to, &zcl)?
                    } else {
                        None
                    };
                    // A unicast is acknowledged only by the light on its own channel.
                    let acknowledged = match to {
                        touchlink_fixture::To::Broadcast => true,
                        touchlink_fixture::To::Ieee(ieee) => {
                            ieee == touchlink_fixture::IEEE && cli.touchlink_target == Some(channel)
                        }
                    };
                    let completion: u32 = if acknowledged { 0 } else { 0x40 };
                    let mut done = vec![];
                    if cli.protocol_version >= 19 {
                        // EmberZNet 9.1.1 on hardware: the 32-bit status, then the frame
                        // without a length.
                        done.extend(completion.to_le_bytes());
                        done.extend(&p[1..=length]);
                    } else if cli.protocol_version >= 14 {
                        // The EZSP reference's layout: length, frame, 32-bit status.
                        done.push(length as u8);
                        done.extend(&p[1..=length]);
                        done.extend(completion.to_le_bytes());
                    } else {
                        done.extend(status(cli, completion));
                    }
                    callbacks.push(ezsp(99, 0x98, true, done));
                    if let Some(zcl) = reply {
                        let frame = touchlink_fixture::mac_reply(address, &zcl);
                        // Like EmberZNet 9.1.1, the NCP passes the answer to the host only
                        // through a matching host MAC filter.
                        let matched = filter_class(&frame, cli.pan_id).and_then(|class| {
                            s.mac_filters
                                .iter()
                                .position(|f| *f == class)
                                .map(|i| (i, class))
                        });
                        if let Some((index, filter)) = matched {
                            // macFilterMatchMessageHandler: filter index (the 16-bit filter
                            // value from EZSP 18), passthrough type (custom), reception, then
                            // the frame; EZSP 19 as captured on hardware.
                            let mut m = if cli.protocol_version >= 18 {
                                filter.to_le_bytes().to_vec()
                            } else {
                                vec![index as u8]
                            };
                            m.push(0x10);
                            if cli.protocol_version == 13 {
                                m.extend([200, (-48i8) as u8]);
                            } else {
                                m.extend([0; 10]);
                                m.extend([0xff, 0xff, 200, (-48i8) as u8, 0, 0, 0, 0]);
                            }
                            m.push(frame.len() as u8);
                            m.extend(frame);
                            callbacks.push(ezsp(99, 0x46, true, m));
                        } else {
                            s.touchlink.record("answer not passed to the host")?;
                        }
                    }
                    status(cli, 0)
                }
            }
            _ => bail!("unsupported EZSP fixture command {id:04x}"),
        }
    };
    let mut answer = if legacy {
        let mut p = vec![packet[0], 0x80, 0];
        p.extend(response);
        p
    } else {
        ezsp(packet[0], id, false, response)
    };
    if cli.wrong_command && !legacy {
        answer[3] ^= 1;
    }
    if cli.stale_sequence && !legacy {
        answer[0] = answer[0].wrapping_sub(1);
    }
    let overflow_once = std::mem::take(&mut state.lock().await.overflow_next);
    if cli.overflow_response || overflow_once {
        answer[1] |= 1;
    }
    let mut frames = vec![answer];
    frames.extend(callbacks);
    Ok((frames, started))
}
/// The sleepy device's Poll Control check-in, then 100 temperature reports (20.00 to
/// 20.99 °C), each its own frame.
fn reply_flood() -> Vec<Received> {
    let mut frames = vec![incoming(0x0020, 1, vec![0x19, 0x51, 0x00])];
    for (sequence, value) in (0u8..100).zip(2000i16..) {
        let mut report = vec![0x18, sequence, 0x0a, 0, 0, 0x29];
        report.extend(value.to_le_bytes());
        frames.push(incoming(1026, 1, report));
    }
    frames
}
type Received = (u8, u16, u16, Vec<u8>);
fn received(endpoint: u8, cluster: u16, profile: u16, payload: Vec<u8>) -> Received {
    (endpoint, cluster, profile, payload)
}
fn incoming(cluster: u16, endpoint: u8, payload: Vec<u8>) -> Received {
    received(endpoint, cluster, 0x0104, payload)
}
fn word(p: &[u8], offset: usize) -> Result<u16> {
    let v = p
        .get(offset..offset + 2)
        .ok_or_else(|| anyhow::anyhow!("short fixture field"))?;
    Ok(u16::from_le_bytes([v[0], v[1]]))
}
#[allow(clippy::too_many_arguments)]
async fn radio(
    cli: &Cli,
    state: &Arc<Mutex<State>>,
    endpoint: u8,
    source: u8,
    profile: u16,
    cluster: u16,
    rf: &[u8],
    encrypted: bool,
) -> Result<Vec<Received>> {
    let mut afterwards = vec![];
    if profile == 0 && source == 0 && endpoint == 0 {
        let p = rf;
        if p[0] > 127 {
            bail!("application ZDO sequence overlaps NCP range");
        }
        let mut reply = vec![p[0], 0];
        match cluster {
            0x34 => {
                match lifecycle_fixture::leave(
                    &cli.leave_response,
                    cli.leave_audit.as_deref(),
                    &p[1..],
                )? {
                    Some(status) => {
                        reply[1] = status;
                        if status == 0 && cli.return_after_leave {
                            state.lock().await.return_at =
                                Some(tokio::time::Instant::now() + Duration::from_millis(1500));
                        }
                        if status == 0 && cli.reset_on_leave {
                            let mut s = state.lock().await;
                            s.groups.clear();
                            s.bindings.clear();
                            s.scenes.clear();
                        }
                    }
                    None => reply.clear(),
                }
            }
            0x36 => {
                let seconds = lifecycle_fixture::permit_payload(&p[1..])?;
                lifecycle_fixture::pairing_router(cli.pairing_audit.as_deref(), 0x1234, seconds)?;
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
                // Router, 2.4 GHz, mains-powered FFD with receiver on, manufacturer 0x1234,
                // 82-byte buffers; the server mask carries the stack compliance revision.
                let revision: u16 = if cli.zigbee4_device.is_some() { 23 } else { 22 };
                reply.extend([0x34, 0x12, 0x01, 0x40, 0x8e, 0x34, 0x12, 0x52, 0x52, 0x00]);
                reply.extend((revision << 9).to_le_bytes());
                reply.extend([0x52, 0x00, 0x00]);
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
                // Endpoint 1 is also an OTA Upgrade client (output cluster 0x0019).
                let mut outputs: Vec<u16> = if cli.button_events {
                    vec![6, 8]
                } else {
                    vec![]
                };
                if p[3] == 1 {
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
                reply.extend(0x1122334455667788u64.to_le_bytes());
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
        && endpoint == 1
        && matches!(cluster, 0x0020 | 0x0025)
        && cli.zigbee4_device.is_some()
        && rf
            .first()
            .is_some_and(|control| control & 3 == if cluster == 0x0025 { 0 } else { 1 })
    {
        // The coordinator's answer to a trust-center check: record it, answer nothing.
        let hex = rf.iter().map(|b| format!("{b:02x}")).collect::<String>();
        zigbee4_audit(cli, &format!("{cluster:04x} encrypted={encrypted} {hex}"))?;
    } else if profile == 0x0104 && source == 1 && (1..=240).contains(&endpoint) && rf.len() >= 3 {
        let zcl = rf;
        let seq = zcl[1];
        let command = zcl[2];
        if cli.button_events && endpoint == 1 && cluster == 6 && zcl[0] & 3 == 0 && command == 0 {
            for (cluster, endpoint, bytes) in button_fixture::frames(
                cli.button_default_responses,
                cli.button_response_audit.as_deref(),
            )? {
                afterwards.push(incoming(cluster, endpoint, bytes));
            }
        }
        let mut values = state.lock().await;
        let values = &mut *values;
        if let Some(sleepy) = values.sleepy.as_mut().filter(|_| {
            endpoint == 1 && matches!(cluster, sleepy_parent::OTA | sleepy_ota::POLL_CONTROL)
        }) {
            // The sleepy client's parent holds the frame until the device polls.
            let now = tokio::time::Instant::now();
            for (cluster, frame) in sleepy.hold(now, cluster, zcl, &mut values.ota)? {
                afterwards.push(incoming(cluster, 1, frame));
            }
        } else if cluster == 0x19 && endpoint == 1 {
            for frame in values
                .ota
                .react(zcl, &cli.ota_mode, cli.ota_received.as_deref())?
            {
                afterwards.push(incoming(cluster, endpoint, frame));
            }
        } else if button_fixture::response(
            cli.button_response_audit.as_deref(),
            cluster,
            endpoint,
            zcl,
        )? {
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
                bail!("injected loss after toggle execution");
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
            // The first command to endpoint 2 starts the fault modes that need a running
            // network: the flood, the taken-over address and the overflowed response.
            if endpoint == 2 && !values.triggered {
                values.triggered = true;
                if cli.reply_flood {
                    afterwards.extend(reply_flood());
                }
                values.taken_over = cli.address_lookup == "taken-over";
                values.overflow_next = cli.overflow_once;
            }
        } else if cli.reply_flood && cluster == 0x0020 && zcl[0] & 3 == 1 && command == 0 {
            // The sleepy device never acknowledges the Check-in Response; the NCP reports
            // its delivery as failed.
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
                        let (manufacturer, model) = cli.device_identity.as_ref().map_or(
                            ("zeesm protocol fixture", "EZSP two-channel relay"),
                            |(m, d)| (m.as_str(), d.as_str()),
                        );
                        let text = if id == 0x4000 {
                            "1.2.3"
                        } else if id == 4 {
                            manufacturer
                        } else {
                            model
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
            // A Zigbee 4.0 device checks its trust center after its identity is read: a Keep
            // Alive read of the base and jitter, then a Poll Control check-in.
            if cluster == 0 && endpoint == 1 && cli.zigbee4_device.is_some() {
                afterwards.push(incoming(0x0025, 1, vec![0x00, 0x51, 0x00, 0, 0, 1, 0]));
                afterwards.push(incoming(0x0020, 1, vec![0x09, 0x52, 0x00]));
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

    Ok(afterwards)
}
/// `--device-identity`: a manufacturer name and a model identifier.
fn device_identity(value: &str) -> Result<(String, String), String> {
    value
        .split_once(':')
        .map(|(manufacturer, model)| (manufacturer.to_owned(), model.to_owned()))
        .ok_or_else(|| "manufacturer:model required".to_owned())
}
/// A 16-bit value written as hex digits, such as an EmberZNet stack version.
fn hex16(value: &str) -> Result<u16, std::num::ParseIntError> {
    u16::from_str_radix(value, 16)
}
