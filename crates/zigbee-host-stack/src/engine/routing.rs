//! Unicast routing, route discovery and the broadcast transaction table of the coordinator
//! (Zigbee PRO 3.6.3 route discovery, 3.6.4 routing, 3.6.5 broadcast communication).
//!
//! The coordinator reaches a device directly (its children and the routers it heard within
//! the router age limit), along a source route from a route record, through a next hop it
//! learned, or, when it knows none, after a route discovery of its own. It passes route
//! requests of other devices on, answers them for itself and its end-device children, and
//! relays broadcasts once, repeating them until its neighboring routers were heard relaying
//! them too.
use super::{
    Engine, MAC_DATA_HEADER, MAX_PSDU, NWK_HEADER, NWK_SECURITY, Pending, Purpose, RADIUS,
};
use crate::{
    mac,
    nwk::{self, Auxiliary},
    security::Key,
};
use std::collections::VecDeque;

/// Route discoveries the coordinator runs at once.
pub const DISCOVERIES: usize = 16;
/// Frames waiting for one route discovery.
pub const DISCOVERY_FRAMES: usize = 4;
/// nwkcRouteDiscoveryTime: how long a route discovery collects replies.
const DISCOVERY_MS: u64 = 10_000;
/// How much longer an acknowledged frame that waits for a route discovery waits for its
/// acknowledgement: until the discovery ends.
pub const DISCOVERY_WAIT_MS: u64 = DISCOVERY_MS;
/// nwkcInitialRREQRetries and nwkcRREQRetryInterval: the originator repeats its route request.
const REQUEST_RETRIES: u8 = 3;
const REQUEST_INTERVAL_MS: u64 = 254;
/// Route requests of other devices the coordinator passed on, kept to route their replies.
pub const RELAYED_REQUESTS: usize = 32;
/// Broadcast transactions remembered at once, and for how long (the time a broadcast takes to
/// cross the network); a full table refuses new broadcasts rather than forget a live entry.
pub const BROADCAST_TABLE: usize = 128;
const BROADCAST_MS: u64 = 9_000;
/// How long the coordinator waits to hear its neighboring routers repeat a broadcast before
/// it repeats it, and how often it does (nwkMaxBroadcastRetries).
const PASSIVE_ACK_MS: u64 = 500;
const BROADCAST_RETRIES: u8 = 2;
/// nwkcMaxBroadcastJitter: a relay waits a random time up to this before it repeats.
const JITTER_MS: u64 = 64;
/// Relays waiting for their jitter.
pub const DELAYED: usize = 32;

/// How a unicast leaves the coordinator.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Way {
    /// To the destination itself: queued for it when it is a sleeping child.
    Direct,
    /// Along a source route: relays from the one nearest the destination.
    Route(Vec<u16>),
    /// To a next hop that routes it on.
    Hop(u16),
}

/// What happened to a unicast handed to the network layer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Sent {
    /// Handed to the radio or queued for a sleeping child.
    Now,
    /// Waiting for a route discovery.
    Waiting,
    /// Not sent, for this reason; a confirmation, if one was due, said so.
    Refused(&'static str),
}

/// A frame waiting for a route discovery: secured and sequenced only when it leaves, so its
/// counter stays above every one the next hop saw before.
#[derive(Debug)]
pub(super) struct Waiting {
    header: nwk::Header,
    payload: Vec<u8>,
    purpose: Purpose,
    /// The coordinator's own frame; otherwise one it relays, which keeps its originator's
    /// source address and sequence number.
    own: bool,
}

#[derive(Debug)]
pub(super) struct Discovery {
    destination: u16,
    ieee: Option<u64>,
    id: u8,
    expires: u64,
    next_request: u64,
    requests_left: u8,
    /// The path cost of the route a reply gave so far.
    cost: Option<u8>,
    waiting: VecDeque<Waiting>,
}
impl Discovery {
    pub(super) fn due(&self) -> u64 {
        if self.cost.is_none() && self.requests_left > 0 {
            self.next_request.min(self.expires)
        } else {
            self.expires
        }
    }
}

