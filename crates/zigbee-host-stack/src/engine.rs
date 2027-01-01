//! I/O-independent coordinator and Trust Center engine for one Zigbee network.
//!
//! The engine consumes received radio frames, transmit completions, elapsed time and
//! application requests, and produces bounded effects: frames to transmit, source-match
//! changes, state to persist, delivered APS data and request outcomes. It performs no
//! I/O, owns no clock and holds only per-network state.
use crate::{
    aps, dlk, mac, nwk,
    security::{self, Key},
};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

mod children;
mod conflicts;
mod fragments;
mod joiners;
mod rotation;
mod routing;

pub use fragments::{MAX_TRANSFER, REASSEMBLIES, TRANSFERS};
use fragments::{Reassembly, Transfer};
use rotation::Rotation;
pub use rotation::{KEY_GRACE_MS, KEY_SWITCH_DELAY_MS, SWITCH_BROADCASTS};
pub use routing::{BROADCAST_TABLE, DISCOVERIES};
use routing::{Broadcast, Discovery, RelayedRequest, Sent};

/// The largest PSDU the radio sends, without its two-byte FCS (aMaxPHYPacketSize 127).
pub const MAX_PSDU: usize = 125;
/// A MAC data frame within the PAN: frame control, sequence number, PAN ID and short
/// destination and source addresses.
const MAC_DATA_HEADER: usize = 9;
/// The coordinator's NWK header: frame control, addresses, radius, sequence number and its
/// own IEEE address, which every frame it builds carries.
const NWK_HEADER: usize = 16;
/// NWK auxiliary header with the extended nonce, and the 32-bit MIC.
const NWK_SECURITY: usize = 14 + security::MIC;
/// APS auxiliary header with the extended nonce, and the 32-bit MIC.
const APS_SECURITY: usize = 13 + security::MIC;
/// The APS header of a unicast or broadcast data frame, and of a group frame.
const APS_DATA_HEADER: usize = 8;
const APS_GROUP_HEADER: usize = 9;

/// Outgoing NWK/APS frame counters are reserved durably in blocks.
pub const COUNTER_BLOCK: u32 = 4096;
/// APS counters a durable reservation covers. A peer acknowledges and then drops an APS
/// frame whose counter it recently saw from the same sender, so a restart starts past every
/// counter used since the last write: its first 112 counters differ from the last 16 used.
const APS_BLOCK: u8 = 128;
const MAX_OUTPUTS: usize = 512;
const MAX_INDIRECT_PER_CHILD: usize = 8;
/// Indirect frames expire if the child does not poll in time (Zigbee indirect persistence).
const INDIRECT_EXPIRY_MS: u64 = 7_680;
const APS_ACK_WAIT_MS: u64 = 1_600;
const APS_RETRIES: u8 = 3;
const LINK_STATUS_MS: u64 = 15_000;
/// Link Status entries per frame; longer lists go out over several frames.
const LINK_STATUS_ENTRIES: usize = 20;
/// A router not heard for three link-status periods is no longer a neighbor (nwkRouterAgeLimit).
const NEIGHBOR_AGE_MS: u64 = 3 * LINK_STATUS_MS;
/// A joined device heard directly is reported reachable at most this often: a router's link
/// status every 15 s costs one `Output::Heard` a minute.
pub const HEARD_REPORT_MS: u64 = 60_000;
/// Neighbor table entries per Mgmt_Lqi_rsp: 22 bytes each within the 82-byte APS payload.
const NEIGHBORS_PER_PAGE: usize = 3;
/// Routing table entries per Mgmt_Rtg_rsp: 5 bytes each.
const ROUTES_PER_PAGE: usize = 10;
/// Many-to-one route requests: every 60 s while routers are joined, and sooner, at most every
/// 10 s, after a route fails.
const MANY_TO_ONE_MS: u64 = 60_000;
const MANY_TO_ONE_GAP_MS: u64 = 10_000;
/// Hops a many-to-one route request travels (nwkConcentratorRadius).
const CONCENTRATOR_RADIUS: u8 = 10;
/// Route requests for the coordinator already answered, each answered once.
const ROUTE_REPLIES: usize = 16;
const ROUTE_REPLY_MS: u64 = 10_000;
const DUPLICATE_ENTRIES: usize = 1024;
const DUPLICATE_MS: u64 = 10_000;
const RADIUS: u8 = 30;
/// Install-code link keys held while pairing is open.
pub const MAX_INSTALL_CODES: usize = 16;
/// apsSecurityTimeOutPeriod: how long a negotiated key may wait for its verification.
const NEGOTIATION_MS: u64 = 10_000;
/// How long the key a known device associated anew with is accepted besides its own, until its
/// first APS-secured frame tells which it holds: its link key request follows within seconds.
const ASSOCIATED_KEY_MS: u64 = 300_000;
/// Zigbee 4.0 key negotiations (and offered methods) held at once, across devices.
const MAX_NEGOTIATIONS: usize = 8;
/// Incoming frame counters that advanced are written at most this long afterwards, so an
/// abrupt crash forgets at most the frames of the last minute. A caller that stops the
/// engine in order writes [`Engine::state`] at once.
pub const FRESHNESS_MS: u64 = 60_000;
/// Mgmt_NWK_Update_req broadcasts announcing a channel change, one second apart.
pub const CHANNEL_BROADCASTS: u8 = 5;
const CHANNEL_SPACING_MS: u64 = 1_000;
/// Mgmt_NWK_Update_req; a scan duration of 0xFE asks for a channel change.
const MGMT_NWK_UPDATE_REQ: u16 = 0x0038;
// ZDO statuses (Zigbee PRO 2023 Table 2-129); the TLV statuses as zigbee-herdsman at 4320ae94
// enumerates them (MIT, no code copied), and SECURITY_FAIL as section 4.4.7 names it.
const ZDO_SUCCESS: u8 = 0x00;
const ZDO_INV_REQUESTTYPE: u8 = 0x80;
const ZDO_NOT_PERMITTED: u8 = 0x8b;
const ZDO_NOT_AUTHORIZED: u8 = 0x8d;
const ZDO_TEMPORARY_FAILURE: u8 = 0x92;
const ZDO_SECURITY_FAIL: u8 = 0xad;
const ZDO_MISSING_TLV: u8 = 0xd6;
const ZDO_INVALID_TLV: u8 = 0xd7;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Network {
    pub ieee: u64,
    pub channel: u8,
    pub pan_id: u16,
    pub extended_pan_id: u64,
    pub network_key: Key,
    pub key_sequence: u8,
    pub tc_link_key: Key,
    pub update_id: u8,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    pub ieee: u64,
    pub short: u16,
    pub capability: u8,
    /// Unique Trust Center link key issued after a Request Key, if any.
    pub link_key: Option<Key>,
    /// The link key came from Zigbee 4.0 key negotiation; an anonymous negotiation can no
    /// longer replace it.
    pub negotiated: bool,
    /// The device's Zigbee 4.0 authentication token (a symmetric passphrase), once issued.
    pub token: Option<Key>,
    /// The device associated with the coordinator itself, which is its parent; a device that
    /// joined or rejoined through a router is not.
    pub child: bool,
    /// The Requested Timeout an end-device child asked for in its End Device Timeout Request
    /// (Zigbee PRO 3.4.11); none means nwkEndDeviceTimeoutDefault (256 minutes).
    pub timeout: Option<u8>,
    /// A Zigbee Direct Virtual Device (isVirtualDevice, Zigbee PRO 2023 4.6.3.2.2.4): it joined
    /// through a Zigbee Direct Device and never receives the network key, only the Basic
    /// Authorization Key derived from it.
    pub virtual_device: bool,
}
impl Device {
    pub fn rx_on(&self) -> bool {
        self.capability & mac::CAP_RX_ON_WHEN_IDLE != 0
    }
    pub fn router(&self) -> bool {
        self.capability & mac::CAP_DEVICE_TYPE_FFD != 0
    }
}

/// A device the network holds by its identity alone: it was moved here from a radio that did
/// not record its network address. It keeps its link key and takes the address it is next heard
/// from ([`Output::Addressed`]); until then nothing can be sent to it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unaddressed {
    pub ieee: u64,
    pub capability: u8,
    pub link_key: Option<Key>,
    pub negotiated: bool,
    pub token: Option<Key>,
}

/// A channel change whose announcements may have started. The coordinator moves once they
/// are sent; a restart announces it again on the current channel and then moves, so devices
/// that already moved are joined and the others still hear it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChannelChange {
    pub channel: u8,
    /// The NWK update ID the announcements carry and the network takes on.
    pub update_id: u8,
}

/// A PAN identifier change whose announcements may have started after a PAN identifier
/// conflict (Zigbee PRO 3.6.1.13); it completes like a channel change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PanChange {
    pub pan_id: u16,
    /// The NWK update ID the announcements carry and the network takes on.
    pub update_id: u8,
}

/// A network key update (Zigbee PRO 4.6.3.4) recorded before the new key leaves the host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyUpdate {
    pub key: Key,
    pub sequence: u8,
    /// Every device was sent the key and the Switch-Key announcements may have started; a
    /// restart announces them again instead of distributing the key again.
    pub switching: bool,
    /// NWK frame counters accepted under the new key before the coordinator switched to it.
    pub incoming: BTreeMap<u64, u32>,
}

/// The network key the active one replaced, still accepted from devices that have not
/// switched yet, with the NWK frame counters last accepted under it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreviousKey {
    pub key: Key,
    pub sequence: u8,
    pub incoming: BTreeMap<u64, u32>,
}

/// Durable state: identity, keys, the outgoing counter reservation, joined devices and the
/// freshness of the frames received from them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct State {
    pub network: Network,
    /// Outgoing counters may be used up to, but not including, this value.
    pub counter_reserved: u32,
    /// The APS counter a restart starts from, beyond every counter used before it.
    pub aps_next: u8,
    pub devices: Vec<Device>,
    /// Devices held without their network address; they count against the device limit.
    pub unaddressed: Vec<Unaddressed>,
    /// The last NWK frame counter accepted from each joined device that sent one under the
    /// active network key: a restart keeps rejecting frames heard before it. Only joined
    /// devices are listed.
    pub incoming: BTreeMap<u64, u32>,
    /// The last APS frame counter accepted from each joined device under its link key (and
    /// the key-transport and key-load keys derived from it): a replayed link-key secured APS
    /// frame is refused, also after a restart. A new link key starts it again.
    pub aps_incoming: BTreeMap<u64, u32>,
    pub channel_change: Option<ChannelChange>,
    pub pan_change: Option<PanChange>,
    pub key_update: Option<KeyUpdate>,
    pub previous_key: Option<PreviousKey>,
    /// Written by a running engine; a caller that stops it in order writes
    /// [`Engine::stopped`] instead. A start that finds it set knows the previous run ended
    /// without its final write ([`Engine::restarted_abruptly`]).
    pub running: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Limits {
    pub devices: usize,
    pub direct_children: usize,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            devices: 250,
            direct_children: 64,
        }
    }
}

