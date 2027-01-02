//! Network key update by the Trust Center (Zigbee PRO 4.6.3.4; Transport-Key 4.4.10.1,
//! Switch-Key 4.4.10.5).
//!
//! The new key and its sequence number are written into the state before the key leaves the
//! host. Every device then receives it in an APS Transport-Key command secured with the
//! key-transport key of its own link key (a sleeping child of the coordinator at its next
//! poll), or once in a broadcast secured only by the current network key. After that, the
//! switch is recorded, announced with Switch-Key broadcasts under the current key (and one
//! copy for each sleeping child), and the coordinator switches: the new key becomes active
//! and the previous one is still accepted, with its own frame counters, from devices that
//! have not switched yet; each of them is sent the new key and the switch again under the
//! previous key. A restart that finds the recorded update distributes the key again, or
//! announces the switch again when it was recorded, and completes it.
use super::{
    Device, Engine, Generation, INDIRECT_EXPIRY_MS, KeyUpdate, Outcome, Output, Pending,
    PreviousKey, Purpose, RADIUS, routing::Sent,
};
use crate::{
    aps, mac, nwk,
    security::{self, Key},
};
use std::collections::{BTreeMap, VecDeque};

/// Devices sent the new key at once, and how often.
const KEY_BATCH: usize = 4;
const KEY_BATCH_MS: u64 = 100;
/// Once every device was sent the new key, the time it has to reach them before the switch.
pub const KEY_SWITCH_DELAY_MS: u64 = 10_000;
/// Switch-Key broadcasts, one second apart.
pub const SWITCH_BROADCASTS: u8 = 3;
const SWITCH_SPACING_MS: u64 = 1_000;
/// How long after the switch the previous key is still accepted from devices that missed it,
/// unless every device was heard under the new key sooner.
pub const KEY_GRACE_MS: u64 = 3_600_000;

/// A network key update in progress.
#[derive(Debug)]
pub(super) struct Rotation {
    /// Confirmed once the coordinator switched; none when a restart resumed the update.
    handle: Option<u32>,
    /// Devices still to be sent the new key.
    targets: VecDeque<u64>,
    /// When the next step is due.
    next: u64,
    /// Switch-Key announcements sent.
    announced: u8,
}
impl Rotation {
    /// Continue a recorded update after a restart.
    pub(super) fn resume(update: &KeyUpdate, devices: &[Device], now: u64) -> Self {
        Self {
            handle: None,
            targets: if update.switching {
                VecDeque::new()
            } else {
                devices.iter().map(|d| d.ieee).collect()
            },
            next: now,
            announced: 0,
        }
    }
    /// When the update has its next step, while it waits for time rather than for sleeping
    /// children to fetch their copies.
    pub(super) fn due(&self, now: u64) -> Option<u64> {
        (self.next > now).then_some(self.next)
    }
}