/// A route request of another device the coordinator passed on.
#[derive(Debug)]
pub(super) struct RelayedRequest {
    originator: u16,
    id: u8,
    /// The neighbor it came from, towards which its reply goes.
    sender: u16,
    /// The path cost from the originator to the coordinator.
    cost: u8,
    expires: u64,
}

/// One broadcast transaction (source address and NWK sequence number).
#[derive(Debug)]
pub(super) struct Broadcast {
    source: u16,
    sequence: u8,
    expires: u64,
    repeat: Option<Repeat>,
}
/// A broadcast the coordinator sent or relayed, waiting for its neighboring routers.
#[derive(Debug)]
pub(super) struct Repeat {
    psdu: Vec<u8>,
    due: u64,
    retries: u8,
    /// Neighboring routers not yet heard repeating it.
    expected: Vec<u16>,
}
impl Broadcast {
    pub(super) fn due(&self) -> Option<u64> {
        self.repeat.as_ref().map(|r| r.due)
    }
}

impl Engine {
    /// The next pseudo-random value (xorshift64), for broadcast jitter and PAN identifiers.
    pub(super) fn next_random(&mut self) -> u64 {
        let mut x = self.random;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.random = x;
        x
    }

    /// The way to `destination` the coordinator knows, if any.
    pub(super) fn way(&self, destination: u16) -> Option<Way> {
        if self.direct(destination) {
            return Some(Way::Direct);
        }
        if let Some(relays) = self.source_routes.get(&destination) {
            return Some(Way::Route(relays.clone()));
        }
        if let Some(hop) = self
            .routes
            .get(&destination)
            .copied()
            .filter(|hop| self.device_by_short(*hop).is_some_and(super::Device::rx_on))
        {
            return Some(Way::Hop(hop));
        }
        // A device that associated with the coordinator is tried directly first; a failed
        // transmission then makes the next frame look for a route.
        self.device_by_short(destination)
            .is_some_and(|d| d.child)
            .then_some(Way::Direct)
    }
    /// The NWK header bytes a unicast to `destination` carries for its route.
    pub(super) fn route_overhead(&self, destination: u16) -> usize {
        match self.way(destination) {
            Some(Way::Route(relays)) => 2 + 2 * relays.len(),
            _ => 0,
        }
    }
    /// The APS frame bytes one unicast to `destination` can carry.
    pub(super) fn nsdu_room(&self, destination: u16) -> usize {
        MAX_PSDU
            .saturating_sub(MAC_DATA_HEADER + NWK_HEADER + NWK_SECURITY)
            .saturating_sub(self.route_overhead(destination))
    }

    /// Refuse `purpose` with `reason` when it waits for a confirmation.
    pub(super) fn refuse(&mut self, purpose: Purpose, reason: &'static str) {
        if let Purpose::Confirm(handle) = purpose {
            self.emit(super::Output::Confirm {
                handle,
                outcome: super::Outcome::Rejected(reason),
            });
        }
    }
    fn refused(&mut self, purpose: Purpose, reason: &'static str) -> Sent {
        self.refuse(purpose, reason);
        Sent::Refused(reason)
    }

