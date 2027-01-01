//! Address conflicts (Zigbee PRO 3.6.1.9) and PAN identifier conflicts (3.6.1.13).
//!
//! A device announcing, or sending from, a short address another joined device holds, or the
//! coordinator's own, is an address conflict: the coordinator broadcasts a network status
//! (address conflict) to every device with its receiver on, so each device using the address
//! picks another and announces it, and gives its own end-device children that use it another
//! address with an unsolicited rejoin response, queued for their next poll.
//!
//! A beacon of another network with the coordinator's PAN identifier, or a joined device's
//! network report of one, is a PAN identifier conflict: the coordinator, the network manager,
//! records a new PAN identifier and update ID durably, announces them with network update
//! broadcasts (and one copy for each sleeping child), then moves. A restart that finds the
//! recorded change announces it again and completes it.
use super::{Engine, Moving, Output, PanChange, Purpose, RADIUS};
use crate::{mac, nwk};

/// Address conflicts announced at once; a further conflict waits until one is quiet again.
pub const CONFLICTS: usize = 16;
/// An address whose conflict was announced is not announced again for this long.
const CONFLICT_QUIET_MS: u64 = 10_000;
/// PAN identifiers of other networks remembered, to avoid them when choosing a new one.
pub const FOREIGN_PANS: usize = 16;
/// Network update broadcasts announcing a PAN identifier change, one second apart.
pub const PAN_BROADCASTS: u8 = 3;
const PAN_SPACING_MS: u64 = 1_000;
/// After a PAN identifier change, another one starts no sooner than this.
pub const PAN_CHANGE_GAP_MS: u64 = 600_000;

impl Engine {
    /// Two devices use `short`: announce it once in a while and readdress the coordinator's
    /// own end-device children that use it.
    pub(super) fn address_conflict(&mut self, short: u16) {
        if !self.quiet_conflict(short) {
            return;
        }
        self.emit(Output::AddressConflict { short });
        let mut header = self.nwk_header(nwk::BROADCAST_RX_ON, true, true, RADIUS);
        header.discover_route = 0;
        self.broadcast(
            header,
            &nwk::network_status(nwk::STATUS_ADDRESS_CONFLICT, short),
            Purpose::Plain,
        );
        self.readdress_children(short);
    }
    /// Another device announced a conflict on `short`: the coordinator's own end-device
    /// children that use it get another address.
    pub(super) fn conflict_reported(&mut self, short: u16) {
        if self.quiet_conflict(short) {
            self.emit(Output::AddressConflict { short });
            self.readdress_children(short);
        }
    }
    /// Record a conflict on `short`; false when it was handled recently or too many are.
    fn quiet_conflict(&mut self, short: u16) -> bool {
        let now = self.now;
        self.conflicts.retain(|c| c.1 > now);
        if self.conflicts.len() >= CONFLICTS || self.conflicts.iter().any(|c| c.0 == short) {
            return false;
        }
        self.conflicts.push_back((short, now + CONFLICT_QUIET_MS));
        true
    }
    /// Give each end-device child of the coordinator that uses `short` a new address, sent
    /// in an unsolicited rejoin response to its old one.
    fn readdress_children(&mut self, short: u16) {
        let children: Vec<u64> = self
            .state
            .devices
            .iter()
            .filter(|d| d.short == short && d.child && !d.router())
            .map(|d| d.ieee)
            .collect();
        for ieee in children {
            let fresh = self.allocate(ieee);
            self.readdress(ieee, fresh);
            let mut header = self.nwk_header(short, true, true, 1);
            header.discover_route = 0;
            header.destination_ieee = Some(ieee);
            let mut payload = vec![nwk::CMD_REJOIN_RESPONSE];
            payload.extend(fresh.to_le_bytes());
            payload.push(0);
            let Some(frame) = self.nwk_frame_as_built(header, &payload) else {
                continue;
            };
            // The old address is ambiguous: the frame names the child by its extended one,
            // and it polls with the old one until it took the new.
            let psdu = self
                .mac_frame(mac::Address::Extended(ieee), frame, mac::Kind::Data)
                .encode();
            if self.device(ieee).is_some_and(super::Device::rx_on) {
                self.transmit(psdu, Purpose::Plain);
            } else {
                self.queue_indirect(ieee, Some(short), psdu, None, None);
            }
        }
    }