/// Trust Center rules the operator chooses. The defaults are the built-in rules: devices may
/// join without an install code, and a device without its own link key rejoins unsecured only
/// while pairing is open.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Policy {
    /// New devices are admitted only with a key derived from their install code.
    pub install_codes_required: bool,
    /// A known device without its own link key may also rejoin unsecured, receiving the
    /// network key under the well-known key, while pairing is closed.
    pub unsecured_rejoins: bool,
    /// allowVirtualDevices (Zigbee PRO 2023 Table 4-41): Zigbee Direct Virtual Devices are
    /// admitted under the same rules as other joiners and receive a Basic Authorization Key
    /// instead of the network key. Off, they are refused.
    pub virtual_devices: bool,
    /// The application serves the Green Power cluster on endpoint 242 as a Combo Basic, sink
    /// and proxy (Green Power Basic 1.1.2, A.3.2.7): Active_EP_rsp lists the endpoint and
    /// Simple_Desc_rsp describes it.
    pub green_power: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Destination {
    Device(u16),
    Broadcast(u16),
    Group(u16),
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DataRequest {
    pub handle: u32,
    pub destination: Destination,
    pub profile: u16,
    pub cluster: u16,
    pub source_endpoint: u8,
    pub destination_endpoint: u8,
    pub payload: Vec<u8>,
    pub ack: bool,
    /// APS security with the device's link key (unicast only).
    pub secured: bool,
    /// Send a broadcast or group frame on behalf of another sender (proxy aliasing, Green
    /// Power Basic 1.1.2 A.2.5, A.3.6.3.3): the NWK source address and sequence number and the
    /// APS counter are the alias's, and the NWK header names no source IEEE address.
    pub alias: Option<Alias>,
    /// The NWK radius; none uses the default of 30.
    pub radius: Option<u8>,
}
/// The NWK source address and the sequence number (also the APS counter) of a frame sent on
/// behalf of another sender.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Alias {
    pub source: u16,
    pub sequence: u8,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    Data(DataRequest),
    /// Open (`seconds` > 0) or close association with the coordinator itself.
    PermitJoin {
        seconds: u8,
    },
    /// Open or close the Trust Center window for devices that routers report joining
    /// through them (APS Update Device); a closed window refuses them.
    Admit {
        seconds: u8,
    },
    /// Ask a device to leave; `rejoin` lets it come back.
    Leave {
        ieee: u64,
        rejoin: bool,
        handle: u32,
    },
    /// Move the network to `channel` (11-26): record the change durably, announce it with
    /// Mgmt_NWK_Update_req broadcasts (and to sleeping children of the coordinator when they
    /// poll), then move. `handle` is confirmed once the coordinator moved.
    ChangeChannel {
        channel: u8,
        handle: u32,
    },
    /// Replace the network key with `key` (Zigbee PRO 4.6.3.4): record the update durably,
    /// send the key to every device (unicast under its link key, or one broadcast under the
    /// current network key when `broadcast`), then announce the switch with Switch-Key
    /// broadcasts and switch. `handle` is confirmed once the coordinator switched.
    RotateKey {
        key: Key,
        broadcast: bool,
        handle: u32,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Indication {
    pub source: u16,
    pub source_ieee: Option<u64>,
    pub group: Option<u16>,
    pub broadcast: bool,
    pub profile: u16,
    pub cluster: u16,
    pub source_endpoint: u8,
    pub destination_endpoint: u8,
    pub payload: Vec<u8>,
    pub lqi: u8,
    /// The frame arrived with APS (link-key) security.
    pub secured: bool,
}

/// The refusal of a frame for which no route is known and none can be discovered.
pub const NO_ROUTE: &str = "no route to the device";
/// The refusal of a frame for a sleeping child whose indirect queue is full.
pub const CHILD_QUEUE_FULL: &str = "child queue full";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Handed to the radio (and, for APS-acknowledged unicast, acknowledged end to end).
    Delivered,
    /// The radio or APS acknowledgement failed; delivery is uncertain.
    Uncertain,
    /// Refused before transmission.
    Rejected(&'static str),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SourceMatch {
    AddShort(u16),
    RemoveShort(u16),
    AddExtended(u64),
    RemoveExtended(u64),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Output {
    /// Transmit a PSDU (without FCS); answer with `Input::TransmitDone(token, ..)`.
    Transmit {
        token: u32,
        psdu: Vec<u8>,
    },
    SourceMatch(SourceMatch),
    /// Write this state durably; answer with `Input::Persisted`. Secure transmission waits
    /// for the first reservation. Outputs are applied in order, so a frame emitted after a
    /// `Persist` goes out only once that state is durable. Boxed: the state is much larger
    /// than every other output, and outputs queue.
    Persist(Box<State>),
    /// The coordinator now operates on this channel: receive on it and send every later
    /// frame on it.
    Channel(u8),
    Indication(Indication),
    Joined(Device),
    /// A device the network held without its address was heard from `short`, or took it at a
    /// rejoin, and is now an ordinary device of the network.
    Addressed {
        ieee: u64,
        short: u16,
    },
    /// A device already in the network rejoined: `secured` with the network key it holds, or
    /// unsecured, receiving the key again from the Trust Center (a Trust Center rejoin, or a
    /// new join under the same address).
    Rejoined {
        ieee: u64,
        short: u16,
        secured: bool,
        /// It joined anew by MAC association, at the coordinator or through a router (Update
        /// Device status 0x01), instead of rejoining: it had lost its network state, as a
        /// factory reset does, so its bindings, groups, scenes and reporting may be gone too.
        anew: bool,
    },
    Left {
        ieee: u64,
        short: u16,
    },
    Confirm {
        handle: u32,
        outcome: Outcome,
    },
    PermitJoin {
        until_ms: Option<u64>,
    },
    /// A Green Power device frame heard by the radio, with its reception: the Green Power
    /// sink checks it and the proxy forwards it.
    GreenPower {
        frame: crate::gp::Gpdf,
        lqi: u8,
        rssi: Option<i8>,
    },
    /// The coordinator now uses this PAN identifier after a PAN identifier conflict: send
    /// and receive with it from now on.
    PanId(u16),
    /// The network key with this sequence number is now the active one.
    NetworkKey {
        sequence: u8,
    },
    /// An end-device child neither polled nor sent anything within its timeout: it is no
    /// longer the coordinator's child and its queued frames were dropped (Zigbee PRO 3.6.10).
    ChildAged {
        ieee: u64,
        short: u16,
    },
    /// Two devices used this short address; the coordinator announced the conflict and gave
    /// its own end-device children that used it another address (Zigbee PRO 3.6.1.9).
    AddressConflict {
        short: u16,
    },
    /// A beacon or a joined device reported another network with this PAN identifier
    /// (Zigbee PRO 3.6.1.13); `changing` when the coordinator starts moving its network.
    PanConflict {
        pan_id: u16,
        changing: bool,
    },
    /// A joined device sent a frame that reached the coordinator directly, secured with the
    /// device's own identity and fresh, so it is reachable: a router's link status counts as
    /// well as its application frames. At most once per [`HEARD_REPORT_MS`] per device.
    Heard {
        ieee: u64,
        lqi: u8,
    },
    /// The outgoing security frame counter reached 0xFFFFFFFF: no further frame can be
    /// secured on this network, which has to be formed again.
    CounterExhausted,
}

#[derive(Debug)]
pub enum Input<'a> {
    /// A frame the radio received, with its link quality and, where the radio measured it,
    /// its signal strength in dBm.
    Received {
        psdu: &'a [u8],
        lqi: u8,
        rssi: Option<i8>,
    },
    TransmitDone {
        token: u32,
        acknowledged: bool,
    },
    Persisted,
    Request(Request),
    /// Time advanced; call whenever `next_deadline` elapses.
    Tick,
}

#[derive(Debug, Clone)]
struct Pending {
    psdu: Vec<u8>,
    expires: u64,
    /// Confirm this handle once the frame is handed to the child (unacknowledged APS).
    handle: Option<u32>,
    /// Send this device its network key under this link key once the frame is delivered
    /// (the response to an association or a Trust Center rejoin).
    key: Option<(u64, Key)>,
    /// The address the child polls with: its short address, or none for its extended one.
    address: Option<u16>,
    /// A copy of a channel-change announcement; the coordinator moves once none is waiting.
    notice: bool,
}
/// A channel change being announced.
#[derive(Debug, Clone, Copy)]
struct Moving {
    /// Confirmed once the coordinator moved; none when a restart resumed the change.
    handle: Option<u32>,
    /// Announcements sent so far.
    sent: u8,
    /// When the next announcement is due, and after the last one, when the coordinator moves.
    next: u64,
}
#[derive(Debug)]
struct AwaitAck {
    handle: u32,
    destination: u16,
    counter: u8,
    cluster: u16,
    profile: u16,
    endpoint: u8,
    frame: Vec<u8>,
    retries: u8,
    deadline: u64,
    /// A copy left the host; until then a failed route discovery refuses the request.
    transmitted: bool,
}
/// The last frame the radio received directly from a device: its link quality and time.
#[derive(Debug, Clone, Copy)]
struct Heard {
    lqi: u8,
    at: u64,
}
/// A negotiated link key waiting for the device to verify it.
#[derive(Debug)]
struct Negotiation {
    key: Key,
    deadline: u64,
}
/// Which network key secured a received frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Generation {
    Active,
    /// The key being distributed, before the coordinator switched to it.
    Next,
    /// The key the active one replaced.
    Previous,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Purpose {
    Plain,
    /// Confirm `handle` when the radio reports the result (no APS ack requested).
    Confirm(u32),
    /// Part of an APS-acknowledged exchange; the radio result alone confirms nothing.
    AwaitAck,
}

pub struct Engine {
    state: State,
    limits: Limits,
    policy: Policy,
    now: u64,
    counter: u32,
    persisted: bool,
    persisting: bool,
    mac_sequence: u8,
    nwk_sequence: u8,
    aps_counter: u8,
    token: u32,
    permit_until: Option<u64>,
    admit_until: Option<u64>,
    /// Link keys derived from install codes, by IEEE address: a device listed here receives
    /// its network key under this key instead of the default one. Forgotten when pairing
    /// closes everywhere.
    install_keys: BTreeMap<u64, Key>,
    /// Next hop for devices beyond direct range: the router a device joined through or whose
    /// relayed frames it last sent. Learned at runtime, bounded by the device limit.
    routes: BTreeMap<u16, u16>,
    /// Devices whose frames the radio received directly, by short address: the coordinator's
    /// neighbors. Only joined devices are listed, so it is bounded by the device limit.
    neighbors: BTreeMap<u16, Heard>,
    /// When each joined device was last reported reachable (`Output::Heard`), by IEEE
    /// address; bounded by the device limit.
    reachable: BTreeMap<u64, u64>,
    /// Source routes from route records, by destination: relays from the one nearest the
    /// destination to the one nearest the coordinator. Bounded by the device limit.
    source_routes: BTreeMap<u16, Vec<u16>>,
    /// The cost neighbor routers report for their link from the coordinator.
    reported_costs: BTreeMap<u16, u8>,
    next_many_to_one: u64,
    last_many_to_one: Option<u64>,
    /// A route failed: send a many-to-one route request as soon as the gap allows.
    many_to_one_soon: bool,
    route_request_id: u8,
    /// Route requests for the coordinator already answered: originator, identifier, expiry.
    answered: VecDeque<(u16, u8, u64)>,
    outputs: VecDeque<Output>,
    in_flight: BTreeMap<u32, Purpose>,
    /// Frames handed to a relay, by token: the destination whose route fails without an
    /// acknowledgement from that relay.
    relayed: BTreeMap<u32, u16>,
    /// Frames sent to a polling child, by token: unacknowledged, they return to the front of
    /// its queue until they expire.
    polled: BTreeMap<u32, (u64, Pending)>,
    /// The empty link status sent at start, which neighbor routers answer with their own.
    greeted: bool,
    /// The source-match entry each child with queued frames holds in the radio: its short
    /// address, or none for its extended address.
    matched: BTreeMap<u64, Option<u16>>,
    indirect: BTreeMap<u64, VecDeque<Pending>>,
    awaiting: Vec<AwaitAck>,
    held: VecDeque<(Vec<u8>, Purpose, u16)>,
    /// The last NWK frame counter of senders that are not joined devices, which are kept in
    /// the durable state instead; bounded by the device limit and forgotten on restart.
    strangers: BTreeMap<u64, u32>,
    /// When incoming counters that advanced since the last write are written.
    freshness_due: Option<u64>,
    /// The outgoing frame counter reached 0xFFFFFFFF and that was reported.
    exhausted: bool,
    moving: Option<Moving>,
    zdo_sequence: u8,
    duplicates: VecDeque<(u16, u8, u64)>,
    next_link_status: u64,
    pub dropped: u64,
    /// Secret randomness for ephemeral key-negotiation keys and authentication tokens; key
    /// negotiation is refused until it is set.
    entropy: Option<[u8; 32]>,
    entropy_uses: u64,
    /// Key negotiation method and pre-shared secret offered in a node descriptor response.
    offers: BTreeMap<u64, (dlk::Method, u8)>,
    negotiations: BTreeMap<u64, Negotiation>,
    /// The key a known device with its own link key associated anew with, and until when it is
    /// accepted, until its first APS-secured frame shows which of the two it holds: a device
    /// that left keeps its own, a factory-reset one has only this. Bounded by the devices.
    associated_with: BTreeMap<u64, (Key, u64)>,
    /// When each end-device child of the coordinator is aged out unless it polls or sends a
    /// frame first; bounded by the direct-child limit.
    child_deadlines: BTreeMap<u64, u64>,
    /// Route discoveries the coordinator started, with the frames waiting for them.
    discoveries: Vec<Discovery>,
    /// Route requests of other devices the coordinator passed on: where to send their replies.
    relayed_requests: VecDeque<RelayedRequest>,
    /// The broadcast transaction table: broadcasts seen, and those relayed or sent that wait
    /// for neighbors to repeat them (passive acknowledgement).
    broadcasts: VecDeque<Broadcast>,
    /// Relays held for their random broadcast jitter: when each is due.
    delayed: VecDeque<(u64, Vec<u8>)>,
    /// Fragmented transfers being sent, and being received.
    transfers: Vec<Transfer>,
    reassemblies: Vec<Reassembly>,
    /// Short addresses whose conflict was announced recently, and until when.
    conflicts: VecDeque<(u16, u64)>,
    /// PAN identifiers other networks were heard or reported to use.
    foreign_pans: VecDeque<u16>,
    /// When the last PAN identifier change started, which limits how often one starts.
    last_pan_change: Option<u64>,
    pan_moving: Option<Moving>,
    rotation: Option<Rotation>,
    /// Until when the previous network key is accepted, once the coordinator switched.
    key_grace: Option<u64>,
    /// Devices heard under the active key since the switch: when all were, the previous key
    /// is no longer accepted.
    switched: BTreeSet<u64>,
    /// Devices still using the previous key that were sent the new key again.
    reminded: BTreeSet<u64>,
    /// Pseudo-random state for broadcast jitter and new PAN identifiers.
    random: u64,
    /// The state this engine started from was written by an engine that never stopped in
    /// order: frame counters accepted in the minute before that could be accepted again.
    abrupt: bool,
}

impl Engine {
    /// Start from durable state. Outgoing counters resume at the previous reservation, so a
    /// restart never reuses a counter that might have been transmitted.
    /// APS counters resume at the reserved `aps_next`, so peers never reject the first
    /// frames after a restart as duplicates; `seed` randomizes MAC and NWK sequence numbers.
    /// A channel change, PAN identifier change or network key update the state records is
    /// announced again and completed.
    pub fn new(mut state: State, limits: Limits, now: u64, seed: u64) -> Self {
        let counter = state.counter_reserved;
        // Routers already joined get a many-to-one route request as soon as the engine runs.
        let routers = state.devices.iter().any(Device::router);
        let aps_counter = state.aps_next.wrapping_sub(1);
        let resume = |recorded: bool| {
            recorded.then_some(Moving {
                handle: None,
                sent: 0,
                next: now,
            })
        };
        let moving = resume(state.channel_change.is_some());
        let pan_moving = resume(state.pan_change.is_some());
        let rotation = state
            .key_update
            .as_ref()
            .map(|update| Rotation::resume(update, &state.devices, now));
        let key_grace = state
            .previous_key
            .as_ref()
            .map(|_| now + rotation::KEY_GRACE_MS);
        let abrupt = state.running;
        state.running = true;
        let mut engine = Self {
            state,
            limits,
            policy: Policy::default(),
            now,
            counter,
            persisted: false,
            persisting: false,
            mac_sequence: (seed & 0xff) as u8,
            nwk_sequence: ((seed >> 8) & 0xff) as u8,
            aps_counter,
            token: 0,
            permit_until: None,
            admit_until: None,
            install_keys: BTreeMap::new(),
            routes: BTreeMap::new(),
            neighbors: BTreeMap::new(),
            reachable: BTreeMap::new(),
            source_routes: BTreeMap::new(),
            reported_costs: BTreeMap::new(),
            next_many_to_one: now + MANY_TO_ONE_MS,
            last_many_to_one: None,
            many_to_one_soon: routers,
            route_request_id: (seed >> 16) as u8,
            answered: VecDeque::new(),
            outputs: VecDeque::new(),
            in_flight: BTreeMap::new(),
            relayed: BTreeMap::new(),
            polled: BTreeMap::new(),
            greeted: false,
            matched: BTreeMap::new(),
            indirect: BTreeMap::new(),
            awaiting: Vec::new(),
            held: VecDeque::new(),
            strangers: BTreeMap::new(),
            freshness_due: None,
            exhausted: false,
            moving,
            zdo_sequence: (seed >> 24) as u8,
            duplicates: VecDeque::new(),
            next_link_status: now + LINK_STATUS_MS,
            dropped: 0,
            entropy: None,
            entropy_uses: 0,
            offers: BTreeMap::new(),
            negotiations: BTreeMap::new(),
            associated_with: BTreeMap::new(),
            child_deadlines: BTreeMap::new(),
            discoveries: Vec::new(),
            relayed_requests: VecDeque::new(),
            broadcasts: VecDeque::new(),
            delayed: VecDeque::new(),
            transfers: Vec::new(),
            reassemblies: Vec::new(),
            conflicts: VecDeque::new(),
            foreign_pans: VecDeque::new(),
            last_pan_change: None,
            pan_moving,
            rotation,
            key_grace,
            switched: BTreeSet::new(),
            reminded: BTreeSet::new(),
            // xorshift needs a state other than zero.
            random: seed.rotate_left(17) | 1,
            abrupt,
        };
        // Every end-device child starts with its whole timeout.
        let children: Vec<u64> = engine
            .state
            .devices
            .iter()
            .filter(|d| d.child && !d.router())
            .map(|d| d.ieee)
            .collect();
        for ieee in children {
            engine.keep_alive(ieee);
        }
        engine.reserve();
        engine
    }
    pub fn state(&self) -> &State {
        &self.state
    }
    /// The state to write when the engine stops in order: the same as [`Engine::state`],
    /// marked as written by a stopped engine.
    pub fn stopped(&mut self) -> &State {
        self.state.running = false;
        &self.state
    }
    /// The state this engine started from was written by an engine that never stopped in
    /// order: frames received in the minute before then could be accepted once more.
    pub fn restarted_abruptly(&self) -> bool {
        self.abrupt
    }
    /// The transmission answers a child's poll, which it waits for with its receiver on only
    /// briefly: the caller should send it before other queued frames.
    pub fn urgent(&self, token: u32) -> bool {
        self.polled.contains_key(&token)
    }
    /// Secret random bytes from an approved system source. Zigbee 4.0 key negotiation and
    /// authentication tokens derive their secrets from it.
    pub fn set_entropy(&mut self, secret: [u8; 32]) {
        self.entropy = Some(secret);
    }
    /// Trust Center rules for joins and rejoins from now on; devices already joined stay.
    pub fn set_policy(&mut self, policy: Policy) {
        self.policy = policy;
    }
    /// A device not yet in the network may be admitted: with an install code when required.
    fn admits_new(&self, ieee: u64) -> bool {
        !self.policy.install_codes_required || self.install_keys.contains_key(&ieee)
    }
    /// 32 secret bytes for `purpose`, distinct for every use.
    fn secret(&mut self, purpose: &[u8], ieee: u64) -> Option<[u8; 32]> {
        let entropy = self.entropy?;
        self.entropy_uses += 1;
        let mut context = purpose.to_vec();
        context.extend(ieee.to_le_bytes());
        context.extend(self.entropy_uses.to_le_bytes());
        Some(dlk::expand(&entropy, &context))
    }
    pub fn device(&self, ieee: u64) -> Option<&Device> {
        self.state.devices.iter().find(|d| d.ieee == ieee)
    }
    pub fn device_by_short(&self, short: u16) -> Option<&Device> {
        self.state.devices.iter().find(|d| d.short == short)
    }
    /// Every device the network holds, with or without its address.
    fn device_count(&self) -> usize {
        self.state.devices.len() + self.state.unaddressed.len()
    }
    /// A device held without its address takes `short` when no other device has it.
    fn recall(&mut self, ieee: u64, short: u16) {
        if !(1..0xfff8).contains(&short) || self.device_by_short(short).is_some() {
            return;
        }
        let Some(index) = self.state.unaddressed.iter().position(|u| u.ieee == ieee) else {
            return;
        };
        let kept = self.state.unaddressed.remove(index);
        self.state.devices.push(Device {
            ieee,
            short,
            capability: kept.capability,
            link_key: kept.link_key,
            negotiated: kept.negotiated,
            token: kept.token,
            child: false,
            timeout: None,
            virtual_device: false,
        });
        // The frame that named it was counted for a stranger; it stays heard.
        if let Some(counter) = self.strangers.remove(&ieee) {
            self.state.incoming.insert(ieee, counter);
        }
        self.persist();
        self.emit(Output::Addressed { ieee, short });
    }
    pub fn poll(&mut self) -> Option<Output> {
        self.outputs.pop_front()
    }
    /// Let `ieee` join with `key`, the link key derived from its install code, until pairing
    /// closes everywhere. Returns false when [`MAX_INSTALL_CODES`] other devices are listed.
    pub fn install_code(&mut self, ieee: u64, key: Key) -> bool {
        if self.install_keys.len() >= MAX_INSTALL_CODES && !self.install_keys.contains_key(&ieee) {
            return false;
        }
        self.install_keys.insert(ieee, key);
        true
    }
    /// How many install-code keys are held for the open pairing window.
    pub fn install_codes(&self) -> usize {
        self.install_keys.len()
    }
    /// Pairing closed on the coordinator and on the trust center: forget install-code keys.
    fn closed(&mut self) {
        if self.permit_until.is_none() && self.admit_until.is_none() {
            self.install_keys.clear();
        }
    }
    /// The earliest time the engine needs a `Tick`.
    pub fn next_deadline(&self) -> u64 {
        let mut next = self.next_link_status;
        if self.persisted && self.state.devices.iter().any(Device::router) {
            next = next.min(if self.many_to_one_soon {
                self.last_many_to_one
                    .map_or(self.now, |t| t + MANY_TO_ONE_GAP_MS)
                    .min(self.next_many_to_one)
            } else {
                self.next_many_to_one
            });
        }
        for until in [self.permit_until, self.admit_until].into_iter().flatten() {
            next = next.min(until);
        }
        for ack in &self.awaiting {
            next = next.min(ack.deadline);
        }
        for negotiation in self.negotiations.values() {
            next = next.min(negotiation.deadline);
        }
        for queue in self.indirect.values() {
            if let Some(p) = queue.front() {
                next = next.min(p.expires);
            }
        }
        if let Some(due) = self.freshness_due {
            next = next.min(due);
        }
        // A move that waits for announcements to sleeping children wakes on their delivery
        // or expiry instead.
        if let Some(moving) = self.moving
            && self.persisted
            && (moving.sent < CHANNEL_BROADCASTS || self.now < moving.next)
        {
            next = next.min(moving.next);
        }
        if let Some(moving) = self.pan_moving
            && self.persisted
            && (moving.sent < conflicts::PAN_BROADCASTS || self.now < moving.next)
        {
            next = next.min(moving.next);
        }
        if let Some(due) = self.rotation.as_ref().and_then(|r| r.due(self.now))
            && self.persisted
        {
            next = next.min(due);
        }
        for deadline in [self.key_grace]
            .into_iter()
            .flatten()
            .chain(self.child_deadlines.values().copied())
            .chain(self.discoveries.iter().map(Discovery::due))
            .chain(self.broadcasts.iter().filter_map(Broadcast::due))
            .chain(self.delayed.iter().map(|d| d.0))
            .chain(self.transfers.iter().map(|t| t.deadline))
            .chain(self.reassemblies.iter().map(|r| r.expires))
        {
            next = next.min(deadline);
        }
        next
    }

    pub fn handle(&mut self, now: u64, input: Input<'_>) {
        self.now = self.now.max(now);
        match input {
            Input::Received { psdu, lqi, rssi } => self.received(psdu, lqi, rssi),
            Input::TransmitDone {
                token,
                acknowledged,
            } => self.transmitted(token, acknowledged),
            Input::Persisted => {
                self.persisting = false;
                self.persisted = true;
                while let Some((frame, purpose, _)) = self.held.pop_front() {
                    self.transmit(frame, purpose);
                }
            }
            Input::Request(request) => self.request(request),
            Input::Tick => {}
        }
        self.maintain();
    }

    fn emit(&mut self, output: Output) {
        if self.outputs.len() >= MAX_OUTPUTS {
            self.dropped += 1;
            return;
        }
        self.outputs.push_back(output);
    }
    fn reserve(&mut self) {
        if self.persisting {
            return;
        }
        self.state.counter_reserved = self.counter.saturating_add(COUNTER_BLOCK);
        self.state.aps_next = self.aps_counter.wrapping_add(1).wrapping_add(APS_BLOCK);
        self.persisting = true;
        self.persist();
    }
    /// Every write carries the current incoming counters.
    fn persist(&mut self) {
        self.freshness_due = None;
        self.emit(Output::Persist(Box::new(self.state.clone())));
    }
    /// A device starts its frame counter again (it joined or rejoined without the network
    /// key): forget the last counter seen from it under every key.
    fn restart_counter(&mut self, ieee: u64) {
        self.state.incoming.remove(&ieee);
        self.state.aps_incoming.remove(&ieee);
        self.strangers.remove(&ieee);
        if let Some(update) = &mut self.state.key_update {
            update.incoming.remove(&ieee);
        }
        if let Some(previous) = &mut self.state.previous_key {
            previous.incoming.remove(&ieee);
        }
    }
    /// Next outgoing security counter, or `None` while no durable reservation covers it. The
    /// value 0xFFFFFFFF is never used (Zigbee PRO 4.3.1.1, 4.4.1.1): one counter serves NWK and
    /// APS frames under every key for the life of the network, so once it is reached nothing
    /// more can be secured, which is reported once.
    fn next_counter(&mut self) -> Option<u32> {
        if self.counter == u32::MAX {
            if !self.exhausted {
                self.exhausted = true;
                self.emit(Output::CounterExhausted);
            }
            return None;
        }
        if !self.persisted || self.counter >= self.state.counter_reserved {
            if self.counter
                >= self
                    .state
                    .counter_reserved
                    .saturating_sub(COUNTER_BLOCK / 2)
            {
                self.reserve();
            }
            return None;
        }
        let value = self.counter;
        self.counter += 1;
        if self.counter.saturating_add(COUNTER_BLOCK / 2) >= self.state.counter_reserved
            && self.state.counter_reserved < u32::MAX
        {
            self.reserve();
        }
        Some(value)
    }
    fn next_mac(&mut self) -> u8 {
        self.mac_sequence = self.mac_sequence.wrapping_add(1);
        self.mac_sequence
    }
    fn next_nwk(&mut self) -> u8 {
        self.nwk_sequence = self.nwk_sequence.wrapping_add(1);
        self.nwk_sequence
    }
    fn next_aps(&mut self) -> u8 {
        self.aps_counter = self.aps_counter.wrapping_add(1);
        // Renew the reservation halfway through it.
        if self
            .state
            .aps_next
            .wrapping_sub(self.aps_counter.wrapping_add(1))
            <= APS_BLOCK / 2
        {
            self.reserve();
        }
        self.aps_counter
    }
    fn transmit(&mut self, psdu: Vec<u8>, purpose: Purpose) {
        self.token = self.token.wrapping_add(1);
        self.in_flight.insert(self.token, purpose);
        let token = self.token;
        self.emit(Output::Transmit { token, psdu });
    }

    fn mac_frame(
        &mut self,
        destination: mac::Address,
        payload: Vec<u8>,
        kind: mac::Kind,
    ) -> mac::Frame {
        let broadcast = destination == mac::Address::Short(mac::BROADCAST);
        mac::Frame {
            kind,
            pending: false,
            ack_request: !broadcast && destination != mac::Address::None,
            sequence: self.next_mac(),
            destination_pan: Some(self.state.network.pan_id),
            destination,
            source_pan: None,
            source: mac::Address::Short(0),
            payload,
        }
    }

    /// Build a NWK frame exactly as given, from the coordinator; `secure` frames wait for a
    /// counter reservation.
    fn nwk_frame_as_built(&mut self, mut header: nwk::Header, payload: &[u8]) -> Option<Vec<u8>> {
        header.source = 0;
        header.sequence = self.next_nwk();
        self.seal(&header, payload, None)
    }
    fn nwk_header(&self, destination: u16, command: bool, secure: bool, radius: u8) -> nwk::Header {
        nwk::Header {
            command,
            discover_route: if destination >= 0xfff8 { 0 } else { 1 },
            secure,
            destination,
            source: 0,
            radius,
            sequence: 0,
            destination_ieee: None,
            source_ieee: Some(self.state.network.ieee),
            end_device_initiator: false,
            source_route: None,
        }
    }

    fn queue_indirect(
        &mut self,
        ieee: u64,
        short: Option<u16>,
        psdu: Vec<u8>,
        handle: Option<u32>,
        key: Option<(u64, Key)>,
    ) {
        self.queue_pending(
            ieee,
            Pending {
                psdu,
                expires: self.now + INDIRECT_EXPIRY_MS,
                handle,
                key,
                address: short,
                notice: false,
            },
        );
    }
    fn queue_pending(&mut self, ieee: u64, pending: Pending) {
        let short = pending.address;
        let queue = self.indirect.entry(ieee).or_default();
        if queue.len() >= MAX_INDIRECT_PER_CHILD {
            if let Some(handle) = pending.handle {
                self.emit(Output::Confirm {
                    handle,
                    outcome: Outcome::Rejected(CHILD_QUEUE_FULL),
                });
            }
            return;
        }
        let first = queue.is_empty();
        queue.push_back(pending);
        if first {
            self.match_source(ieee, short);
        }
    }

    fn request(&mut self, request: Request) {
        match request {
            Request::PermitJoin { seconds } => {
                self.permit_until = (seconds > 0).then(|| self.now + u64::from(seconds) * 1000);
                self.emit(Output::PermitJoin {
                    until_ms: self.permit_until,
                });
                self.closed();
            }
            Request::Admit { seconds } => {
                self.admit_until = (seconds > 0).then(|| self.now + u64::from(seconds) * 1000);
                self.closed();
            }
            Request::Leave {
                ieee,
                rejoin,
                handle,
            } => {
                let Some(device) = self.device(ieee).cloned() else {
                    self.emit(Output::Confirm {
                        handle,
                        outcome: Outcome::Rejected("unknown device"),
                    });
                    return;
                };
                let mut header = self.nwk_header(device.short, true, true, 1);
                header.destination_ieee = Some(ieee);
                let options = nwk::LEAVE_REQUEST | if rejoin { nwk::LEAVE_REJOIN } else { 0 };
                self.unicast(header, &[nwk::CMD_LEAVE, options], Purpose::Confirm(handle));
            }
            Request::Data(data) => self.data(data),
            Request::ChangeChannel { channel, handle } => self.change_channel(channel, handle),
            Request::RotateKey {
                key,
                broadcast,
                handle,
            } => self.rotate_key(key, broadcast, handle),
        }
    }
    /// A change of channel, PAN identifier or network key is in progress; another one waits
    /// until it completed.
    fn changing(&self) -> Option<&'static str> {
        if self.moving.is_some() || self.state.channel_change.is_some() {
            Some("a channel change is in progress")
        } else if self.pan_moving.is_some() || self.state.pan_change.is_some() {
            Some("a PAN identifier change is in progress")
        } else if self.rotation.is_some() || self.state.key_update.is_some() {
            Some("a network key update is in progress")
        } else {
            None
        }
    }
    fn change_channel(&mut self, channel: u8, handle: u32) {
        let refused = if !(11..=26).contains(&channel) {
            Some("channel must be 11 to 26")
        } else if let Some(reason) = self.changing() {
            Some(reason)
        } else if !self.persisted {
            Some("security counter reservation pending")
        } else {
            None
        };
        if let Some(reason) = refused {
            self.emit(Output::Confirm {
                handle,
                outcome: Outcome::Rejected(reason),
            });
            return;
        }
        if channel == self.state.network.channel {
            self.emit(Output::Confirm {
                handle,
                outcome: Outcome::Delivered,
            });
            return;
        }
        // The intent is durable before the first announcement goes out.
        self.state.channel_change = Some(ChannelChange {
            channel,
            update_id: self.state.network.update_id.wrapping_add(1),
        });
        self.moving = Some(Moving {
            handle: Some(handle),
            sent: 0,
            next: self.now,
        });
        self.persist();
        self.announce_channel();
    }
    /// The next Mgmt_NWK_Update_req broadcast of the change in progress. The first one also
    /// waits in the queue of every sleeping child of the coordinator, which hears no
    /// broadcast while its receiver is off.
    fn announce_channel(&mut self) {
        let (Some(change), Some(mut moving)) = (self.state.channel_change, self.moving) else {
            return;
        };
        self.zdo_sequence = self.zdo_sequence.wrapping_add(1);
        let mut payload = vec![self.zdo_sequence];
        payload.extend((1u32 << change.channel).to_le_bytes());
        payload.extend([0xfe, change.update_id]);
        let counter = self.next_aps();
        let frame = aps::Frame {
            kind: aps::Kind::Data,
            delivery: aps::DELIVERY_BROADCAST,
            ack_request: false,
            destination_endpoint: Some(0),
            group: None,
            cluster: MGMT_NWK_UPDATE_REQ,
            profile: 0,
            source_endpoint: 0,
            counter,
            payload,
        }
        .encode();
        let header = self.nwk_header(nwk::BROADCAST_ALL, false, true, RADIUS);
        let Some(nwk) = self.broadcast(header, &frame, Purpose::Plain) else {
            // No counter is reserved yet: try again once one is.
            return;
        };
        if moving.sent == 0 {
            self.copy_to_sleepers(&nwk, true);
        }
        moving.sent += 1;
        moving.next = self.now + CHANNEL_SPACING_MS;
        self.moving = Some(moving);
    }
    /// An announcement copy still waits for a sleeping child, in its queue or on the air.
    fn notices_waiting(&self) -> bool {
        self.indirect.values().flatten().any(|p| p.notice)
            || self.polled.values().any(|(_, p)| p.notice)
    }
    /// Every announcement went out: the coordinator moves, durably first.
    fn complete_channel_change(&mut self) {
        let (Some(change), Some(moving)) = (self.state.channel_change.take(), self.moving.take())
        else {
            return;
        };
        self.state.network.channel = change.channel;
        self.state.network.update_id = change.update_id;
        self.persist();
        // Repetitions of broadcasts sent on the old channel stay there.
        self.forget_repeats();
        self.emit(Output::Channel(change.channel));
        if let Some(handle) = moving.handle {
            self.emit(Output::Confirm {
                handle,
                outcome: Outcome::Delivered,
            });
        }
    }
    fn data(&mut self, data: DataRequest) {
        if data.payload.len() > MAX_TRANSFER {
            self.emit(Output::Confirm {
                handle: data.handle,
                outcome: Outcome::Rejected("payload exceeds the APS transfer limit"),
            });
            return;
        }
        // The coordinator's own neighbor and routing tables are answered here rather than
        // sent on the air.
        if data.destination == Destination::Device(0)
            && data.profile == 0
            && matches!(data.cluster, 0x0031 | 0x0032)
        {
            let (Some(&sequence), Some(&start)) = (data.payload.first(), data.payload.get(1))
            else {
                self.emit(Output::Confirm {
                    handle: data.handle,
                    outcome: Outcome::Rejected("malformed neighbor table request"),
                });
                return;
            };
            let payload = if data.cluster == 0x0031 {
                self.neighbor_table(sequence, start)
            } else {
                self.routing_table(sequence, start)
            };
            self.emit(Output::Indication(Indication {
                source: 0,
                source_ieee: Some(self.state.network.ieee),
                group: None,
                broadcast: false,
                profile: 0,
                cluster: data.cluster | 0x8000,
                source_endpoint: 0,
                destination_endpoint: 0,
                payload,
                lqi: u8::MAX,
                secured: false,
            }));
            self.emit(Output::Confirm {
                handle: data.handle,
                outcome: Outcome::Delivered,
            });
            return;
        }
        let (delivery, destination, group) = match data.destination {
            Destination::Device(short) => (aps::DELIVERY_UNICAST, short, None),
            Destination::Broadcast(address) => (aps::DELIVERY_BROADCAST, address, None),
            Destination::Group(group) => (aps::DELIVERY_GROUP, nwk::BROADCAST_RX_ON, Some(group)),
        };
        let ack = data.ack && delivery == aps::DELIVERY_UNICAST;
        let refused = if data.alias.is_some() && (delivery == aps::DELIVERY_UNICAST || data.secured)
        {
            Some("an alias is used only for broadcast and group frames without APS security")
        } else if data.radius == Some(0) {
            Some("the radius must be 1 to 255")
        } else {
            None
        };
        if let Some(reason) = refused {
            self.emit(Output::Confirm {
                handle: data.handle,
                outcome: Outcome::Rejected(reason),
            });
            return;
        }
        // What one frame carries after the headers and security on its way; a longer payload
        // is fragmented when acknowledged, refused otherwise (Zigbee PRO 2.2.8.4.5).
        let room = if delivery == aps::DELIVERY_UNICAST {
            self.nsdu_room(destination)
        } else {
            MAX_PSDU - MAC_DATA_HEADER - NWK_HEADER - NWK_SECURITY
        }
        .saturating_sub(if group.is_some() {
            APS_GROUP_HEADER
        } else {
            APS_DATA_HEADER
        })
        .saturating_sub(if data.secured { APS_SECURITY } else { 0 });
        if data.payload.len() > room {
            if ack {
                self.send_fragmented(data, destination, room);
            } else {
                self.emit(Output::Confirm {
                    handle: data.handle,
                    outcome: Outcome::Rejected(
                        "the payload exceeds one frame; only acknowledged unicasts are fragmented",
                    ),
                });
            }
            return;
        }
        // APS security uses the device's link key (or the trust center link key it joined
        // with); only a unicast to a known device can be secured.
        let security = if data.secured {
            let key = (delivery == aps::DELIVERY_UNICAST)
                .then(|| self.device_by_short(destination))
                .flatten()
                .map(|d| d.link_key.unwrap_or(self.state.network.tc_link_key));
            let Some(key) = key else {
                self.emit(Output::Confirm {
                    handle: data.handle,
                    outcome: Outcome::Rejected("APS security needs a known unicast destination"),
                });
                return;
            };
            let Some(counter) = self.next_counter() else {
                self.emit(Output::Confirm {
                    handle: data.handle,
                    outcome: Outcome::Rejected("security counter reservation pending"),
                });
                return;
            };
            Some((key, counter))
        } else {
            None
        };
        // A frame sent with an alias carries the alias sequence number as its APS counter, so
        // copies other proxies send for the same sender are duplicates everywhere.
        let counter = match data.alias {
            Some(alias) => alias.sequence,
            None => self.next_aps(),
        };
        let frame = aps::Frame {
            kind: aps::Kind::Data,
            delivery,
            ack_request: ack,
            destination_endpoint: group.is_none().then_some(data.destination_endpoint),
            group,
            cluster: data.cluster,
            profile: data.profile,
            source_endpoint: data.source_endpoint,
            counter,
            payload: data.payload,
        };
        let frame = match security {
            Some((key, security_counter)) => frame.encode_secured(
                &key,
                security::KEY_ID_DATA,
                security_counter,
                self.state.network.ieee,
            ),
            None => frame.encode(),
        };
        let mut header = self.nwk_header(destination, false, true, data.radius.unwrap_or(RADIUS));
        if let Some(alias) = data.alias {
            header.source = alias.source;
            header.sequence = alias.sequence;
            header.source_ieee = None;
            self.broadcast_alias(header, &frame, Purpose::Confirm(data.handle));
            return;
        }
        if delivery != aps::DELIVERY_UNICAST {
            if let Some(nwk) = self.broadcast(header, &frame, Purpose::Confirm(data.handle))
                && destination == nwk::BROADCAST_ALL
            {
                self.copy_to_sleepers(&nwk, false);
            }
            return;
        }
        if !ack {
            self.unicast(header, &frame, Purpose::Confirm(data.handle));
            return;
        }
        self.awaiting.push(AwaitAck {
            handle: data.handle,
            destination,
            counter,
            cluster: data.cluster,
            profile: data.profile,
            endpoint: data.destination_endpoint,
            frame: frame.clone(),
            retries: 0,
            deadline: self.now + self.ack_wait(destination),
            transmitted: false,
        });
        match self.unicast(header, &frame, Purpose::AwaitAck) {
            Sent::Now => {}
            // The acknowledgement wait starts once a route is found and the frame leaves.
            Sent::Waiting => {
                if let Some(ack) = self.awaiting.last_mut() {
                    ack.deadline += routing::DISCOVERY_WAIT_MS;
                }
            }
            Sent::Refused(reason) => {
                if let Some(index) = self.awaiting.iter().position(|a| a.handle == data.handle) {
                    self.awaiting.remove(index);
                }
                self.emit(Output::Confirm {
                    handle: data.handle,
                    outcome: Outcome::Rejected(reason),
                });
            }
        }
    }

    fn transmitted(&mut self, token: u32, acknowledged: bool) {
        if let Some(destination) = self.relayed.remove(&token)
            && !acknowledged
        {
            self.route_failed(destination);
        }
        if let Some((ieee, pending)) = self.polled.remove(&token)
            && !acknowledged
            && pending.expires > self.now
        {
            // The child slept before the frame arrived: keep it for the next poll.
            self.in_flight.remove(&token);
            let address = pending.address;
            let queue = self.indirect.entry(ieee).or_default();
            let first = queue.is_empty();
            queue.push_front(pending);
            if first {
                self.match_source(ieee, address);
            }
            return;
        }
        match self.in_flight.remove(&token) {
            Some(Purpose::Confirm(handle)) => self.emit(Output::Confirm {
                handle,
                outcome: if acknowledged {
                    Outcome::Delivered
                } else {
                    Outcome::Uncertain
                },
            }),
            Some(Purpose::AwaitAck) | Some(Purpose::Plain) | None => {}
        }
    }

    fn maintain(&mut self) {
        let now = self.now;
        if self.permit_until.is_some_and(|until| now >= until) {
            self.permit_until = None;
            self.emit(Output::PermitJoin { until_ms: None });
            self.closed();
        }
        if self.admit_until.is_some_and(|until| now >= until) {
            self.admit_until = None;
            self.closed();
        }
        // APS acknowledgement timeouts: retransmit the identical frame, then report.
        let mut index = 0;
        while index < self.awaiting.len() {
            if self.awaiting[index].deadline > now {
                index += 1;
                continue;
            }
            if self.awaiting[index].retries < APS_RETRIES {
                let wait = self.ack_wait(self.awaiting[index].destination);
                let ack = &mut self.awaiting[index];
                ack.retries += 1;
                ack.deadline = now + wait;
                let (destination, frame) = (ack.destination, ack.frame.clone());
                let header = self.nwk_header(destination, false, true, RADIUS);
                self.unicast(header, &frame, Purpose::AwaitAck);
                index += 1;
            } else {
                let ack = self.awaiting.remove(index);
                self.emit(Output::Confirm {
                    handle: ack.handle,
                    outcome: Outcome::Uncertain,
                });
            }
        }
        // Expired indirect frames are discarded with an uncertain outcome.
        let mut emptied = vec![];
        let mut confirms = vec![];
        for (ieee, queue) in &mut self.indirect {
            while queue.front().is_some_and(|p| p.expires <= now) {
                let pending = queue.pop_front().unwrap();
                if let Some(handle) = pending.handle {
                    confirms.push(handle);
                }
            }
            if queue.is_empty() {
                emptied.push(*ieee);
            }
        }
        for handle in confirms {
            self.emit(Output::Confirm {
                handle,
                outcome: Outcome::Uncertain,
            });
        }
        for ieee in emptied {
            self.indirect.remove(&ieee);
            self.release_source_match(ieee);
        }
        while self.duplicates.front().is_some_and(|d| d.2 <= now) {
            self.duplicates.pop_front();
        }
        // An unverified negotiated key is discarded; the previous key stays (4.4.9).
        self.negotiations.retain(|_, n| n.deadline > now);
        if now >= self.next_link_status || (self.persisted && !self.greeted) {
            self.next_link_status = now + LINK_STATUS_MS;
            self.link_status();
        }
        if self.persisted && self.state.devices.iter().any(Device::router) {
            let gap = self
                .last_many_to_one
                .is_none_or(|t| now >= t + MANY_TO_ONE_GAP_MS);
            if now >= self.next_many_to_one || (self.many_to_one_soon && gap) {
                self.many_to_one();
            }
        }
        if let Some(moving) = self.moving
            && self.persisted
            && now >= moving.next
        {
            if moving.sent < CHANNEL_BROADCASTS {
                self.announce_channel();
            } else if !self.notices_waiting() {
                self.complete_channel_change();
            }
        }
        if self.persisted {
            self.advance_pan_change();
            self.advance_rotation();
            self.age_children();
            self.advance_discoveries();
            self.advance_broadcasts();
            self.advance_transfers();
        }
        self.expire_reassemblies();
        self.end_key_grace();
        if self.freshness_due.is_some_and(|due| now >= due) {
            self.persist();
        }
    }
    /// Ask every router for a route to the coordinator (a concentrator with a route record
    /// table): routers then send route records, from which the coordinator source-routes.
    fn many_to_one(&mut self) {
        self.last_many_to_one = Some(self.now);
        self.next_many_to_one = self.now + MANY_TO_ONE_MS;
        self.many_to_one_soon = false;
        self.route_request_id = self.route_request_id.wrapping_add(1);
        let request = nwk::RouteRequest {
            options: nwk::ROUTE_REQUEST_MANY_TO_ONE,
            id: self.route_request_id,
            destination: nwk::BROADCAST_ROUTERS,
            path_cost: 0,
            destination_ieee: None,
        };
        let mut header = self.nwk_header(nwk::BROADCAST_ROUTERS, true, true, CONCENTRATOR_RADIUS);
        header.discover_route = 0;
        self.broadcast(header, &request.encode(), Purpose::Plain);
    }
    /// How long an APS acknowledgement may take: a sleeping device first has to poll.
    fn ack_wait(&self, destination: u16) -> u64 {
        if self
            .device_by_short(destination)
            .is_some_and(|d| !d.rx_on())
        {
            APS_ACK_WAIT_MS + INDIRECT_EXPIRY_MS
        } else {
            APS_ACK_WAIT_MS
        }
    }
    /// The route to `destination` failed: forget it and rebuild routes soon.
    fn route_failed(&mut self, destination: u16) {
        self.source_routes.remove(&destination);
        self.routes.remove(&destination);
        self.many_to_one_soon = true;
    }
    /// The coordinator reaches `destination` without a relay: an end device whose parent it
    /// is, or a device it heard directly within the router age limit.
    fn direct(&self, destination: u16) -> bool {
        self.device_by_short(destination)
            .is_some_and(|d| d.child && !d.router())
            || self
                .neighbors
                .get(&destination)
                .is_some_and(|h| self.now.saturating_sub(h.at) < NEIGHBOR_AGE_MS)
    }
    /// Mark frames pending for a child polling with `address` (its extended one if none).
    fn match_source(&mut self, ieee: u64, address: Option<u16>) {
        self.matched.insert(ieee, address);
        self.emit(Output::SourceMatch(match address {
            Some(s) => SourceMatch::AddShort(s),
            None => SourceMatch::AddExtended(ieee),
        }));
    }
    /// Remove exactly the source-match entry the child's queue added.
    fn release_source_match(&mut self, ieee: u64) {
        match self.matched.remove(&ieee) {
            Some(Some(s)) => self.emit(Output::SourceMatch(SourceMatch::RemoveShort(s))),
            Some(None) => self.emit(Output::SourceMatch(SourceMatch::RemoveExtended(ieee))),
            None => {}
        }
    }
    /// One-hop link status listing the routers heard within the router age limit, in address
    /// order, with the cost of the link from each (by its link quality) and the cost it
    /// reported for the link to it, so they keep the coordinator link and route over it.
    fn link_status(&mut self) {
        let mut links: Vec<(u16, u8, u8)> = self
            .state
            .devices
            .iter()
            .filter(|d| d.router())
            .filter_map(|d| {
                let heard = self.neighbors.get(&d.short)?;
                (self.now.saturating_sub(heard.at) < NEIGHBOR_AGE_MS).then(|| {
                    let reported = self.reported_costs.get(&d.short).copied().unwrap_or(0);
                    (d.short, nwk::link_cost(heard.lqi), reported)
                })
            })
            .collect();
        links.sort_unstable_by_key(|l| l.0);
        // An empty one once at start: neighbor routers answer it with their own at once.
        if !self.persisted || (links.is_empty() && self.greeted) {
            return;
        }
        self.greeted = true;
        // A list longer than one frame holds goes out over several frames in address order,
        // the first and the last flagged (Zigbee PRO 3.4.8.3.1).
        let mut frames: Vec<&[(u16, u8, u8)]> = links.chunks(LINK_STATUS_ENTRIES).collect();
        if frames.is_empty() {
            frames.push(&[]);
        }
        let last = frames.len() - 1;
        for (index, entries) in frames.into_iter().enumerate() {
            let mut options = entries.len() as u8;
            if index == 0 {
                options |= nwk::LINK_STATUS_FIRST_FRAME;
            }
            if index == last {
                options |= nwk::LINK_STATUS_LAST_FRAME;
            }
            let mut payload = vec![nwk::CMD_LINK_STATUS, options];
            for (short, incoming, outgoing) in entries {
                payload.extend(short.to_le_bytes());
                payload.push(incoming | outgoing << 4);
            }
            let header = self.nwk_header(nwk::BROADCAST_ROUTERS, true, true, 1);
            self.broadcast_once(header, &payload);
        }
    }

    fn received(&mut self, psdu: &[u8], lqi: u8, rssi: Option<i8>) {
        let Some(frame) = mac::Frame::decode(psdu) else {
            self.dropped += 1;
            return;
        };
        let pan = self.state.network.pan_id;
        // A GPDF goes to every receiver (0xFFFF) of any PAN or this one, without a source
        // address when a SrcID identifies the GPD.
        if frame.kind == mac::Kind::Data
            && crate::gp::is_gpdf(&frame.payload)
            && frame.destination == mac::Address::Short(mac::BROADCAST)
            && matches!(frame.destination_pan, Some(p) if p == pan || p == mac::BROADCAST)
        {
            if let Some(gpdf) = crate::gp::decode(&frame.payload, frame.sequence) {
                self.emit(Output::GreenPower {
                    frame: gpdf,
                    lqi,
                    rssi,
                });
            }
            return;
        }
        match frame.kind {
            mac::Kind::Command => self.mac_command(frame, lqi),
            mac::Kind::Data => {
                if frame.destination_pan != Some(pan)
                    || !matches!(
                        frame.destination,
                        mac::Address::Short(0) | mac::Address::Short(mac::BROADCAST)
                    )
                {
                    return;
                }
                if frame.source == mac::Address::None {
                    return;
                }
                let addressed = frame.destination == mac::Address::Short(0);
                self.nwk_received(&frame.payload, frame.source, addressed, lqi);
            }
            mac::Kind::Beacon => self.beacon_heard(&frame),
            mac::Kind::Ack => {}
        }
    }
    fn mac_command(&mut self, frame: mac::Frame, lqi: u8) {
        let Some(&command) = frame.payload.first() else {
            return;
        };
        match command {
            mac::CMD_BEACON_REQUEST => {
                let payload = mac::Beacon {
                    association_permit: self.permit_until.is_some(),
                    extended_pan_id: self.state.network.extended_pan_id,
                    update_id: self.state.network.update_id,
                    router_capacity: self.device_count() < self.limits.devices,
                    end_device_capacity: self.device_count() < self.limits.devices
                        && self.end_device_children() < self.limits.direct_children,
                }
                .payload();
                let beacon = mac::Frame {
                    kind: mac::Kind::Beacon,
                    pending: false,
                    ack_request: false,
                    sequence: self.next_mac(),
                    destination_pan: None,
                    destination: mac::Address::None,
                    source_pan: Some(self.state.network.pan_id),
                    source: mac::Address::Short(0),
                    payload,
                };
                self.transmit(beacon.encode(), Purpose::Plain);
            }
            mac::CMD_ASSOCIATION_REQUEST => {
                let (mac::Address::Extended(ieee), Some(&capability)) =
                    (frame.source, frame.payload.get(1))
                else {
                    return;
                };
                if frame.destination_pan != Some(self.state.network.pan_id) {
                    return;
                }
                self.associate(ieee, capability);
            }
            mac::CMD_DATA_REQUEST => {
                let ieee = match frame.source {
                    mac::Address::Extended(ieee) => Some(ieee),
                    mac::Address::Short(short) => {
                        self.heard(short, lqi);
                        // A child whose frames wait under the address it polls with: after an
                        // address conflict another device may hold that address already.
                        self.matched
                            .iter()
                            .find(|(_, address)| **address == Some(short))
                            .map(|(ieee, _)| *ieee)
                            .or_else(|| self.device_by_short(short).map(|d| d.ieee))
                    }
                    mac::Address::None => None,
                };
                // A poll is the keepalive of a child; an end device the coordinator no longer
                // counts as its child is told to rejoin, at its next poll.
                if let Some(ieee) = ieee
                    && self.polled_by(ieee, frame.source)
                {
                    self.serve_poll(ieee);
                }
            }
            _ => {}
        }
    }
    fn associate(&mut self, ieee: u64, capability: u8) {
        // The network key follows an association under the key the device joins with, never
        // its own, so a known device too associates only while pairing is open, or when known
        // devices may take the key under the well-known one while it is closed
        // (allow_unsecured_rejoins).
        let held = self.state.unaddressed.iter().any(|u| u.ieee == ieee);
        let known = held || self.device(ieee).is_some();
        let open = self.permit_until.is_some_and(|until| self.now < until);
        let admitted = open || (known && self.policy.unsecured_rejoins);
        // A device the network holds without its address associates as the device it is.
        if admitted && held {
            let short = self.allocate(ieee);
            self.recall(ieee, short);
        }
        let existing = self.device(ieee).map(|d| d.short);
        // Routers need no parent to hold their frames, so only end devices take one of the
        // coordinator's child places.
        let router = capability & mac::CAP_DEVICE_TYPE_FFD != 0;
        let (short, status) = if !admitted {
            (0xffff, 0x02)
        } else if let Some(short) = existing {
            (short, 0)
        } else if !self.admits_new(ieee) {
            (0xffff, 0x02)
        } else if self.device_count() >= self.limits.devices
            || (!router && self.end_device_children() >= self.limits.direct_children)
        {
            (0xffff, 0x01)
        } else {
            (self.allocate(ieee), 0)
        };
        // A device with an install code joins with the key derived from it.
        let install_key = self.install_keys.get(&ieee).copied();
        // A device associating anew restarts its frame and APS counters.
        if status == 0 {
            self.restart_counter(ieee);
            self.duplicates.retain(|d| d.0 != short);
        }
        if status == 0 && existing.is_none() {
            self.state.devices.push(Device {
                ieee,
                short,
                capability,
                link_key: install_key,
                negotiated: false,
                token: None,
                child: true,
                timeout: None,
                virtual_device: false,
            });
            self.persist();
        } else if status == 0
            && let Some(device) = self.state.devices.iter_mut().find(|d| d.ieee == ieee)
        {
            // A new association starts with the default timeout until the device asks.
            let changed = !device.child || install_key.is_some() || device.timeout.is_some();
            device.child = true;
            device.timeout = None;
            if install_key.is_some() {
                device.link_key = install_key;
                device.negotiated = false;
                device.token = None;
            }
            if changed {
                self.persist();
            }
        }
        // A known device with its own key that associates anew may still hold that key or
        // only the one it joined with; its next APS-secured frame tells (`aps_received`).
        if status == 0
            && existing.is_some()
            && install_key.is_none()
            && self.device(ieee).is_some_and(|d| d.link_key.is_some())
        {
            let now = self.now;
            self.associated_with.retain(|_, (_, until)| *until > now);
            self.associated_with.insert(
                ieee,
                (self.state.network.tc_link_key, now + ASSOCIATED_KEY_MS),
            );
        }
        if status == 0 {
            // A direct child needs no router.
            self.routes.remove(&short);
            self.keep_alive(ieee);
        }
        // A device the network holds that associates again lost its network state: it gets
        // its address back, and the network key follows as for a new device. A request
        // repeated while an earlier admission waits for the device's poll is the same join.
        let repeated = self
            .indirect
            .get(&ieee)
            .is_some_and(|queue| queue.iter().any(|pending| pending.key.is_some()));
        if status == 0 && existing.is_some() && !repeated {
            self.emit(Output::Rejoined {
                ieee,
                short,
                secured: false,
                anew: true,
            });
        }
        let mut payload = vec![mac::CMD_ASSOCIATION_RESPONSE];
        payload.extend(short.to_le_bytes());
        payload.push(status);
        let response = mac::Frame {
            kind: mac::Kind::Command,
            pending: false,
            ack_request: true,
            sequence: self.next_mac(),
            destination_pan: Some(self.state.network.pan_id),
            destination: mac::Address::Extended(ieee),
            source_pan: None,
            source: mac::Address::Extended(self.state.network.ieee),
            payload,
        };
        // Association responses are always indirect; the device polls for them. The network
        // key follows under the key the device joins with.
        let link = install_key.unwrap_or(self.state.network.tc_link_key);
        // A device that repeats its request before it polls takes one answer: an earlier
        // admission still queued would reach it after it has associated, ahead of the network
        // key, and it ignores such a frame, so the key would never arrive.
        if let Some(queue) = self.indirect.get_mut(&ieee) {
            queue.retain(|pending| pending.key.is_none());
        }
        self.queue_indirect(
            ieee,
            None,
            response.encode(),
            None,
            (status == 0).then_some((ieee, link)),
        );
    }
    fn allocate(&self, ieee: u64) -> u16 {
        // Stochastic address assignment, deterministic per device and collision-checked.
        let mut candidate = ((ieee ^ (ieee >> 16) ^ (ieee >> 32) ^ (ieee >> 48)) & 0xffff) as u16;
        loop {
            candidate = candidate.wrapping_mul(0x9e37).wrapping_add(0x79b9);
            if (1..0xfff8).contains(&candidate) && self.device_by_short(candidate).is_none() {
                return candidate;
            }
        }
    }
    fn serve_poll(&mut self, ieee: u64) {
        let Some(queue) = self.indirect.get_mut(&ieee) else {
            return;
        };
        let Some(mut pending) = queue.pop_front() else {
            return;
        };
        let key = pending.key.take();
        // An association response is followed by the network key, so it says more is pending
        // too: a joining device that waits for its next poll period may give up first.
        let more = !queue.is_empty() || key.is_some();
        let retry = pending.clone();
        if more {
            // Frame pending: the child keeps its receiver on for the next frame.
            pending.psdu[0] |= 0x10;
        }
        let purpose = pending.handle.map_or(Purpose::Plain, Purpose::Confirm);
        self.transmit(pending.psdu, purpose);
        self.polled.insert(self.token, (ieee, retry));
        if !more {
            self.indirect.remove(&ieee);
            self.release_source_match(ieee);
        }
        if let Some((ieee, link)) = key {
            self.transport_key(ieee, &link);
            // No key could be queued: nothing waits for the child any more.
            if self.indirect.get(&ieee).is_some_and(VecDeque::is_empty) {
                self.indirect.remove(&ieee);
                self.release_source_match(ieee);
            }
        }
    }
    /// Send the network key, secured with the key-transport key of the link key a newly
    /// associated device holds: the one derived from its install code while that is listed,
    /// otherwise the Trust Center link key.
    fn transport_key(&mut self, ieee: u64, link: &Key) {
        let Some(device) = self.device(ieee).cloned() else {
            return;
        };
        let network = self.state.network.clone();
        let Some(command) =
            self.key_command(&device, link, &network.network_key, network.key_sequence)
        else {
            return;
        };
        // During joining the NWK layer is unsecured; the APS layer protects the key.
        let mut header = self.nwk_header(device.short, false, false, 1);
        header.destination_ieee = Some(ieee);
        self.unicast(header, &command, Purpose::Plain);
    }

    /// A NWK frame from the MAC sender `from`; `addressed` when the MAC frame was sent to the
    /// coordinator rather than broadcast.
    fn nwk_received(&mut self, data: &[u8], from: mac::Address, addressed: bool, lqi: u8) {
        // A device rejoining names itself by its extended address.
        let neighbor = match from {
            mac::Address::Short(short) => short,
            mac::Address::Extended(ieee) => self.device(ieee).map_or(0xfffe, |d| d.short),
            mac::Address::None => return,
        };
        let (decoded, generation) = match self.open_nwk(data) {
            Ok(opened) => opened,
            Err(_) => {
                self.dropped += 1;
                return;
            }
        };
        let header = decoded.header;
        let Some(auxiliary) = decoded.auxiliary else {
            // Only a Trust Center rejoin request may arrive without NWK security.
            if header.source != 0 {
                self.unsecured(&header, &decoded.payload, from);
            }
            return;
        };
        // Replay protection on the NWK frame counter of each sender, under each network key.
        // A joined device's counter is durable state, written within FRESHNESS_MS of advancing.
        if !self.fresh(auxiliary.source, auxiliary.counter, generation) {
            self.dropped += 1;
            return;
        }
        // A device held without its address takes the one it is heard from: the hop that
        // secured the frame sent it from its own address, and the originator of a relayed
        // frame named by its extended address in the NWK header uses the frame's source.
        if !self.state.unaddressed.is_empty() {
            if let mac::Address::Short(short) = from {
                self.recall(auxiliary.source, short);
            }
            if let Some(ieee) = header.source_ieee {
                self.recall(ieee, header.source);
            }
        }
        self.heard(neighbor, lqi);
        self.report_reachable(auxiliary.source, neighbor, lqi);
        self.key_heard(auxiliary.source, generation);
        let from_short = match from {
            mac::Address::Short(short) => Some(short),
            _ => None,
        };
        let broadcast = header.destination >= 0xfff8;
        if header.source == 0 {
            // Another device using the coordinator's address is in conflict with it; routers
            // repeating the coordinator's own broadcasts acknowledge them.
            if header
                .source_ieee
                .is_some_and(|ieee| ieee != self.state.network.ieee)
            {
                self.address_conflict(0);
            } else if broadcast {
                self.known_broadcast(0, header.sequence, from_short);
            }
            return;
        }
        // Route requests follow their own rule; every other broadcast is handled once, and a
        // neighbor repeating one the coordinator relayed acknowledges it.
        let route_request =
            header.command && decoded.payload.first() == Some(&nwk::CMD_ROUTE_REQUEST);
        if broadcast
            && !route_request
            && self.known_broadcast(header.source, header.sequence, from_short)
        {
            return;
        }
        // Each hop secures the frame with its own identity, so a frame a router relays names
        // its originator only in the NWK header or by the address the originator joined with.
        let originator = if header.source == neighbor {
            self.routes.remove(&header.source);
            auxiliary.source
        } else {
            let known = self.device_by_short(header.source).map(|d| d.ieee);
            match header.source_ieee.or(known) {
                Some(ieee) => {
                    self.learn_route(header.source, neighbor);
                    ieee
                }
                None => {
                    self.dropped += 1;
                    return;
                }
            }
        };
        // Another device using a joined device's address (Zigbee PRO 3.6.1.9).
        if header.source < 0xfff8
            && self
                .device_by_short(header.source)
                .is_some_and(|holder| holder.ieee != originator)
        {
            self.address_conflict(header.source);
        }
        // An end-device child sends to its parent directly, so a unicast of one of the
        // coordinator's children reaching it through a router means the child took that router
        // as its parent (a rejoin the router did not report): its frames now go by the route,
        // no longer to its polls here, where they would wait for polls that never come.
        if header.destination == 0
            && header.source != neighbor
            && self
                .device(originator)
                .is_some_and(|d| d.child && !d.router() && d.short == header.source)
        {
            self.reparented(originator);
            self.indirect.remove(&originator);
            self.release_source_match(originator);
        }
        if broadcast
            && !route_request
            && !self.relay_broadcast(&header, &decoded.payload, from_short)
        {
            // The broadcast transaction table is full: no live entry is forgotten for it.
            self.dropped += 1;
            return;
        }
        if header.destination != 0 && !broadcast {
            // A unicast for another device that names the coordinator as its next hop; a
            // route reply goes back the way its route request came.
            if addressed {
                match nwk::RouteReply::decode(&decoded.payload).filter(|_| header.command) {
                    Some(reply) => self.pass_reply_on(&header, &reply, neighbor, lqi),
                    None => self.relay(header, &decoded.payload),
                }
            }
            return;
        }
        if header.command {
            self.nwk_command(&header, &decoded.payload, originator, from, lqi);
            return;
        }
        self.aps_received(&header, decoded.payload, originator, lqi);
    }
    /// Open a NWK frame with the network key its key sequence number names: the active key,
    /// the one being distributed, or the one it replaced.
    fn open_nwk(&self, data: &[u8]) -> Result<(nwk::Decoded, Generation), nwk::Error> {
        let network = &self.state.network;
        let mut keys = vec![(&network.network_key, network.key_sequence)];
        if let Some(update) = &self.state.key_update {
            keys.push((&update.key, update.sequence));
        }
        if let Some(previous) = &self.state.previous_key {
            keys.push((&previous.key, previous.sequence));
        }
        let decoded = nwk::decode_with(data, &keys)?;
        let sequence = decoded.auxiliary.map(|a| a.key_sequence);
        let generation = if sequence.is_none() || sequence == Some(network.key_sequence) {
            Generation::Active
        } else if sequence == self.state.key_update.as_ref().map(|u| u.sequence) {
            Generation::Next
        } else {
            Generation::Previous
        };
        Ok((decoded, generation))
    }
    /// Accept `counter` from `source` under the key `generation` only when it is newer than
    /// the last one accepted there. Senders that are not joined devices are remembered in
    /// memory, bounded by the device limit, and only under the active key.
    fn fresh(&mut self, source: u64, counter: u32, generation: Generation) -> bool {
        let joined = self.device(source).is_some();
        let now = self.now;
        let counters = match (generation, joined) {
            (Generation::Active, true) => &mut self.state.incoming,
            (Generation::Active, false) => {
                if self.strangers.len() >= self.limits.devices
                    && !self.strangers.contains_key(&source)
                {
                    return false;
                }
                &mut self.strangers
            }
            (Generation::Next, true) => match &mut self.state.key_update {
                Some(update) => &mut update.incoming,
                None => return false,
            },
            (Generation::Previous, true) => match &mut self.state.previous_key {
                Some(previous) => &mut previous.incoming,
                None => return false,
            },
            (_, false) => return false,
        };
        if counters.get(&source).is_some_and(|last| counter <= *last) {
            return false;
        }
        counters.insert(source, counter);
        if joined {
            self.freshness_due.get_or_insert(now + FRESHNESS_MS);
        }
        true
    }
    /// Accept the APS frame `counter` from `ieee` under its link key only when it is newer
    /// than the last one accepted (Zigbee PRO 4.4.1.2), after the frame authenticated. Only
    /// joined devices are remembered: other senders hold no link key of their own here.
    fn aps_fresh(&mut self, ieee: u64, counter: u32) -> bool {
        if self.device(ieee).is_none() {
            return true;
        }
        if self
            .state
            .aps_incoming
            .get(&ieee)
            .is_some_and(|last| counter <= *last)
        {
            return false;
        }
        self.state.aps_incoming.insert(ieee, counter);
        let now = self.now;
        self.freshness_due.get_or_insert(now + FRESHNESS_MS);
        true
    }
    /// Forward a unicast for another device towards it, secured hop by hop with the
    /// coordinator's own frame counter: along the source route its originator chose when it
    /// names the coordinator as the next relay, otherwise by the coordinator's own route,
    /// discovering one when the frame allows it.
    fn relay(&mut self, mut header: nwk::Header, payload: &[u8]) {
        if header.radius <= 1 {
            self.dropped += 1;
            return;
        }
        header.radius -= 1;
        header.secure = true;
        let Some(route) = header.source_route.as_mut() else {
            self.forward(header, payload);
            return;
        };
        // The relay list runs from the destination's end; `index` names the relay that
        // forwards the frame next, which must be the coordinator.
        let index = usize::from(route.index);
        if route.relays.get(index) != Some(&0) {
            self.dropped += 1;
            return;
        }
        let next = match index {
            0 => header.destination,
            _ => route.relays[index - 1],
        };
        route.index = route.index.saturating_sub(1);
        let Some(frame) = self.seal(&header, payload, None) else {
            self.dropped += 1;
            return;
        };
        let psdu = self
            .mac_frame(mac::Address::Short(next), frame, mac::Kind::Data)
            .encode();
        if psdu.len() > MAX_PSDU {
            self.dropped += 1;
            return;
        }
        self.transmit(psdu, Purpose::Plain);
    }
    /// Reach `destination` through `hop`, a joined router, within the device limit.
    fn learn_route(&mut self, destination: u16, hop: u16) {
        let full =
            self.routes.len() >= self.limits.devices && !self.routes.contains_key(&destination);
        if destination == hop || full || !self.device_by_short(hop).is_some_and(Device::router) {
            return;
        }
        self.routes.insert(destination, hop);
    }
    fn unsecured(&mut self, header: &nwk::Header, payload: &[u8], from: mac::Address) {
        let ieee = header.source_ieee.or(match from {
            mac::Address::Extended(ieee) => Some(ieee),
            _ => None,
        });
        if header.command
            && header.destination == 0
            && payload.first() == Some(&nwk::CMD_REJOIN_REQUEST)
            && let (Some(ieee), Some(&capability)) = (ieee, payload.get(1))
        {
            self.rejoin(ieee, capability, false, from, header.source);
            return;
        }
        if header.command
            && header.destination == 0
            && payload.first() == Some(&nwk::CMD_COMMISSIONING_REQUEST)
        {
            self.commissioning_request(header, payload, false);
            return;
        }
        self.dropped += 1;
    }
    /// A device rejoins the coordinator as its parent. A secured rejoin proves the device
    /// holds the network key; a Trust Center rejoin gets the key under the device's own link
    /// key, so with the well-known default key only while pairing is open. Status 0 admits,
    /// 0x01 reports no capacity, 0x02 refuses.
    fn rejoin(
        &mut self,
        ieee: u64,
        capability: u8,
        secured: bool,
        from: mac::Address,
        requested: u16,
    ) {
        // A device the network holds without its address rejoins as the device it is, at the
        // address it asks for when that is free.
        if self.state.unaddressed.iter().any(|u| u.ieee == ieee) {
            let short =
                if (1..0xfff8).contains(&requested) && self.device_by_short(requested).is_none() {
                    requested
                } else {
                    self.allocate(ieee)
                };
            self.recall(ieee, short);
        }
        let known = self.device(ieee).cloned();
        let open = self.permit_until.is_some() || self.admit_until.is_some();
        let router = capability & mac::CAP_DEVICE_TYPE_FFD != 0;
        let allowed = match &known {
            Some(device) => {
                secured || device.link_key.is_some() || open || self.policy.unsecured_rejoins
            }
            None => open && self.admits_new(ieee),
        };
        let place = router
            || known.as_ref().is_some_and(|d| d.child && !d.router())
            || self.end_device_children() < self.limits.direct_children;
        let capacity = known.is_some() || self.device_count() < self.limits.devices;
        let status = if !allowed {
            0x02
        } else if !place || !capacity {
            0x01
        } else {
            0
        };
        let short = match &known {
            Some(device) => device.short,
            None if status == 0
                && (1..0xfff8).contains(&requested)
                && self.device_by_short(requested).is_none() =>
            {
                requested
            }
            None if status == 0 => self.allocate(ieee),
            None => requested,
        };
        let mut link = self.state.network.tc_link_key;
        if status == 0 && !secured {
            self.restart_counter(ieee);
        }
        if status == 0 {
            match self.state.devices.iter_mut().find(|d| d.ieee == ieee) {
                Some(device) => {
                    device.capability = capability;
                    device.child = true;
                    // The device asks for its timeout again after the rejoin.
                    device.timeout = None;
                    link = device.link_key.unwrap_or(link);
                }
                None => {
                    self.state.devices.push(Device {
                        ieee,
                        short,
                        capability,
                        link_key: None,
                        negotiated: false,
                        token: None,
                        child: true,
                        timeout: None,
                        virtual_device: false,
                    });
                    // A secured rejoin keeps the counter heard before the device was joined.
                    if let Some(counter) = self.strangers.remove(&ieee) {
                        self.state.incoming.insert(ieee, counter);
                    }
                }
            }
            self.routes.remove(&short);
            self.source_routes.remove(&short);
            self.persist();
            self.keep_alive(ieee);
            if known.is_some() {
                self.emit(Output::Rejoined {
                    ieee,
                    short,
                    secured,
                    anew: false,
                });
            }
        }
        // The response travels like the request: NWK-secured only after a secured rejoin.
        let mut header = self.nwk_header(short, true, secured, 1);
        header.discover_route = 0;
        header.destination_ieee = Some(ieee);
        let mut payload = vec![nwk::CMD_REJOIN_RESPONSE];
        payload.extend(short.to_le_bytes());
        payload.push(status);
        let Some(frame) = self.nwk_frame_as_built(header, &payload) else {
            return;
        };
        let destination = match from {
            mac::Address::Short(old) => mac::Address::Short(old),
            _ => mac::Address::Extended(ieee),
        };
        let mac = self.mac_frame(destination, frame, mac::Kind::Data);
        let key = (status == 0 && !secured).then_some((ieee, link));
        if capability & mac::CAP_RX_ON_WHEN_IDLE != 0 {
            self.transmit(mac.encode(), Purpose::Plain);
            if let Some((ieee, link)) = key {
                self.transport_key(ieee, &link);
            }
        } else {
            let short = match destination {
                mac::Address::Short(old) => Some(old),
                _ => None,
            };
            self.queue_indirect(ieee, short, mac.encode(), None, key);
        }
    }
    fn nwk_command(
        &mut self,
        header: &nwk::Header,
        payload: &[u8],
        ieee: u64,
        from: mac::Address,
        lqi: u8,
    ) {
        let neighbor = match from {
            mac::Address::Short(short) => short,
            _ => 0xfffe,
        };
        match payload.first() {
            Some(&nwk::CMD_REJOIN_REQUEST) if header.destination == 0 => {
                if let Some(&capability) = payload.get(1) {
                    self.rejoin(ieee, capability, true, from, header.source);
                }
            }
            // A secured Network Commissioning Request rejoins a device that holds the network
            // key; the IEEE address in its NWK header must be the one that secured it.
            Some(&nwk::CMD_COMMISSIONING_REQUEST)
                if header.destination == 0 && header.source_ieee == Some(ieee) =>
            {
                self.commissioning_request(header, payload, true);
            }
            Some(&nwk::CMD_ROUTE_RECORD) => {
                if let Some(relays) = nwk::route_record(payload) {
                    self.record_route(header.source, relays);
                }
            }
            Some(&nwk::CMD_ROUTE_REQUEST) => {
                if let Some(request) = nwk::RouteRequest::decode(payload) {
                    self.route_request(header, &request, neighbor, lqi);
                }
            }
            Some(&nwk::CMD_ROUTE_REPLY) if header.destination == 0 => {
                if let Some(reply) = nwk::RouteReply::decode(payload)
                    && reply.originator == 0
                {
                    self.route_replied(&reply, neighbor);
                }
            }
            Some(&nwk::CMD_NETWORK_STATUS) => {
                if let (Some(&code), Some(destination)) = (
                    payload.get(1),
                    payload.get(2..4).map(|d| u16::from_le_bytes([d[0], d[1]])),
                ) {
                    match code {
                        nwk::STATUS_NO_ROUTE
                        | nwk::STATUS_NON_TREE_LINK_FAILURE
                        | nwk::STATUS_SOURCE_ROUTE_FAILURE
                        | nwk::STATUS_MANY_TO_ONE_ROUTE_FAILURE => self.route_failed(destination),
                        nwk::STATUS_ADDRESS_CONFLICT => self.conflict_reported(destination),
                        _ => {}
                    }
                }
            }
            Some(&nwk::CMD_NETWORK_REPORT) if header.destination == 0 => {
                if let Some((extended_pan_id, pans)) = nwk::pan_conflict_report(payload) {
                    self.pan_conflict_reported(extended_pan_id, &pans);
                }
            }
            Some(&nwk::CMD_LINK_STATUS) => {
                // A neighbor router lists the cost of its link from the coordinator.
                if header.source == neighbor
                    && self.device_by_short(neighbor).is_some()
                    && let Some(links) = nwk::link_status(payload)
                    && let Some(link) = links.iter().find(|l| l.neighbor == 0)
                {
                    self.reported_costs.insert(neighbor, link.incoming_cost);
                }
            }
            Some(&nwk::CMD_LEAVE) => {
                // The sender leaves only when it says so (3.4.4.3.1): a device leaving to
                // rejoin keeps its place and rejoins under the same identity, and a leave
                // request asks its recipient to leave, which the coordinator does not. A
                // command without its options byte is not a leave.
                let leaving = payload
                    .get(1)
                    .is_some_and(|o| o & (nwk::LEAVE_REJOIN | nwk::LEAVE_REQUEST) == 0);
                if leaving && (header.destination == 0 || header.destination >= 0xfff8) {
                    self.forget(ieee);
                }
            }
            Some(&nwk::CMD_END_DEVICE_TIMEOUT_REQUEST) => {
                self.timeout_request(header, payload, ieee, neighbor);
            }
            _ => {}
        }
    }
    /// A route record lists the relays from its originator to the coordinator; none means
    /// the originator is a neighbor.
    fn record_route(&mut self, originator: u16, relays: Vec<u16>) {
        if self.device_by_short(originator).is_none() {
            return;
        }
        if relays.is_empty() {
            self.source_routes.remove(&originator);
            return;
        }
        let valid = relays
            .iter()
            .all(|r| (1..0xfff8).contains(r) && *r != originator);
        let full = self.source_routes.len() >= self.limits.devices
            && !self.source_routes.contains_key(&originator);
        if valid && !full {
            self.source_routes.insert(originator, relays);
        }
    }
    /// One page of the coordinator's routing table as a Mgmt_Rtg_rsp payload: recorded
    /// source routes by their first relay, then devices reached through a router.
    fn routing_table(&self, sequence: u8, start: u8) -> Vec<u8> {
        let mut entries: BTreeMap<u16, u16> = self
            .routes
            .iter()
            .map(|(destination, hop)| (*destination, *hop))
            .collect();
        for (destination, relays) in &self.source_routes {
            if let Some(hop) = relays.last() {
                entries.insert(*destination, *hop);
            }
        }
        let total = entries.len().min(usize::from(u8::MAX));
        let page: Vec<_> = entries
            .iter()
            .take(total)
            .skip(usize::from(start))
            .take(ROUTES_PER_PAGE)
            .collect();
        let mut body = vec![sequence, 0, total as u8, start, page.len() as u8];
        for (destination, hop) in page {
            body.extend(destination.to_le_bytes());
            // Active route.
            body.push(0);
            body.extend(hop.to_le_bytes());
        }
        body
    }
    fn forget(&mut self, ieee: u64) {
        if let Some(index) = self.state.unaddressed.iter().position(|u| u.ieee == ieee) {
            self.state.unaddressed.remove(index);
            self.persist();
            self.emit(Output::Left {
                ieee,
                short: 0xfffe,
            });
            return;
        }
        if let Some(index) = self.state.devices.iter().position(|d| d.ieee == ieee) {
            let device = self.state.devices.remove(index);
            self.indirect.remove(&ieee);
            self.release_source_match(ieee);
            self.restart_counter(ieee);
            self.child_deadlines.remove(&ieee);
            self.switched.remove(&ieee);
            self.reminded.remove(&ieee);
            self.associated_with.remove(&ieee);
            self.routes.remove(&device.short);
            self.neighbors.remove(&device.short);
            self.reachable.remove(&ieee);
            self.source_routes.remove(&device.short);
            self.reported_costs.remove(&device.short);
            self.persist();
            self.emit(Output::Left {
                ieee,
                short: device.short,
            });
        }
    }

    /// An APS frame from `originator`, the device whose NWK frame carried it.
    fn aps_received(&mut self, header: &nwk::Header, payload: Vec<u8>, originator: u64, lqi: u8) {
        let Some(parsed) = aps::parse(&payload) else {
            self.dropped += 1;
            return;
        };
        let source = header.source;
        let source_ieee = Some(originator);
        let extended = parsed.extended;
        let (frame, link_secured) = if let Some(security) = &parsed.security {
            // The key is the originator's, so a frame whose auxiliary header names another
            // sender for the nonce is refused.
            let (id, named) = (security.key_id, security.source);
            if named.is_some_and(|named| named != originator) {
                self.dropped += 1;
                return;
            }
            let derived = |key: Key| match id {
                security::KEY_ID_DATA => Some(key),
                security::KEY_ID_TRANSPORT => Some(security::key_transport_key(&key)),
                security::KEY_ID_LOAD => Some(security::key_load_key(&key)),
                _ => None,
            };
            let own = self
                .device(originator)
                .and_then(|d| d.link_key)
                .unwrap_or(self.state.network.tc_link_key);
            let Some(key) = derived(own) else {
                self.dropped += 1;
                return;
            };
            let opened = match parsed.open(&key, originator) {
                Some(opened) => {
                    self.associated_with.remove(&originator);
                    Some(opened)
                }
                // A device that associated anew after a factory reset holds only the key it
                // joined with: from now on that is its key, and its own is gone.
                None => match self
                    .associated_with
                    .get(&originator)
                    .filter(|(_, until)| self.now < *until)
                    .map(|(key, _)| *key)
                {
                    Some(joined) => {
                        let opened = derived(joined).and_then(|key| {
                            aps::parse(&payload).and_then(|again| again.open(&key, originator))
                        });
                        if opened.is_some() {
                            self.associated_with.remove(&originator);
                            self.forget_link_key(originator);
                        }
                        opened
                    }
                    None => None,
                },
            };
            let Some((frame, secured)) = opened else {
                self.dropped += 1;
                return;
            };
            if !self.aps_fresh(originator, secured.counter) {
                self.dropped += 1;
                return;
            }
            (frame, true)
        } else {
            (parsed.frame, false)
        };
        match frame.kind {
            aps::Kind::Ack if extended.is_some() => {
                if let Some(extended) = extended {
                    self.fragment_acknowledged(source, &frame, extended);
                }
            }
            aps::Kind::Ack => {
                if let Some(index) = self.awaiting.iter().position(|a| {
                    a.destination == source
                        && a.counter == frame.counter
                        && a.cluster == frame.cluster
                        && a.profile == frame.profile
                        && a.endpoint == frame.source_endpoint
                }) {
                    let ack = self.awaiting.remove(index);
                    self.emit(Output::Confirm {
                        handle: ack.handle,
                        outcome: Outcome::Delivered,
                    });
                }
            }
            aps::Kind::Command => {
                // Verify-Key travels with NWK security only (4.4.7.1.3); every other command
                // needs APS security.
                if link_secured || frame.payload.first() == Some(&aps::CMD_VERIFY_KEY) {
                    self.aps_command(source, source_ieee, &frame.payload);
                }
            }
            aps::Kind::Data => {
                // A block of a fragmented transfer: acknowledged and kept until all arrived.
                if let Some(extended) = extended {
                    if frame.delivery == aps::DELIVERY_UNICAST && frame.ack_request {
                        self.fragment_received(
                            source,
                            source_ieee,
                            frame,
                            extended,
                            link_secured,
                            lqi,
                        );
                    } else {
                        self.dropped += 1;
                    }
                    return;
                }
                let duplicate = self.duplicate(source, frame.counter);
                // A full table refuses new frames unacknowledged, so the sender retries,
                // rather than forget a live entry and accept a repeat as new.
                if !duplicate && self.duplicates.len() >= DUPLICATE_ENTRIES {
                    self.dropped += 1;
                    return;
                }
                if frame.ack_request && frame.delivery == aps::DELIVERY_UNICAST {
                    self.aps_ack(source, &frame, None);
                }
                if duplicate {
                    return;
                }
                self.duplicates
                    .push_back((source, frame.counter, self.now + DUPLICATE_MS));
                self.deliver(
                    header.destination >= 0xfff8,
                    source,
                    source_ieee,
                    frame,
                    link_secured,
                    lqi,
                );
            }
        }
    }
    /// The APS frame `counter` from `source` was delivered recently.
    fn duplicate(&self, source: u16, counter: u8) -> bool {
        self.duplicates
            .iter()
            .any(|d| d.0 == source && d.1 == counter)
    }
    /// Hand an APS data frame to the coordinator's ZDO server and to the application.
    fn deliver(
        &mut self,
        broadcast: bool,
        source: u16,
        source_ieee: Option<u64>,
        frame: aps::Frame,
        secured: bool,
        lqi: u8,
    ) {
        if frame.profile == 0 && frame.destination_endpoint == Some(0) {
            self.zdo(source, source_ieee, &frame, secured);
        }
        self.emit(Output::Indication(Indication {
            source,
            source_ieee,
            group: frame.group,
            broadcast,
            profile: frame.profile,
            cluster: frame.cluster,
            source_endpoint: frame.source_endpoint,
            destination_endpoint: frame.destination_endpoint.unwrap_or(0xff),
            payload: frame.payload,
            lqi,
            secured,
        }));
    }
    /// Acknowledge an APS frame, or with `extended` the blocks of a fragmented transfer.
    fn aps_ack(&mut self, destination: u16, frame: &aps::Frame, extended: Option<aps::Extended>) {
        let ack = aps::Frame {
            kind: aps::Kind::Ack,
            delivery: aps::DELIVERY_UNICAST,
            ack_request: false,
            destination_endpoint: Some(frame.source_endpoint),
            group: None,
            cluster: frame.cluster,
            profile: frame.profile,
            source_endpoint: frame.destination_endpoint.unwrap_or(0),
            counter: frame.counter,
            payload: vec![],
        }
        .encode_with(extended);
        let header = self.nwk_header(destination, false, true, RADIUS);
        self.unicast(header, &ack, Purpose::Plain);
    }
    /// Trust Center link-key requests: issue a unique link key, then confirm verification.
    fn aps_command(&mut self, source: u16, source_ieee: Option<u64>, payload: &[u8]) {
        let Some(ieee) = source_ieee else {
            return;
        };
        match payload {
            [aps::CMD_REQUEST_KEY, aps::KEY_TYPE_TC_LINK, ..] => {
                let Some(index) = self.state.devices.iter().position(|d| d.ieee == ieee) else {
                    return;
                };
                let current = self.state.devices[index]
                    .link_key
                    .unwrap_or(self.state.network.tc_link_key);
                let key = self.unique_key(ieee);
                self.state.devices[index].link_key = Some(key);
                // A new link key starts the device's APS frame counter again.
                self.state.aps_incoming.remove(&ieee);
                self.persist();
                let mut body = vec![aps::CMD_TRANSPORT_KEY, aps::KEY_TYPE_TC_LINK];
                body.extend(key);
                body.extend(ieee.to_le_bytes());
                body.extend(self.state.network.ieee.to_le_bytes());
                self.send_command(
                    source,
                    body,
                    &security::key_transport_key(&current),
                    security::KEY_ID_TRANSPORT,
                );
            }
            [aps::CMD_VERIFY_KEY, aps::KEY_TYPE_TC_LINK, rest @ ..] if rest.len() == 24 => {
                let Some(device) = self.device(ieee) else {
                    return;
                };
                let current = device.link_key;
                let hash = &rest[8..];
                // A negotiated key becomes the device's key once verified; a failed verification
                // discards it and the previous key stays (4.4.9).
                let (key, status) = match self.negotiations.remove(&ieee) {
                    Some(n) if hash == security::hmac(&n.key, &[0x03]) => {
                        if let Some(device) = self.state.devices.iter_mut().find(|d| d.ieee == ieee)
                        {
                            device.link_key = Some(n.key);
                            device.negotiated = true;
                        }
                        self.state.aps_incoming.remove(&ieee);
                        self.persist();
                        (n.key, ZDO_SUCCESS)
                    }
                    Some(_) => (
                        current.unwrap_or(self.state.network.tc_link_key),
                        ZDO_SECURITY_FAIL,
                    ),
                    None => {
                        let Some(key) = current else {
                            return;
                        };
                        let status = if hash == security::hmac(&key, &[0x03]) {
                            ZDO_SUCCESS
                        } else {
                            ZDO_SECURITY_FAIL
                        };
                        (key, status)
                    }
                };
                let mut body = vec![aps::CMD_CONFIRM_KEY, status, aps::KEY_TYPE_TC_LINK];
                body.extend(ieee.to_le_bytes());
                self.send_command(source, body, &key, security::KEY_ID_DATA);
            }
            // Zigbee PRO 2023 routers append the joiner's TLVs (4.4.11.2.5).
            [aps::CMD_UPDATE_DEVICE, rest @ ..]
                if rest.len() >= 11 && self.device(ieee).is_some_and(Device::router) =>
            {
                let Some(joiner) = joiners::joiner(&rest[11..]) else {
                    self.dropped += 1;
                    return;
                };
                let device = u64::from_le_bytes(rest[..8].try_into().unwrap());
                let short = u16::from_le_bytes([rest[8], rest[9]]);
                self.update_device(source, device, short, rest[10], joiner);
            }
            _ => {}
        }
    }
    /// A router reports a device that joined, rejoined or left through it. New devices are
    /// admitted only while the Trust Center window is open, and with an install code when the
    /// policy requires one; otherwise the router is asked to remove them. A known device's
    /// Trust Center rejoin follows the same rule as a rejoin at the coordinator: with its own
    /// link key, while the window is open, or when the policy allows unsecured rejoins. A
    /// refused rejoin gets no key and keeps its record; its router times it out.
    ///
    /// A Zigbee Direct Virtual Device (named by its joiner TLVs, or recorded as one) is admitted
    /// under the same rules while virtual devices are allowed and receives its Basic
    /// Authorization Key instead of the network key; it is refused otherwise (4.6.3.2.2.4).
    fn update_device(
        &mut self,
        router: u16,
        ieee: u64,
        short: u16,
        status: u8,
        joiner: joiners::Joiner,
    ) {
        if ieee == self.state.network.ieee || !(1..0xfff8).contains(&short) {
            return;
        }
        // A device held without its address takes the one its router reports.
        if status != aps::UPDATE_LEFT {
            self.recall(ieee, short);
        }
        let known = self.device(ieee).is_some();
        let virtual_device =
            joiner.virtual_device || self.device(ieee).is_some_and(|d| d.virtual_device);
        let taken = self.device_by_short(short).is_some_and(|d| d.ieee != ieee);
        match status {
            aps::UPDATE_LEFT => self.forget(ieee),
            aps::UPDATE_SECURED_REJOIN if known => {
                self.readdress(ieee, short);
                self.reparented(ieee);
                self.learn_route(short, router);
                // The device kept an address another device uses (Zigbee PRO 3.6.1.9).
                if taken {
                    self.address_conflict(short);
                }
                self.emit(Output::Rejoined {
                    ieee,
                    short,
                    secured: true,
                    anew: false,
                });
            }
            aps::UPDATE_UNSECURED_JOIN | aps::UPDATE_TC_REJOIN => {
                let open = self.admit_until.is_some() && self.device_count() < self.limits.devices;
                let own_key = self.device(ieee).is_some_and(|d| d.link_key.is_some());
                let rejoin = known
                    && status == aps::UPDATE_TC_REJOIN
                    && (own_key || self.policy.unsecured_rejoins);
                let admitted = ((open && (known || self.admits_new(ieee))) || rejoin)
                    && (!virtual_device || self.policy.virtual_devices);
                if taken || (!admitted && !known) {
                    self.remove_device(router, ieee);
                    return;
                }
                if !admitted {
                    return;
                }
                // Without the network key the device restarts its frame counter.
                self.restart_counter(ieee);
                if known {
                    self.readdress(ieee, short);
                    self.reparented(ieee);
                } else {
                    self.state.devices.push(Device {
                        ieee,
                        short,
                        // The device announcement reports the actual capability.
                        capability: mac::CAP_ALLOCATE_ADDRESS,
                        link_key: None,
                        negotiated: false,
                        token: None,
                        child: false,
                        timeout: None,
                        virtual_device,
                    });
                }
                // Once a virtual device, never the network key.
                if let Some(device) = self.state.devices.iter_mut().find(|d| d.ieee == ieee) {
                    device.virtual_device = virtual_device;
                }
                // A fresh join uses the default Trust Center link key again, or the key
                // derived from the device's install code.
                let install_key = self.install_keys.get(&ieee).copied();
                if status == aps::UPDATE_UNSECURED_JOIN
                    && let Some(device) = self.state.devices.iter_mut().find(|d| d.ieee == ieee)
                {
                    device.link_key = install_key;
                    device.negotiated = false;
                    device.token = None;
                }
                self.persist();
                self.learn_route(short, router);
                self.tunnel_key(router, ieee);
                if known {
                    self.emit(Output::Rejoined {
                        ieee,
                        short,
                        secured: false,
                        anew: status == aps::UPDATE_UNSECURED_JOIN,
                    });
                }
            }
            _ => {}
        }
    }
    /// The device lost its own link key: it uses the default Trust Center link key again, and
    /// its APS frame counter starts again with it.
    fn forget_link_key(&mut self, ieee: u64) {
        if let Some(device) = self.state.devices.iter_mut().find(|d| d.ieee == ieee) {
            device.link_key = None;
            device.negotiated = false;
            device.token = None;
        }
        self.state.aps_incoming.remove(&ieee);
        self.persist();
    }
    fn readdress(&mut self, ieee: u64, short: u16) {
        if let Some(device) = self.state.devices.iter_mut().find(|d| d.ieee == ieee)
            && device.short != short
        {
            self.neighbors.remove(&device.short);
            self.source_routes.remove(&device.short);
            self.reported_costs.remove(&device.short);
            device.short = short;
            self.persist();
        }
    }
    /// The device now has a router as its parent and no longer takes a child place.
    fn reparented(&mut self, ieee: u64) {
        self.child_deadlines.remove(&ieee);
        if let Some(device) = self.state.devices.iter_mut().find(|d| d.ieee == ieee)
            && device.child
        {
            device.child = false;
            device.timeout = None;
            self.persist();
        }
    }
    /// End devices whose parent is the coordinator.
    fn end_device_children(&self) -> usize {
        self.state
            .devices
            .iter()
            .filter(|d| d.child && !d.router())
            .count()
    }
    /// Record a frame received directly from a joined device; from an end-device child it
    /// is also a keepalive.
    fn heard(&mut self, short: u16, lqi: u8) {
        let Some(device) = self.device_by_short(short) else {
            return;
        };
        let child = (device.child && !device.router()).then_some(device.ieee);
        self.neighbors.insert(short, Heard { lqi, at: self.now });
        if let Some(ieee) = child {
            self.keep_alive(ieee);
        }
    }
    /// A fresh frame that `ieee` secured reached the coordinator directly from `neighbor`.
    /// When that is the joined device's own address, the device is reachable: reported once
    /// per [`HEARD_REPORT_MS`]. A frame a router relays names the router, not its originator.
    fn report_reachable(&mut self, ieee: u64, neighbor: u16, lqi: u8) {
        if self.device(ieee).is_none_or(|d| d.short != neighbor) {
            return;
        }
        let now = self.now;
        if self
            .reachable
            .get(&ieee)
            .is_some_and(|at| now.saturating_sub(*at) < HEARD_REPORT_MS)
        {
            return;
        }
        self.reachable.insert(ieee, now);
        self.emit(Output::Heard { ieee, lqi });
    }
    /// One page of the coordinator's neighbor table as a Mgmt_Lqi_rsp payload: its children
    /// and the other devices heard directly within the router age limit, by short address.
    fn neighbor_table(&self, sequence: u8, start: u8) -> Vec<u8> {
        let network = &self.state.network;
        let entries: Vec<(&Device, Option<Heard>)> = self
            .state
            .devices
            .iter()
            .filter_map(|d| {
                let heard = self.neighbors.get(&d.short).copied();
                let recent = heard.is_some_and(|h| self.now.saturating_sub(h.at) < NEIGHBOR_AGE_MS);
                (d.child || recent).then_some((d.short, (d, heard)))
            })
            .collect::<BTreeMap<u16, _>>()
            .into_values()
            .collect();
        let total = entries.len().min(usize::from(u8::MAX));
        let page: Vec<_> = entries
            .iter()
            .take(total)
            .skip(usize::from(start))
            .take(NEIGHBORS_PER_PAGE)
            .collect();
        let mut body = vec![sequence, 0, total as u8, start, page.len() as u8];
        for (device, heard) in page {
            body.extend(network.extended_pan_id.to_le_bytes());
            body.extend(device.ieee.to_le_bytes());
            body.extend(device.short.to_le_bytes());
            // Device type (router or end device), receiver on when idle and relationship
            // (child, or none of the listed ones); permit joining unknown; depth 1 for a
            // child, the maximum otherwise; the last link quality, 0 before any frame.
            let kind = if device.router() { 1 } else { 2 };
            let relationship = if device.child { 1 } else { 3 };
            body.push(kind | (u8::from(device.rx_on()) << 2) | (relationship << 4));
            body.push(2);
            body.push(if device.child { 1 } else { 0x0f });
            body.push(heard.map_or(0, |h| h.lqi));
        }
        body
    }
    /// The network key for a device that joined through `router`: secured for the device
    /// with its key-transport key and carried to the router in an APS Tunnel command, which
    /// the router hands to the device without NWK security.
    fn tunnel_key(&mut self, router: u16, ieee: u64) {
        let network = self.state.network.clone();
        let Some(device) = self.device(ieee).cloned() else {
            return;
        };
        let link = device.link_key.unwrap_or(network.tc_link_key);
        let Some(inner) =
            self.key_command(&device, &link, &network.network_key, network.key_sequence)
        else {
            return;
        };
        let tunnel = aps::Frame {
            kind: aps::Kind::Command,
            delivery: aps::DELIVERY_UNICAST,
            ack_request: false,
            destination_endpoint: None,
            group: None,
            cluster: 0,
            profile: 0,
            source_endpoint: 0,
            counter: self.next_aps(),
            payload: aps::tunnel(ieee, &inner),
        }
        .encode();
        let header = self.nwk_header(router, false, true, RADIUS);
        self.unicast(header, &tunnel, Purpose::Plain);
    }
    /// Ask `router` to drop a device the Trust Center refuses (APS Remove Device).
    fn remove_device(&mut self, router: u16, ieee: u64) {
        let key = self
            .device_by_short(router)
            .and_then(|d| d.link_key)
            .unwrap_or(self.state.network.tc_link_key);
        let mut body = vec![aps::CMD_REMOVE_DEVICE];
        body.extend(ieee.to_le_bytes());
        self.send_command(router, body, &key, security::KEY_ID_DATA);
    }
    fn unique_key(&self, ieee: u64) -> Key {
        // Derived from the network key and device identity: unique per device and network,
        // reproducible only by the Trust Center.
        let mut message = b"zhs-link".to_vec();
        message.extend(ieee.to_le_bytes());
        message.extend(self.counter.to_le_bytes());
        security::hmac(&self.state.network.network_key, &message)
    }
    fn send_command(&mut self, destination: u16, body: Vec<u8>, key: &Key, key_id: u8) {
        let Some(counter) = self.next_counter() else {
            return;
        };
        let command = aps::Frame {
            kind: aps::Kind::Command,
            delivery: aps::DELIVERY_UNICAST,
            ack_request: false,
            destination_endpoint: None,
            group: None,
            cluster: 0,
            profile: 0,
            source_endpoint: 0,
            counter: self.next_aps(),
            payload: body,
        }
        .encode_secured(key, key_id, counter, self.state.network.ieee);
        let header = self.nwk_header(destination, false, true, RADIUS);
        self.unicast(header, &command, Purpose::Plain);
    }

    /// Coordinator-owned ZDO: announcements update the device table; descriptor and address
    /// requests for the coordinator are answered here, all other ZDO traffic is delivered.
    /// Coordinator ZDO server. `secured` tells whether the request arrived with APS security.
    fn zdo(&mut self, source: u16, source_ieee: Option<u64>, frame: &aps::Frame, secured: bool) {
        let payload = &frame.payload;
        let Some(&sequence) = payload.first() else {
            return;
        };
        let network = self.state.network.clone();
        // Zigbee 4.0 security services answer under the request's APS security.
        let protected = match frame.cluster {
            0x0040 if frame.delivery == aps::DELIVERY_UNICAST => {
                let (status, tlvs) = self.key_negotiation(source_ieee, &payload[1..], secured);
                let mut body = vec![sequence, status];
                body.extend(tlvs);
                Some((0x8040, body))
            }
            0x0041 if frame.delivery == aps::DELIVERY_UNICAST && secured => {
                let (status, tlvs) = self.authentication_token(source_ieee, &payload[1..]);
                let mut body = vec![sequence, status];
                body.extend(tlvs);
                Some((0x8041, body))
            }
            _ => None,
        };
        if let Some((cluster, body)) = protected {
            self.zdo_reply(source, source_ieee, cluster, body, secured);
            return;
        }
        let response = match frame.cluster {
            0x0013 if payload.len() >= 12 => {
                let short = u16::from_le_bytes([payload[1], payload[2]]);
                let ieee = u64::from_le_bytes(payload[3..11].try_into().unwrap());
                // Another device already uses the announced address, or it is the
                // coordinator's own (Zigbee PRO 3.6.1.9).
                let conflict = source_ieee == Some(ieee)
                    && (short == 0
                        || self
                            .state
                            .devices
                            .iter()
                            .any(|d| d.short == short && d.ieee != ieee));
                if conflict {
                    self.address_conflict(short);
                }
                if source_ieee == Some(ieee)
                    && let Some(device) = self.state.devices.iter_mut().find(|d| d.ieee == ieee)
                {
                    let changed = device.short != short || device.capability != payload[11];
                    device.short = short;
                    device.capability = payload[11];
                    let device = device.clone();
                    if changed {
                        self.persist();
                    }
                    // A router that joins or moves needs a many-to-one route to the coordinator.
                    if device.router() {
                        self.many_to_one_soon = true;
                    }
                    self.emit(Output::Joined(device));
                }
                None
            }
            // NWK_addr_req / IEEE_addr_req for the coordinator.
            0x0000
                if payload.len() >= 9
                    && u64::from_le_bytes(payload[1..9].try_into().unwrap()) == network.ieee =>
            {
                Some((0x8000, address_response(sequence, network.ieee)))
            }
            0x0001 if payload.len() >= 3 && u16::from_le_bytes([payload[1], payload[2]]) == 0 => {
                Some((0x8001, address_response(sequence, network.ieee)))
            }
            0x0002 if payload.len() >= 3 && u16::from_le_bytes([payload[1], payload[2]]) == 0 => {
                let mut body = vec![sequence, 0, 0, 0];
                // Coordinator, 2.4 GHz, FFD/mains/rx-on/allocate, an 82-byte NSDU, transfers
                // up to MAX_TRANSFER bytes through APS fragmentation in and out, primary Trust
                // Center with stack compliance revision 22: this stack does not implement every
                // Zigbee PRO 2023 procedure.
                let transfer = (MAX_TRANSFER as u16).to_le_bytes();
                body.extend([0x00, 0x40, 0x8f, 0x00, 0x00, 0x52]);
                body.extend(transfer);
                body.extend([0x01, 0x2c]);
                body.extend(transfer);
                body.push(0x00);
                // Zigbee 4.0 TLVs: the coordinator's fragmentation parameters (APS fragmentation
                // supported, its largest incoming transfer) and, to a device that lists its key
                // negotiation methods, the one it should use (2.4.4.2.3).
                dlk::encode(
                    dlk::TLV_FRAGMENTATION,
                    &[0, 0, 1, transfer[0], transfer[1]],
                    &mut body,
                );
                if let (Some(ieee), Some(tlvs)) = (source_ieee, dlk::parse(&payload[3..]))
                    && let Some(methods) = dlk::find(&tlvs, dlk::TLV_SUPPORTED_KEY_NEGOTIATION)
                {
                    let offer = self.offer(ieee, methods[0], methods[1]);
                    let (protocol, secret) =
                        offer.map_or((0, dlk::SECRET_WELL_KNOWN), |(m, s)| (m as u8, s));
                    let mut value = vec![protocol, secret];
                    value.extend(network.ieee.to_le_bytes());
                    dlk::encode(0, &value, &mut body);
                }
                Some((0x8002, body))
            }
            0x0004 if payload.len() >= 4 && u16::from_le_bytes([payload[1], payload[2]]) == 0 => {
                if payload[3] == GREEN_POWER_ENDPOINT && self.policy.green_power {
                    // Endpoint 242, Green Power profile, GP Combo Basic (A.3.2.7, Table 4),
                    // version 0: the Green Power cluster's server (sink) and client (proxy).
                    let descriptor = vec![
                        GREEN_POWER_ENDPOINT,
                        0xe0,
                        0xa1,
                        0x66,
                        0x00,
                        0x00,
                        1,
                        0x21,
                        0x00,
                        1,
                        0x21,
                        0x00,
                    ];
                    let mut body = vec![sequence, 0, 0, 0, descriptor.len() as u8];
                    body.extend(descriptor);
                    Some((0x8004, body))
                } else if payload[3] == 1 {
                    // Endpoint 1, Home Automation, configuration tool, version 0.
                    let mut descriptor = vec![1, 0x04, 0x01, 0x05, 0x00, 0x00];
                    for list in [&COORDINATOR_INPUTS[..], &COORDINATOR_OUTPUTS[..]] {
                        descriptor.push(list.len() as u8);
                        for cluster in list {
                            descriptor.extend(cluster.to_le_bytes());
                        }
                    }
                    let mut body = vec![sequence, 0, 0, 0, descriptor.len() as u8];
                    body.extend(descriptor);
                    Some((0x8004, body))
                } else {
                    Some((0x8004, vec![sequence, 0x83, 0, 0, 0]))
                }
            }
            // Match_Desc_req for the coordinator or a broadcast: endpoint 1 matches the Home
            // Automation profile (or the wildcard) with any listed server or client cluster.
            // A unicast without a match gets an empty list; a broadcast without one, nothing.
            0x0006 if payload.len() >= 6 => {
                let interest = u16::from_le_bytes([payload[1], payload[2]]);
                let profile = u16::from_le_bytes([payload[3], payload[4]]);
                let clusters = |at: usize| -> Option<(Vec<u16>, usize)> {
                    let count = usize::from(*payload.get(at)?);
                    let list = payload.get(at + 1..at + 1 + count * 2)?;
                    Some((
                        list.chunks(2)
                            .map(|c| u16::from_le_bytes([c[0], c[1]]))
                            .collect(),
                        at + 1 + count * 2,
                    ))
                };
                let lists = clusters(5).and_then(|(inputs, next)| {
                    clusters(next).map(|(outputs, _)| (inputs, outputs))
                });
                match lists {
                    Some((inputs, outputs)) if interest == 0 || interest >= 0xfffd => {
                        let matched = matches!(profile, 0x0104 | 0xffff)
                            && (inputs.iter().any(|c| COORDINATOR_INPUTS.contains(c))
                                || outputs.iter().any(|c| COORDINATOR_OUTPUTS.contains(c)));
                        if matched {
                            Some((0x8006, vec![sequence, 0, 0, 0, 1, 1]))
                        } else if frame.delivery == aps::DELIVERY_UNICAST {
                            Some((0x8006, vec![sequence, 0, 0, 0, 0]))
                        } else {
                            None
                        }
                    }
                    _ => None,
                }
            }
            0x0005 if payload.len() >= 3 && u16::from_le_bytes([payload[1], payload[2]]) == 0 => {
                let mut body = vec![sequence, 0, 0, 0, 1, 1];
                if self.policy.green_power {
                    body[4] = 2;
                    body.push(GREEN_POWER_ENDPOINT);
                }
                Some((0x8005, body))
            }
            0x0031 if payload.len() >= 2 && frame.delivery == aps::DELIVERY_UNICAST => {
                Some((0x8031, self.neighbor_table(sequence, payload[1])))
            }
            0x0032 if payload.len() >= 2 && frame.delivery == aps::DELIVERY_UNICAST => {
                Some((0x8032, self.routing_table(sequence, payload[1])))
            }
            _ => None,
        };
        if let Some((cluster, body)) = response {
            let counter = self.next_aps();
            let aps = aps::Frame {
                kind: aps::Kind::Data,
                delivery: aps::DELIVERY_UNICAST,
                ack_request: false,
                destination_endpoint: Some(0),
                group: None,
                cluster,
                profile: 0,
                source_endpoint: 0,
                counter,
                payload: body,
            }
            .encode();
            let header = self.nwk_header(source, false, true, RADIUS);
            self.unicast(header, &aps, Purpose::Plain);
        }
    }
}

/// The Green Power endpoint (Green Power Basic 1.1.2, A.3.2.1).
const GREEN_POWER_ENDPOINT: u8 = 242;
/// Server clusters of the coordinator's endpoint 1, including the Keep Alive cluster a
/// Zigbee 4.0 trust center serves, and Time and OTA Upgrade, which the gateway serves: a
/// device looks for its OTA server with a match request before it asks for an image.
const COORDINATOR_INPUTS: [u16; 5] = [0x0000, 0x0003, 0x000a, 0x0019, 0x0025];
/// Client clusters of the coordinator's endpoint 1, including Poll Control, whose check-ins a
/// Zigbee 4.0 trust center answers.
/// The Zigbee Direct Configuration client (0x003D) makes the network Zigbee Direct aware: a
/// Zigbee Direct Device that finds it on the Trust Center leaves the admission of Zigbee Direct
/// Virtual Devices to the Trust Center (Zigbee Direct 1.1, 6.2.3).
const COORDINATOR_OUTPUTS: [u16; 8] = [
    0x0000, 0x0003, 0x0004, 0x0006, 0x0008, 0x0020, 0x0300, 0x003d,
];

impl Engine {
    /// The key negotiation method and pre-shared secret a device should use: SHA-256 before
    /// AES-MMO; its authentication token once it has one, else the install-code key while it
    /// is held and the device has not negotiated yet. Without either, `None` keeps the Zigbee
    /// 3.0 key request: BDB 3.1 (section 5.6.4) forbids a trust center to select the
    /// anonymous well-known secret for key negotiation.
    fn offer(&mut self, ieee: u64, protocols: u8, secrets: u8) -> Option<(dlk::Method, u8)> {
        let device = self.device(ieee)?;
        let method = [dlk::Method::Sha256, dlk::Method::AesMmo]
            .into_iter()
            .find(|m| protocols & m.bit() != 0)?;
        let secret = if device.token.is_some() && secrets & dlk::SECRETS_AUTHENTICATION_TOKEN != 0 {
            dlk::SECRET_AUTHENTICATION_TOKEN
        } else if !device.negotiated
            && self.install_keys.contains_key(&ieee)
            && secrets & dlk::SECRETS_INSTALL_CODE != 0
        {
            dlk::SECRET_INSTALL_CODE
        } else {
            return None;
        };
        if self.offers.len() >= MAX_NEGOTIATIONS && !self.offers.contains_key(&ieee) {
            let oldest = *self.offers.keys().next()?;
            self.offers.remove(&oldest);
        }
        self.offers.insert(ieee, (method, secret));
        Some((method, secret))
    }
    /// Security_Start_Key_Negotiation_req (2.4.3.4.1.4, 4.4.9.3): the responder's status and
    /// its Curve25519 Public Point TLV.
    fn key_negotiation(&mut self, ieee: Option<u64>, data: &[u8], secured: bool) -> (u8, Vec<u8>) {
        let refuse = |status| (status, vec![]);
        let Some(ieee) = ieee else {
            return refuse(ZDO_NOT_AUTHORIZED);
        };
        let Some(tlvs) = dlk::parse(data) else {
            return refuse(ZDO_INVALID_TLV);
        };
        let Some(point) = dlk::find(&tlvs, 0) else {
            return refuse(ZDO_MISSING_TLV);
        };
        let Ok(initiator_point) = <[u8; 32]>::try_from(point.get(8..40).unwrap_or(&[])) else {
            return refuse(ZDO_INVALID_TLV);
        };
        let Some(device) = self.device(ieee).cloned() else {
            return refuse(ZDO_NOT_AUTHORIZED);
        };
        if u64::from_le_bytes(point[..8].try_into().unwrap()) != ieee {
            return refuse(ZDO_NOT_AUTHORIZED);
        }
        // One negotiation at a time: its key awaits Verify-Key.
        if self.negotiations.contains_key(&ieee) {
            return refuse(ZDO_SECURITY_FAIL);
        }
        let Some(&(method, secret)) = self.offers.get(&ieee) else {
            return refuse(ZDO_NOT_AUTHORIZED);
        };
        // A unique key the device already verified protects a renegotiation: unless the token
        // authenticates it, the request must be APS encrypted.
        let unique =
            device.link_key.is_some() && self.install_keys.get(&ieee) != device.link_key.as_ref();
        if unique && !secured && secret != dlk::SECRET_AUTHENTICATION_TOKEN {
            return refuse(ZDO_NOT_AUTHORIZED);
        }
        let psk: Key = match secret {
            dlk::SECRET_INSTALL_CODE => match self.install_keys.get(&ieee) {
                Some(key) => *key,
                None => return refuse(ZDO_NOT_AUTHORIZED),
            },
            dlk::SECRET_AUTHENTICATION_TOKEN => match device.token {
                Some(token) => token,
                None => return refuse(ZDO_NOT_AUTHORIZED),
            },
            _ => return refuse(ZDO_NOT_AUTHORIZED),
        };
        if self.negotiations.len() >= MAX_NEGOTIATIONS {
            return refuse(ZDO_TEMPORARY_FAILURE);
        }
        let Some(private) = self.secret(b"zhs-key-negotiation", ieee) else {
            return refuse(ZDO_TEMPORARY_FAILURE);
        };
        let coordinator = self.state.network.ieee;
        let responder_point = dlk::public_point(private, dlk::generator(method, &psk));
        let Some(key) = dlk::derive(
            method,
            &psk,
            private,
            (ieee, initiator_point),
            (coordinator, responder_point),
            initiator_point,
        ) else {
            return refuse(ZDO_SECURITY_FAIL);
        };
        self.offers.remove(&ieee);
        self.negotiations.insert(
            ieee,
            Negotiation {
                key,
                deadline: self.now + NEGOTIATION_MS,
            },
        );
        let mut value = coordinator.to_le_bytes().to_vec();
        value.extend(responder_point);
        let mut tlvs = vec![];
        dlk::encode(0, &value, &mut tlvs);
        (ZDO_SUCCESS, tlvs)
    }
    /// Security_Retrieve_Authentication_Token_req (2.4.3.4.2.4): a negotiated device's
    /// 128-bit symmetric passphrase, generated once and kept for its life on the network.
    fn authentication_token(&mut self, ieee: Option<u64>, data: &[u8]) -> (u8, Vec<u8>) {
        let Some(tlvs) = dlk::parse(data) else {
            return (ZDO_INVALID_TLV, vec![]);
        };
        let Some(ieee) = ieee.filter(|i| self.device(*i).is_some_and(|d| d.negotiated)) else {
            return (ZDO_NOT_PERMITTED, vec![]);
        };
        let Some(requested) = dlk::find(&tlvs, 0) else {
            return (ZDO_INVALID_TLV, vec![]);
        };
        if requested[0] != dlk::TLV_SYMMETRIC_PASSPHRASE {
            return (ZDO_INV_REQUESTTYPE, vec![]);
        }
        let token = match self.device(ieee).and_then(|d| d.token) {
            Some(token) => token,
            None => {
                let Some(secret) = self.secret(b"zhs-authentication-token", ieee) else {
                    return (ZDO_TEMPORARY_FAILURE, vec![]);
                };
                let token: Key = secret[..16].try_into().unwrap();
                if let Some(device) = self.state.devices.iter_mut().find(|d| d.ieee == ieee) {
                    device.token = Some(token);
                }
                self.persist();
                token
            }
        };
        let mut tlvs = vec![];
        dlk::encode(dlk::TLV_SYMMETRIC_PASSPHRASE, &token, &mut tlvs);
        (ZDO_SUCCESS, tlvs)
    }
    /// Send one ZDO response, with APS security under the device's current key when asked.
    fn zdo_reply(
        &mut self,
        destination: u16,
        ieee: Option<u64>,
        cluster: u16,
        body: Vec<u8>,
        secured: bool,
    ) {
        let counter = self.next_aps();
        let frame = aps::Frame {
            kind: aps::Kind::Data,
            delivery: aps::DELIVERY_UNICAST,
            ack_request: false,
            destination_endpoint: Some(0),
            group: None,
            cluster,
            profile: 0,
            source_endpoint: 0,
            counter,
            payload: body,
        };
        let frame = if secured {
            let key = ieee
                .and_then(|i| self.device(i))
                .and_then(|d| d.link_key)
                .unwrap_or(self.state.network.tc_link_key);
            let Some(security_counter) = self.next_counter() else {
                return;
            };
            frame.encode_secured(
                &key,
                security::KEY_ID_DATA,
                security_counter,
                self.state.network.ieee,
            )
        } else {
            frame.encode()
        };
        let header = self.nwk_header(destination, false, true, RADIUS);
        self.unicast(header, &frame, Purpose::Plain);
    }
}

fn address_response(sequence: u8, ieee: u64) -> Vec<u8> {
    let mut body = vec![sequence, 0];
    body.extend(ieee.to_le_bytes());
    body.extend(0u16.to_le_bytes());
    body
}