    /// Send one of the coordinator's own unicasts: secured (when the header says so) with the
    /// next counter as it leaves, directly, along a source route, through a learned next hop
    /// or after a route discovery.
    pub(super) fn unicast(
        &mut self,
        header: nwk::Header,
        payload: &[u8],
        purpose: Purpose,
    ) -> Sent {
        self.route(
            Waiting {
                header,
                payload: payload.to_vec(),
                purpose,
                own: true,
            },
            None,
        )
    }
    /// [`Engine::unicast`] secured with the network key the destination still uses.
    pub(super) fn unicast_with_key(
        &mut self,
        header: nwk::Header,
        payload: &[u8],
        key: (Key, u8),
    ) -> Sent {
        self.route(
            Waiting {
                header,
                payload: payload.to_vec(),
                purpose: Purpose::Plain,
                own: true,
            },
            Some(key),
        )
    }
    /// Forward another device's unicast that names the coordinator as its next hop.
    pub(super) fn forward(&mut self, header: nwk::Header, payload: &[u8]) {
        self.route(
            Waiting {
                header,
                payload: payload.to_vec(),
                purpose: Purpose::Plain,
                own: false,
            },
            None,
        );
    }
    fn route(&mut self, frame: Waiting, key: Option<(Key, u8)>) -> Sent {
        let destination = frame.header.destination;
        if self.device_by_short(destination).is_none() {
            if !frame.own {
                self.dropped += 1;
            }
            return self.refused(frame.purpose, "unknown destination");
        }
        match self.way(destination) {
            Some(way) => self.leave_by(frame, way, key),
            // A frame that must not start a discovery, or one secured with another key, only
            // goes where a way is known.
            None if frame.header.discover_route == 0 || key.is_some() => {
                if !frame.own {
                    self.no_route(&frame.header);
                }
                self.refused(frame.purpose, super::NO_ROUTE)
            }
            None => self.discover(destination, frame),
        }
    }
    /// Secure, address and transmit (or queue for a sleeping child) a unicast.
    fn leave_by(&mut self, frame: Waiting, way: Way, key: Option<(Key, u8)>) -> Sent {
        let Waiting {
            mut header,
            payload,
            purpose,
            own,
        } = frame;
        let destination = header.destination;
        let next = match &way {
            Way::Direct => destination,
            Way::Hop(hop) => *hop,
            Way::Route(relays) => {
                let route = nwk::SourceRoute::new(relays.clone());
                let first = route.first_hop().unwrap_or(destination);
                header.source_route = Some(route);
                first
            }
        };
        if own {
            header.source = 0;
            header.sequence = self.next_nwk();
        }
        let Some(frame) = self.seal(&header, &payload, key) else {
            return self.refused(purpose, "security counter reservation pending");
        };
        let psdu = self
            .mac_frame(mac::Address::Short(next), frame, mac::Kind::Data)
            .encode();
        if psdu.len() > MAX_PSDU {
            self.dropped += 1;
            return self.refused(purpose, "the frame exceeds 127 bytes");
        }
        let sleeping = (way == Way::Direct)
            .then(|| self.device_by_short(destination))
            .flatten()
            .filter(|d| !d.rx_on())
            .map(|d| d.ieee);
        match sleeping {
            Some(ieee) => {
                let handle = match purpose {
                    Purpose::Confirm(h) => Some(h),
                    _ => None,
                };
                self.queue_indirect(ieee, Some(destination), psdu, handle, None);
            }
            None => {
                self.mark_transmitted(destination, purpose);
                self.transmit(psdu, purpose);
                if next != destination {
                    self.relayed.insert(self.token, destination);
                }
            }
        }
        Sent::Now
    }
    /// Secure a NWK frame exactly as given, with the active network key or `key`.
    pub(super) fn seal(
        &mut self,
        header: &nwk::Header,
        payload: &[u8],
        key: Option<(Key, u8)>,
    ) -> Option<Vec<u8>> {
        let (key, sequence) = key.unwrap_or((
            self.state.network.network_key,
            self.state.network.key_sequence,
        ));
        if !header.secure {
            return Some(nwk::encode(header, None, &key, payload));
        }
        let counter = self.next_counter()?;
        Some(nwk::encode(
            header,
            Some(Auxiliary {
                counter,
                source: self.state.network.ieee,
                key_sequence: sequence,
            }),
            &key,
            payload,
        ))
    }
    /// An APS-acknowledged request left the host: the first time, its acknowledgement wait
    /// starts now, also after a route discovery.
    fn mark_transmitted(&mut self, destination: u16, purpose: Purpose) {
        if purpose != Purpose::AwaitAck {
            return;
        }
        let deadline = self.now + self.ack_wait(destination);
        for ack in self
            .awaiting
            .iter_mut()
            .filter(|a| a.destination == destination && !a.transmitted)
        {
            ack.transmitted = true;
            ack.deadline = deadline;
        }
    }
    /// Tell the originator of a frame the coordinator cannot route that no route is
    /// available (network status 0x00), back the way frames from it arrive.
    fn no_route(&mut self, header: &nwk::Header) {
        self.dropped += 1;
        if header.source >= 0xfff8 || header.source == 0 {
            return;
        }
        let status = nwk::network_status(nwk::STATUS_NO_ROUTE, header.destination);
        let mut reply = self.nwk_header(header.source, true, true, RADIUS);
        reply.discover_route = 0;
        if let Some(way) = self.way(header.source) {
            self.leave_by(
                Waiting {
                    header: reply,
                    payload: status,
                    purpose: Purpose::Plain,
                    own: true,
                },
                way,
                None,
            );
        }
    }