impl Engine {
    /// Start replacing the network key with `key`.
    pub(super) fn rotate_key(&mut self, key: Key, broadcast: bool, handle: u32) {
        let refused = if let Some(reason) = self.changing() {
            Some(reason)
        } else if self.state.previous_key.is_some() {
            Some("devices may still use the previous network key; try again later")
        } else if !self.persisted {
            Some("security counter reservation pending")
        } else if key == self.state.network.network_key || key == [0; 16] {
            Some("the new network key must differ from the current one")
        } else if !broadcast && !self.state.unaddressed.is_empty() {
            // Sent device by device, the key would miss every device whose address the network
            // has not learned yet, and the switch would leave them behind.
            Some("some devices' addresses are not known yet; distribute the key by broadcast")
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
        let sequence = self.state.network.key_sequence.wrapping_add(1);
        // The update is durable before the new key leaves the host.
        self.state.key_update = Some(KeyUpdate {
            key,
            sequence,
            switching: false,
            incoming: BTreeMap::new(),
        });
        self.persist();
        let mut rotation = Rotation {
            handle: Some(handle),
            targets: VecDeque::new(),
            next: self.now,
            announced: 0,
        };
        if broadcast {
            self.broadcast_new_key(key, sequence);
            // A Zigbee Direct Device never forwards a network key to its virtual devices
            // (Zigbee Direct 1.1, 9): each still receives its Basic Authorization Key under the
            // new key in a unicast (Zigbee PRO 2023 4.6.3.2.2.4), and the switch waits for them.
            rotation.targets = self
                .state
                .devices
                .iter()
                .filter(|d| d.virtual_device)
                .map(|d| d.ieee)
                .collect();
            if rotation.targets.is_empty() {
                rotation.next = self.now + KEY_SWITCH_DELAY_MS;
            }
        } else {
            rotation.targets = self.state.devices.iter().map(|d| d.ieee).collect();
        }
        self.rotation = Some(rotation);
        self.advance_rotation();
    }
    /// Send the next devices the new key, then announce the switch and switch.
    pub(super) fn advance_rotation(&mut self) {
        let Some(mut rotation) = self.rotation.take() else {
            return;
        };
        let Some(update) = self.state.key_update.clone() else {
            return;
        };
        if self.now < rotation.next {
            self.rotation = Some(rotation);
            return;
        }
        if !update.switching {
            if !rotation.targets.is_empty() {
                for _ in 0..KEY_BATCH {
                    let Some(ieee) = rotation.targets.pop_front() else {
                        break;
                    };
                    if !self.send_new_key(ieee, &update) {
                        // No counter could be used yet: try again with the next batch.
                        rotation.targets.push_front(ieee);
                        break;
                    }
                }
                rotation.next = self.now
                    + if rotation.targets.is_empty() {
                        KEY_SWITCH_DELAY_MS
                    } else {
                        KEY_BATCH_MS
                    };
                self.rotation = Some(rotation);
                return;
            }
            // Sleeping children fetch their copy first, or it expires.
            if self.notices_waiting() {
                self.rotation = Some(rotation);
                return;
            }
            // The switch is recorded before the first Switch-Key leaves.
            if let Some(update) = &mut self.state.key_update {
                update.switching = true;
            }
            self.persist();
        }
        if rotation.announced < SWITCH_BROADCASTS {
            self.announce_switch(update.sequence, rotation.announced == 0);
            rotation.announced += 1;
            rotation.next = self.now + SWITCH_SPACING_MS;
            self.rotation = Some(rotation);
            return;
        }
        if self.notices_waiting() {
            self.rotation = Some(rotation);
            return;
        }
        self.switch_key(rotation);
    }
    /// The new key for one device, under the key-transport key of its link key and the
    /// current network key. False when no frame counter could be used yet.
    fn send_new_key(&mut self, ieee: u64, update: &KeyUpdate) -> bool {
        let Some(device) = self.device(ieee).cloned() else {
            return true;
        };
        let Some(command) = self.network_key_command(&device, update.key, update.sequence) else {
            return false;
        };
        let mut header = self.nwk_header(device.short, false, true, RADIUS);
        header.destination_ieee = Some(ieee);
        if !device.child || device.rx_on() {
            return !matches!(
                self.unicast(header, &command, Purpose::Plain),
                Sent::Refused("security counter reservation pending")
            );
        }
        // A sleeping child fetches it at its next poll; the switch waits until it did or the
        // copy expired.
        let Some(frame) = self.nwk_frame_as_built(header, &command) else {
            return false;
        };
        let psdu = self
            .mac_frame(mac::Address::Short(device.short), frame, mac::Kind::Data)
            .encode();
        self.queue_pending(
            ieee,
            Pending {
                psdu,
                expires: self.now + INDIRECT_EXPIRY_MS,
                handle: None,
                key: None,
                address: Some(device.short),
                notice: true,
            },
        );
        true
    }
    /// An APS Transport-Key command carrying `key` to `device` under the device's link key (for
    /// a virtual device, the Basic Authorization Key derived from it).
    fn network_key_command(&mut self, device: &Device, key: Key, sequence: u8) -> Option<Vec<u8>> {
        let link = device.link_key.unwrap_or(self.state.network.tc_link_key);
        self.key_command(device, &link, &key, sequence)
    }
    /// The new key to every device at once: a Transport-Key broadcast protected only by the
    /// current network key (destination address all zero), with one copy for each sleeping
    /// child.
    fn broadcast_new_key(&mut self, key: Key, sequence: u8) {
        let command = aps::Frame {
            kind: aps::Kind::Command,
            delivery: aps::DELIVERY_BROADCAST,
            ack_request: false,
            destination_endpoint: None,
            group: None,
            cluster: 0,
            profile: 0,
            source_endpoint: 0,
            counter: self.next_aps(),
            payload: aps::transport_network_key(&key, sequence, 0, self.state.network.ieee),
        }
        .encode();
        let header = self.nwk_header(nwk::BROADCAST_ALL, false, true, RADIUS);
        if let Some(frame) = self.broadcast(header, &command, Purpose::Plain) {
            self.copy_to_sleepers(&frame, true);
        }
    }
    /// One Switch-Key broadcast under the current key; the first one also waits for every
    /// sleeping child.
    fn announce_switch(&mut self, sequence: u8, first: bool) {
        let command = aps::Frame {
            kind: aps::Kind::Command,
            delivery: aps::DELIVERY_BROADCAST,
            ack_request: false,
            destination_endpoint: None,
            group: None,
            cluster: 0,
            profile: 0,
            source_endpoint: 0,
            counter: self.next_aps(),
            payload: aps::switch_key(sequence),
        }
        .encode();
        let header = self.nwk_header(nwk::BROADCAST_ALL, false, true, RADIUS);
        if let Some(frame) = self.broadcast(header, &command, Purpose::Plain)
            && first
        {
            self.copy_to_sleepers(&frame, true);
        }
    }
    /// Make the distributed key the active one, durably; the previous key stays accepted.
    fn switch_key(&mut self, rotation: Rotation) {
        let Some(update) = self.state.key_update.take() else {
            return;
        };
        let network = &mut self.state.network;
        let previous = PreviousKey {
            key: network.network_key,
            sequence: network.key_sequence,
            incoming: std::mem::take(&mut self.state.incoming),
        };
        network.network_key = update.key;
        network.key_sequence = update.sequence;
        self.state.incoming = update.incoming;
        self.state.previous_key = Some(previous);
        self.strangers.clear();
        self.switched = self.state.incoming.keys().copied().collect();
        self.reminded.clear();
        self.key_grace = Some(self.now + KEY_GRACE_MS);
        self.persist();
        self.emit(Output::NetworkKey {
            sequence: update.sequence,
        });
        if let Some(handle) = rotation.handle {
            self.emit(Output::Confirm {
                handle,
                outcome: Outcome::Delivered,
            });
        }
        self.end_key_grace();
    }
    /// A joined device's frame under `generation`: after the switch, a device heard under
    /// the active key has switched, and one still using the previous key is sent the new key
    /// and the switch again, once, under the previous key.
    pub(super) fn key_heard(&mut self, source: u64, generation: Generation) {
        if self.state.previous_key.is_none() || self.device(source).is_none() {
            return;
        }
        match generation {
            Generation::Active => {
                self.switched.insert(source);
            }
            Generation::Previous if !self.reminded.contains(&source) => {
                self.reminded.insert(source);
                self.remind(source);
            }
            _ => {}
        }
    }
    fn remind(&mut self, ieee: u64) {
        let (Some(device), Some(previous)) =
            (self.device(ieee).cloned(), self.state.previous_key.clone())
        else {
            return;
        };
        let (key, sequence) = (
            self.state.network.network_key,
            self.state.network.key_sequence,
        );
        let Some(transport) = self.network_key_command(&device, key, sequence) else {
            return;
        };
        let link = device.link_key.unwrap_or(self.state.network.tc_link_key);
        let Some(counter) = self.next_counter() else {
            return;
        };
        let switch = aps::Frame {
            kind: aps::Kind::Command,
            delivery: aps::DELIVERY_UNICAST,
            ack_request: false,
            destination_endpoint: None,
            group: None,
            cluster: 0,
            profile: 0,
            source_endpoint: 0,
            counter: self.next_aps(),
            payload: aps::switch_key(sequence),
        }
        .encode_secured(
            &link,
            security::KEY_ID_DATA,
            counter,
            self.state.network.ieee,
        );
        for command in [transport, switch] {
            let mut header = self.nwk_header(device.short, false, true, RADIUS);
            header.destination_ieee = Some(ieee);
            self.unicast_with_key(header, &command, (previous.key, previous.sequence));
        }
    }
    /// Stop accepting the previous key once every device was heard under the active one, or
    /// its grace period passed.
    pub(super) fn end_key_grace(&mut self) {
        if self.state.previous_key.is_none() {
            return;
        }
        let expired = self.key_grace.is_none_or(|until| self.now >= until);
        // A virtual device's frames are secured by its Zigbee Direct Device, never by itself.
        let all = self
            .state
            .devices
            .iter()
            .filter(|d| !d.virtual_device)
            .all(|d| self.switched.contains(&d.ieee));
        if expired || all {
            self.state.previous_key = None;
            self.key_grace = None;
            self.switched.clear();
            self.reminded.clear();
            self.persist();
        }
    }
}