    /// A beacon heard on the network's channel: another network's PAN identifier is
    /// remembered, and one equal to the coordinator's is a conflict.
    pub(super) fn beacon_heard(&mut self, frame: &mac::Frame) {
        let (Some(pan), Some(extended_pan_id)) = (
            frame.source_pan,
            mac::beacon_extended_pan_id(&frame.payload),
        ) else {
            return;
        };
        if extended_pan_id == self.state.network.extended_pan_id {
            return;
        }
        self.foreign_pan(pan);
        if pan == self.state.network.pan_id {
            self.pan_conflict();
        }
    }
    /// A joined device reports PAN identifiers of other networks around it, for this network
    /// (3.4.9): the coordinator's own among them is a conflict.
    pub(super) fn pan_conflict_reported(&mut self, extended_pan_id: u64, pans: &[u16]) {
        if extended_pan_id != self.state.network.extended_pan_id {
            return;
        }
        for pan in pans {
            self.foreign_pan(*pan);
        }
        self.pan_conflict();
    }
    fn foreign_pan(&mut self, pan: u16) {
        if self.foreign_pans.contains(&pan) {
            return;
        }
        if self.foreign_pans.len() >= FOREIGN_PANS {
            self.foreign_pans.pop_front();
        }
        self.foreign_pans.push_back(pan);
    }
    /// Start moving the network to a PAN identifier no other network was heard using, unless
    /// another change is in progress or one started within [`PAN_CHANGE_GAP_MS`].
    fn pan_conflict(&mut self) {
        let pan_id = self.state.network.pan_id;
        let blocked = self.changing().is_some()
            || !self.persisted
            || self
                .last_pan_change
                .is_some_and(|last| self.now < last + PAN_CHANGE_GAP_MS);
        self.emit(Output::PanConflict {
            pan_id,
            changing: !blocked,
        });
        if blocked {
            return;
        }
        // A random PAN identifier from 0x0001-0x3fff that no other network was heard using.
        let new = loop {
            let candidate = 1 + (self.next_random() % 0x3fff) as u16;
            if candidate != pan_id && !self.foreign_pans.contains(&candidate) {
                break candidate;
            }
        };
        self.last_pan_change = Some(self.now);
        // The intent is durable before the first announcement goes out.
        self.state.pan_change = Some(PanChange {
            pan_id: new,
            update_id: self.state.network.update_id.wrapping_add(1),
        });
        self.pan_moving = Some(Moving {
            handle: None,
            sent: 0,
            next: self.now,
        });
        self.persist();
        self.announce_pan();
    }
    /// Announce or complete the PAN identifier change in progress.
    pub(super) fn advance_pan_change(&mut self) {
        let Some(moving) = self.pan_moving else {
            return;
        };
        if self.now < moving.next {
            return;
        }
        if moving.sent < PAN_BROADCASTS {
            self.announce_pan();
        } else if !self.notices_waiting() {
            self.complete_pan_change();
        }
    }
    /// The next network update broadcast; the first one also waits for every sleeping child.
    fn announce_pan(&mut self) {
        let (Some(change), Some(mut moving)) = (self.state.pan_change, self.pan_moving) else {
            return;
        };
        let payload = nwk::pan_update(
            self.state.network.extended_pan_id,
            change.update_id,
            change.pan_id,
        );
        let mut header = self.nwk_header(nwk::BROADCAST_ALL, true, true, RADIUS);
        header.discover_route = 0;
        let Some(frame) = self.broadcast(header, &payload, Purpose::Plain) else {
            return;
        };
        if moving.sent == 0 {
            self.copy_to_sleepers(&frame, true);
        }
        moving.sent += 1;
        moving.next = self.now + PAN_SPACING_MS;
        self.pan_moving = Some(moving);
    }
    /// Every announcement went out: the coordinator moves, durably first.
    fn complete_pan_change(&mut self) {
        let (Some(change), Some(_)) = (self.state.pan_change.take(), self.pan_moving.take()) else {
            return;
        };
        self.state.network.pan_id = change.pan_id;
        self.state.network.update_id = change.update_id;
        self.persist();
        self.forget_repeats();
        self.emit(Output::PanId(change.pan_id));
    }
}