    // ----- route discovery -----

    /// Wait for a route to `destination`: join the discovery already running for it, or
    /// start one with a route request (Zigbee PRO 3.6.3.5.1).
    fn discover(&mut self, destination: u16, frame: Waiting) -> Sent {
        if let Some(discovery) = self
            .discoveries
            .iter_mut()
            .find(|d| d.destination == destination)
        {
            if discovery.waiting.len() >= DISCOVERY_FRAMES {
                let purpose = frame.purpose;
                return self.refused(purpose, "too many frames wait for this route");
            }
            discovery.waiting.push_back(frame);
            return Sent::Waiting;
        }
        if self.discoveries.len() >= DISCOVERIES {
            return self.refused(frame.purpose, "too many route discoveries");
        }
        if !self.persisted {
            return self.refused(frame.purpose, "security counter reservation pending");
        }
        self.route_request_id = self.route_request_id.wrapping_add(1);
        let ieee = self.device_by_short(destination).map(|d| d.ieee);
        self.discoveries.push(Discovery {
            destination,
            ieee,
            id: self.route_request_id,
            expires: self.now + DISCOVERY_MS,
            next_request: self.now,
            requests_left: 1 + REQUEST_RETRIES,
            cost: None,
            waiting: VecDeque::from([frame]),
        });
        self.advance_discoveries();
        Sent::Waiting
    }
    /// Repeat route requests that got no reply yet; a discovery that ends without a route
    /// refuses the frames that waited for it.
    pub(super) fn advance_discoveries(&mut self) {
        let now = self.now;
        let mut requests = vec![];
        for discovery in &mut self.discoveries {
            if discovery.cost.is_none()
                && discovery.requests_left > 0
                && now >= discovery.next_request
                && now < discovery.expires
            {
                discovery.requests_left -= 1;
                discovery.next_request = now + REQUEST_INTERVAL_MS;
                requests.push((discovery.id, discovery.destination, discovery.ieee));
            }
        }
        for (id, destination, ieee) in requests {
            let request = nwk::RouteRequest {
                options: 0,
                id,
                destination,
                path_cost: 0,
                destination_ieee: ieee,
            };
            let mut header = self.nwk_header(nwk::BROADCAST_ROUTERS, true, true, RADIUS);
            header.discover_route = 0;
            // Route requests are repeated by their own rule, not by passive acknowledgement.
            self.broadcast_once(header, &request.encode());
        }
        let mut index = 0;
        while index < self.discoveries.len() {
            if self.discoveries[index].expires > now {
                index += 1;
                continue;
            }
            let discovery = self.discoveries.remove(index);
            for frame in discovery.waiting {
                self.unrouted(discovery.destination, frame);
            }
        }
    }
    /// A frame whose route discovery failed.
    fn unrouted(&mut self, destination: u16, frame: Waiting) {
        if !frame.own {
            self.no_route(&frame.header);
            return;
        }
        match frame.purpose {
            Purpose::AwaitAck => {
                // A request that never left the host was certainly not delivered.
                if let Some(index) = self
                    .awaiting
                    .iter()
                    .position(|a| a.destination == destination && !a.transmitted)
                {
                    let ack = self.awaiting.remove(index);
                    self.emit(super::Output::Confirm {
                        handle: ack.handle,
                        outcome: super::Outcome::Rejected(super::NO_ROUTE),
                    });
                }
            }
            purpose => self.refuse(purpose, super::NO_ROUTE),
        }
    }
    /// A route reply for one of the coordinator's discoveries, delivered by `neighbor`: the
    /// first reply makes the route usable at once, a cheaper later one replaces it.
    pub(super) fn route_replied(&mut self, reply: &nwk::RouteReply, neighbor: u16) {
        let Some(index) = self.discoveries.iter().position(|d| {
            d.id == reply.id
                && (d.destination == reply.responder
                    || reply.responder_ieee.is_some_and(|r| Some(r) == d.ieee))
        }) else {
            return;
        };
        let discovery = &mut self.discoveries[index];
        if discovery.cost.is_some_and(|c| c <= reply.path_cost) {
            return;
        }
        discovery.cost = Some(reply.path_cost);
        let destination = discovery.destination;
        let waiting = std::mem::take(&mut discovery.waiting);
        if neighbor != destination {
            self.learn_route(destination, neighbor);
        }
        for frame in waiting {
            match self.way(destination) {
                Some(way) => {
                    self.leave_by(frame, way, None);
                }
                None => self.unrouted(destination, frame),
            }
        }
    }

    /// A route request another device broadcast, received from `neighbor` over a link of
    /// this quality. The coordinator answers for itself and its end-device children, passes
    /// many-to-one requests of other concentrators and requests for other devices on once
    /// per originator and identifier (or again with a cheaper path), and learns the reverse
    /// route (Zigbee PRO 3.6.3.5.2).
    pub(super) fn route_request(
        &mut self,
        header: &nwk::Header,
        request: &nwk::RouteRequest,
        neighbor: u16,
        lqi: u8,
    ) {
        if self.device_by_short(neighbor).is_none() || header.source == 0 {
            return;
        }
        let cost = request.path_cost.saturating_add(nwk::link_cost(lqi));
        if request.options & (3 << 3) != 0 {
            // Another concentrator: frames for it go back the way its request came.
            self.learn_route(header.source, neighbor);
            self.pass_request_on(header, request, neighbor, cost);
            return;
        }
        let coordinator = self.state.network.ieee;
        if request.destination == 0 || request.destination_ieee == Some(coordinator) {
            self.answer_route_request(header, request, neighbor, lqi, 0, coordinator);
            return;
        }
        if let Some(child) = self
            .state
            .devices
            .iter()
            .find(|d| d.short == request.destination && d.child && !d.router())
            .cloned()
        {
            self.answer_route_request(header, request, neighbor, lqi, child.short, child.ieee);
            return;
        }
        self.pass_request_on(header, request, neighbor, cost);
    }
    /// Answer a route request once, back through the neighbor that delivered it, with the
    /// path cost including that last link.
    fn answer_route_request(
        &mut self,
        header: &nwk::Header,
        request: &nwk::RouteRequest,
        neighbor: u16,
        lqi: u8,
        responder: u16,
        responder_ieee: u64,
    ) {
        let now = self.now;
        self.answered.retain(|a| a.2 > now);
        if self
            .answered
            .iter()
            .any(|a| a.0 == header.source && a.1 == request.id)
        {
            return;
        }
        if self.answered.len() >= super::ROUTE_REPLIES {
            self.answered.pop_front();
        }
        self.answered
            .push_back((header.source, request.id, now + super::ROUTE_REPLY_MS));
        if header.source != neighbor {
            self.learn_route(header.source, neighbor);
        }
        let reply = nwk::RouteReply {
            id: request.id,
            originator: header.source,
            responder,
            // Each sender of a reply adds the link it sends over: here the first one back.
            path_cost: nwk::link_cost(lqi),
            originator_ieee: header.source_ieee,
            responder_ieee: Some(responder_ieee),
        };
        let mut reply_header = self.nwk_header(header.source, true, true, RADIUS);
        reply_header.discover_route = 0;
        reply_header.destination_ieee = header.source_ieee;
        if let Some(frame) = self.nwk_frame_as_built(reply_header, &reply.encode()) {
            let mac = self.mac_frame(mac::Address::Short(neighbor), frame, mac::Kind::Data);
            self.transmit(mac.encode(), Purpose::Plain);
        }
    }
    /// Pass another device's route request on, remembering where its reply goes.
    fn pass_request_on(
        &mut self,
        header: &nwk::Header,
        request: &nwk::RouteRequest,
        neighbor: u16,
        cost: u8,
    ) {
        let now = self.now;
        while self
            .relayed_requests
            .front()
            .is_some_and(|r| r.expires <= now)
        {
            self.relayed_requests.pop_front();
        }
        let known = self
            .relayed_requests
            .iter()
            .position(|r| r.originator == header.source && r.id == request.id);
        match known {
            Some(index) if self.relayed_requests[index].cost <= cost => return,
            Some(index) => {
                let known = &mut self.relayed_requests[index];
                known.sender = neighbor;
                known.cost = cost;
            }
            None if self.relayed_requests.len() >= RELAYED_REQUESTS => {
                self.dropped += 1;
                return;
            }
            None => self.relayed_requests.push_back(RelayedRequest {
                originator: header.source,
                id: request.id,
                sender: neighbor,
                cost,
                expires: now + DISCOVERY_MS,
            }),
        }
        if header.radius <= 1 {
            return;
        }
        let onward = nwk::RouteRequest {
            path_cost: cost,
            ..request.clone()
        };
        let mut relayed = header.clone();
        relayed.radius -= 1;
        relayed.source_route = None;
        let Some(frame) = self.seal(&relayed, &onward.encode(), None) else {
            self.dropped += 1;
            return;
        };
        let psdu = self
            .mac_frame(mac::Address::Short(mac::BROADCAST), frame, mac::Kind::Data)
            .encode();
        self.delay(psdu);
    }
    /// A route reply addressed to another originator that names the coordinator as next hop:
    /// on towards the neighbor its request came from, with the cost of the link it arrived
    /// over added; the responder is reached through the neighbor that delivered it.
    pub(super) fn pass_reply_on(
        &mut self,
        header: &nwk::Header,
        reply: &nwk::RouteReply,
        neighbor: u16,
        lqi: u8,
    ) {
        let now = self.now;
        let Some(request) = self
            .relayed_requests
            .iter()
            .find(|r| r.originator == reply.originator && r.id == reply.id && r.expires > now)
        else {
            self.dropped += 1;
            return;
        };
        let sender = request.sender;
        if reply.responder != neighbor {
            self.learn_route(reply.responder, neighbor);
        }
        if header.radius <= 1 {
            self.dropped += 1;
            return;
        }
        let onward = nwk::RouteReply {
            path_cost: reply.path_cost.saturating_add(nwk::link_cost(lqi)),
            ..reply.clone()
        };
        let mut relayed = header.clone();
        relayed.radius -= 1;
        let Some(frame) = self.seal(&relayed, &onward.encode(), None) else {
            self.dropped += 1;
            return;
        };
        let mac = self.mac_frame(mac::Address::Short(sender), frame, mac::Kind::Data);
        self.transmit(mac.encode(), Purpose::Plain);
    }

    // ----- broadcasts -----

    /// Send one of the coordinator's own broadcasts and remember it, so neighboring routers
    /// repeating it count as passive acknowledgements and missing ones bring a repetition.
    /// Returns the NWK frame for copies to sleeping children.
    pub(super) fn broadcast(
        &mut self,
        header: nwk::Header,
        payload: &[u8],
        purpose: Purpose,
    ) -> Option<Vec<u8>> {
        let radius = header.radius;
        let Some(frame) = self.nwk_frame_as_built(header, payload) else {
            self.refuse(purpose, "security counter reservation pending");
            return None;
        };
        let sequence = self.nwk_sequence;
        let psdu = self
            .mac_frame(
                mac::Address::Short(mac::BROADCAST),
                frame.clone(),
                mac::Kind::Data,
            )
            .encode();
        if psdu.len() > MAX_PSDU {
            self.dropped += 1;
            self.refuse(purpose, "the frame exceeds 127 bytes");
            return None;
        }
        self.remember(0, sequence, radius, None, psdu.clone());
        self.transmit(psdu, purpose);
        Some(frame)
    }
    /// A broadcast on behalf of another sender (proxy aliasing, Green Power Basic 1.1.2
    /// A.3.6.3.3): sent with the alias source address and sequence number the header names,
    /// and remembered under them, so copies other proxies send are duplicates and neighbors
    /// repeating it acknowledge it.
    pub(super) fn broadcast_alias(
        &mut self,
        header: nwk::Header,
        payload: &[u8],
        purpose: Purpose,
    ) {
        let (source, sequence, radius) = (header.source, header.sequence, header.radius);
        let Some(frame) = self.seal(&header, payload, None) else {
            self.refuse(purpose, "security counter reservation pending");
            return;
        };
        let psdu = self
            .mac_frame(mac::Address::Short(mac::BROADCAST), frame, mac::Kind::Data)
            .encode();
        if psdu.len() > MAX_PSDU {
            self.dropped += 1;
            self.refuse(purpose, "the frame exceeds 127 bytes");
            return;
        }
        self.remember(source, sequence, radius, None, psdu.clone());
        self.transmit(psdu, purpose);
    }
    /// A broadcast sent once, without waiting for repetitions: route requests, which have
    /// their own retries, and link status, which travels one hop.
    pub(super) fn broadcast_once(&mut self, header: nwk::Header, payload: &[u8]) {
        if let Some(frame) = self.nwk_frame_as_built(header, payload) {
            let sequence = self.nwk_sequence;
            self.remember(0, sequence, 1, None, vec![]);
            let mac = self.mac_frame(mac::Address::Short(mac::BROADCAST), frame, mac::Kind::Data);
            self.transmit(mac.encode(), Purpose::Plain);
        }
    }
    /// Record a broadcast transaction; `psdu` is repeated until the neighboring routers other
    /// than `from` were heard repeating it, when a frame of this radius travels on.
    fn remember(
        &mut self,
        source: u16,
        sequence: u8,
        radius: u8,
        from: Option<u16>,
        psdu: Vec<u8>,
    ) -> bool {
        let now = self.now;
        while self.broadcasts.front().is_some_and(|b| b.expires <= now) {
            self.broadcasts.pop_front();
        }
        if self.broadcasts.len() >= BROADCAST_TABLE {
            return false;
        }
        let expected = if radius > 1 && !psdu.is_empty() {
            self.neighbor_routers()
                .into_iter()
                .filter(|n| Some(*n) != from && *n != source)
                .collect()
        } else {
            vec![]
        };
        let repeat = (!expected.is_empty()).then(|| Repeat {
            psdu,
            due: now + PASSIVE_ACK_MS,
            retries: BROADCAST_RETRIES,
            expected,
        });
        self.broadcasts.push_back(Broadcast {
            source,
            sequence,
            expires: now + BROADCAST_MS,
            repeat,
        });
        true
    }
    /// Routers heard directly within the router age limit.
    fn neighbor_routers(&self) -> Vec<u16> {
        self.state
            .devices
            .iter()
            .filter(|d| d.router() && d.rx_on() && self.direct(d.short))
            .map(|d| d.short)
            .collect()
    }
    /// A broadcast the coordinator already knows: `from` repeating it acknowledges it.
    pub(super) fn known_broadcast(&mut self, source: u16, sequence: u8, from: Option<u16>) -> bool {
        let Some(entry) = self
            .broadcasts
            .iter_mut()
            .find(|b| b.source == source && b.sequence == sequence && b.expires > self.now)
        else {
            return false;
        };
        if let (Some(repeat), Some(from)) = (entry.repeat.as_mut(), from) {
            repeat.expected.retain(|n| *n != from);
            if repeat.expected.is_empty() {
                entry.repeat = None;
            }
        }
        true
    }
    /// A new broadcast from another device: remember it and, while its radius allows and it
    /// is meant for routers, repeat it after the broadcast jitter, also to every sleeping
    /// child of the coordinator when it is meant for every device (Zigbee PRO 3.6.5).
    /// Returns false when the broadcast transaction table is full: the frame is dropped.
    pub(super) fn relay_broadcast(
        &mut self,
        header: &nwk::Header,
        payload: &[u8],
        from: Option<u16>,
    ) -> bool {
        let relays = header.radius > 1
            && matches!(
                header.destination,
                nwk::BROADCAST_ALL | nwk::BROADCAST_RX_ON | nwk::BROADCAST_ROUTERS
            );
        if !relays {
            return self.remember(header.source, header.sequence, 1, from, vec![]);
        }
        let mut relayed = header.clone();
        relayed.radius -= 1;
        let Some(frame) = self.seal(&relayed, payload, None) else {
            return self.remember(header.source, header.sequence, 1, from, vec![]);
        };
        let psdu = self
            .mac_frame(
                mac::Address::Short(mac::BROADCAST),
                frame.clone(),
                mac::Kind::Data,
            )
            .encode();
        if !self.remember(
            header.source,
            header.sequence,
            relayed.radius,
            from,
            psdu.clone(),
        ) {
            return false;
        }
        // The passive acknowledgement wait starts once the jittered relay is out.
        let jitter = 1 + self.next_random() % JITTER_MS;
        if let Some(entry) = self.broadcasts.back_mut()
            && let Some(repeat) = entry.repeat.as_mut()
        {
            repeat.due += jitter;
        }
        self.delay_by(psdu, jitter);
        if header.destination == nwk::BROADCAST_ALL {
            self.copy_to_sleepers(&frame, false);
        }
        true
    }
    /// Queue a copy of a broadcast NWK frame for every sleeping child of the coordinator,
    /// which hears no broadcast while its receiver is off; a full queue gets none.
    pub(super) fn copy_to_sleepers(&mut self, frame: &[u8], notice: bool) {
        let sleepers: Vec<(u64, u16)> = self
            .state
            .devices
            .iter()
            .filter(|d| d.child && !d.rx_on())
            .map(|d| (d.ieee, d.short))
            .collect();
        for (ieee, short) in sleepers {
            if self
                .indirect
                .get(&ieee)
                .is_some_and(|q| q.len() >= super::MAX_INDIRECT_PER_CHILD)
            {
                continue;
            }
            let copy = self.mac_frame(mac::Address::Short(short), frame.to_vec(), mac::Kind::Data);
            self.queue_pending(
                ieee,
                Pending {
                    psdu: copy.encode(),
                    expires: self.now + super::INDIRECT_EXPIRY_MS,
                    handle: None,
                    key: None,
                    address: Some(short),
                    notice,
                },
            );
        }
    }
    /// Drop repetitions and jittered relays not sent yet: the radio moves to another channel
    /// or PAN identifier, where they would no longer belong.
    pub(super) fn forget_repeats(&mut self) {
        self.delayed.clear();
        for entry in &mut self.broadcasts {
            entry.repeat = None;
        }
    }
    /// Transmit `psdu` after a random broadcast jitter.
    fn delay(&mut self, psdu: Vec<u8>) {
        let jitter = 1 + self.next_random() % JITTER_MS;
        self.delay_by(psdu, jitter);
    }
    fn delay_by(&mut self, psdu: Vec<u8>, jitter: u64) {
        if self.delayed.len() >= DELAYED {
            self.dropped += 1;
            return;
        }
        self.delayed.push_back((self.now + jitter, psdu));
    }
    /// Send relays whose jitter passed and repeat broadcasts that neighboring routers did not
    /// repeat in time, at most [`BROADCAST_RETRIES`] times.
    pub(super) fn advance_broadcasts(&mut self) {
        let now = self.now;
        let mut due = vec![];
        self.delayed.retain(|(at, psdu)| {
            if *at <= now {
                due.push(psdu.clone());
                false
            } else {
                true
            }
        });
        for entry in &mut self.broadcasts {
            let Some(repeat) = entry.repeat.as_mut() else {
                continue;
            };
            if repeat.due > now {
                continue;
            }
            if repeat.retries == 0 || repeat.expected.is_empty() {
                entry.repeat = None;
                continue;
            }
            repeat.retries -= 1;
            repeat.due = now + PASSIVE_ACK_MS;
            due.push(repeat.psdu.clone());
        }
        for psdu in due {
            self.transmit(psdu, Purpose::Plain);
        }
    }
}
