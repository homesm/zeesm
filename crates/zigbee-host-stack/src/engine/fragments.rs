//! APS fragmentation (Zigbee PRO 2.2.8.4.5) with a window of one block: each block of a
//! fragmented transfer is acknowledged before the next one is sent, and the coordinator
//! acknowledges each block it receives. All blocks of a transfer share its APS counter; the
//! first block carries the number of blocks. Contexts in both directions are bounded in
//! number and bytes, and incomplete ones expire.
use super::{Engine, Outcome, Output, Purpose, RADIUS, Sent, routing::DISCOVERY_WAIT_MS};
use crate::{
    aps::{self, Extended, FRAGMENT_FIRST, FRAGMENT_LATER},
    security,
};

/// The largest application payload one transfer carries, in either direction; the node
/// descriptor advertises it as the coordinator's largest incoming and outgoing transfer.
pub const MAX_TRANSFER: usize = 1024;
/// Fragmented transfers being sent, and being received, at once.
pub const TRANSFERS: usize = 8;
pub const REASSEMBLIES: usize = 8;
/// An incomplete incoming transfer is dropped when no block arrived for this long.
const REASSEMBLY_MS: u64 = 10_000;
/// The extended header of a block: extended frame control and block number.
const BLOCK_HEADER: usize = 2;
/// The smallest block a route leaves room for; a route with less room refuses the transfer.
const MIN_BLOCK: usize = 16;

/// An outgoing fragmented transfer.
#[derive(Debug)]
pub(super) struct Transfer {
    handle: u32,
    destination: u16,
    counter: u8,
    cluster: u16,
    profile: u16,
    source_endpoint: u8,
    destination_endpoint: u8,
    secured: bool,
    payload: Vec<u8>,
    block_size: usize,
    blocks: u8,
    /// The block waiting for its acknowledgement.
    next: u8,
    retries: u8,
    pub(super) deadline: u64,
}
impl Transfer {
    fn block(&self, number: u8) -> &[u8] {
        let start = usize::from(number) * self.block_size;
        &self.payload[start..(start + self.block_size).min(self.payload.len())]
    }
}

/// An incoming fragmented transfer.
#[derive(Debug)]
pub(super) struct Reassembly {
    source: u16,
    counter: u8,
    blocks: Vec<Option<Vec<u8>>>,
    bytes: usize,
    /// Every block so far arrived with APS security.
    secured: bool,
    pub(super) expires: u64,
}

impl Engine {
    /// Send `data` (an acknowledged unicast) in blocks that fit `room` bytes of APS payload
    /// on the way to `destination`.
    pub(super) fn send_fragmented(
        &mut self,
        data: super::DataRequest,
        destination: u16,
        room: usize,
    ) {
        let block_size = room.saturating_sub(BLOCK_HEADER);
        let blocks = data.payload.len().div_ceil(block_size.max(1));
        let refused = if self.device_by_short(destination).is_none() {
            Some("unknown destination")
        } else if block_size < MIN_BLOCK || blocks > usize::from(u8::MAX) {
            Some("the route leaves no room for fragmented blocks")
        } else if self.transfers.len() >= TRANSFERS {
            Some("too many fragmented transfers")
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
        let counter = self.next_aps();
        self.transfers.push(Transfer {
            handle: data.handle,
            destination,
            counter,
            cluster: data.cluster,
            profile: data.profile,
            source_endpoint: data.source_endpoint,
            destination_endpoint: data.destination_endpoint,
            secured: data.secured,
            payload: data.payload,
            block_size,
            blocks: blocks as u8,
            next: 0,
            retries: 0,
            deadline: self.now,
        });
        let index = self.transfers.len() - 1;
        self.send_block(index);
    }
    /// Send the block the transfer at `index` waits on; a failure ends the transfer.
    fn send_block(&mut self, index: usize) {
        let transfer = &self.transfers[index];
        let number = transfer.next;
        let destination = transfer.destination;
        let extended = Extended {
            fragmentation: if number == 0 {
                FRAGMENT_FIRST
            } else {
                FRAGMENT_LATER
            },
            block: if number == 0 { transfer.blocks } else { number },
            ack_bitfield: None,
        };
        let frame = aps::Frame {
            kind: aps::Kind::Data,
            delivery: aps::DELIVERY_UNICAST,
            ack_request: true,
            destination_endpoint: Some(transfer.destination_endpoint),
            group: None,
            cluster: transfer.cluster,
            profile: transfer.profile,
            source_endpoint: transfer.source_endpoint,
            counter: transfer.counter,
            payload: transfer.block(number).to_vec(),
        };
        let encoded = if transfer.secured {
            let key = self
                .device_by_short(destination)
                .map(|d| d.link_key.unwrap_or(self.state.network.tc_link_key));
            match (key, self.next_counter()) {
                (Some(key), Some(counter)) => Some(frame.encode_secured_with(
                    Some(extended),
                    &key,
                    security::KEY_ID_DATA,
                    counter,
                    self.state.network.ieee,
                )),
                _ => None,
            }
        } else {
            Some(frame.encode_with(Some(extended)))
        };
        let wait = self.ack_wait(destination);
        let sent = match encoded {
            Some(encoded) => {
                let header = self.nwk_header(destination, false, true, RADIUS);
                self.unicast(header, &encoded, Purpose::Plain)
            }
            None => Sent::Refused("security counter reservation pending"),
        };
        let transfer = &mut self.transfers[index];
        transfer.deadline = self.now
            + wait
            + if sent == Sent::Waiting {
                DISCOVERY_WAIT_MS
            } else {
                0
            };
        if let Sent::Refused(reason) = sent {
            let transfer = self.transfers.remove(index);
            // Nothing of a transfer refused at its first block left the host.
            let outcome = if number == 0 && transfer.retries == 0 {
                Outcome::Rejected(reason)
            } else {
                Outcome::Uncertain
            };
            self.emit(Output::Confirm {
                handle: transfer.handle,
                outcome,
            });
        }
    }
    /// An acknowledgement of blocks of an outgoing transfer: the block waited on arrived, so
    /// the next one follows, or the transfer is delivered.
    pub(super) fn fragment_acknowledged(
        &mut self,
        source: u16,
        ack: &aps::Frame,
        extended: Extended,
    ) {
        let Some(index) = self.transfers.iter().position(|t| {
            t.destination == source
                && t.counter == ack.counter
                && t.cluster == ack.cluster
                && t.profile == ack.profile
                && t.destination_endpoint == ack.source_endpoint
        }) else {
            return;
        };
        let transfer = &mut self.transfers[index];
        // Bit i acknowledges block `block + i`; bits for blocks the transfer does not have
        // are ignored.
        let bits = extended.ack_bitfield.unwrap_or(0);
        let acknowledged = transfer.next >= extended.block
            && transfer.next - extended.block < 8
            && bits & (1 << (transfer.next - extended.block)) != 0;
        if !acknowledged {
            return;
        }
        transfer.next += 1;
        transfer.retries = 0;
        if transfer.next >= transfer.blocks {
            let transfer = self.transfers.remove(index);
            self.emit(Output::Confirm {
                handle: transfer.handle,
                outcome: Outcome::Delivered,
            });
            return;
        }
        self.send_block(index);
    }
    /// Repeat blocks whose acknowledgement did not come in time, then give up.
    pub(super) fn advance_transfers(&mut self) {
        let now = self.now;
        let mut index = 0;
        while index < self.transfers.len() {
            let transfer = &mut self.transfers[index];
            if transfer.deadline > now {
                index += 1;
                continue;
            }
            if transfer.retries < super::APS_RETRIES {
                transfer.retries += 1;
                let before = self.transfers.len();
                self.send_block(index);
                if self.transfers.len() == before {
                    index += 1;
                }
            } else {
                let transfer = self.transfers.remove(index);
                self.emit(Output::Confirm {
                    handle: transfer.handle,
                    outcome: Outcome::Uncertain,
                });
            }
        }
    }

    /// A block of an incoming fragmented transfer: kept, acknowledged, and once every block
    /// arrived delivered as one frame. A first block opens a context while fewer than
    /// [`REASSEMBLIES`] are open; blocks without one, beyond the transfer's block count or
    /// [`MAX_TRANSFER`] bytes are dropped unacknowledged.
    pub(super) fn fragment_received(
        &mut self,
        source: u16,
        source_ieee: Option<u64>,
        frame: aps::Frame,
        extended: Extended,
        secured: bool,
        lqi: u8,
    ) {
        let number = match extended.fragmentation {
            FRAGMENT_FIRST => 0,
            _ => extended.block,
        };
        let acknowledge = Extended {
            fragmentation: extended.fragmentation,
            block: number,
            ack_bitfield: Some(1),
        };
        // A block of a transfer delivered recently: the sender missed the acknowledgement.
        if self.duplicate(source, frame.counter) {
            self.aps_ack(source, &frame, Some(acknowledge));
            return;
        }
        let now = self.now;
        let found = self
            .reassemblies
            .iter()
            .position(|r| r.source == source && r.counter == frame.counter);
        let index = match (found, extended.fragmentation) {
            (Some(index), _) => index,
            (None, FRAGMENT_FIRST)
                if extended.block >= 2 && self.reassemblies.len() < REASSEMBLIES =>
            {
                self.reassemblies.push(Reassembly {
                    source,
                    counter: frame.counter,
                    blocks: vec![None; usize::from(extended.block)],
                    bytes: 0,
                    secured,
                    expires: now + REASSEMBLY_MS,
                });
                self.reassemblies.len() - 1
            }
            _ => {
                self.dropped += 1;
                return;
            }
        };
        let context = &mut self.reassemblies[index];
        let Some(slot) = context.blocks.get_mut(usize::from(number)) else {
            self.dropped += 1;
            return;
        };
        if slot.is_none() {
            if context.bytes + frame.payload.len() > MAX_TRANSFER {
                // A transfer beyond the advertised limit is abandoned, not truncated.
                self.reassemblies.remove(index);
                self.dropped += 1;
                return;
            }
            context.bytes += frame.payload.len();
            context.secured &= secured;
            *slot = Some(frame.payload.clone());
        }
        context.expires = now + REASSEMBLY_MS;
        self.aps_ack(source, &frame, Some(acknowledge));
        if self.reassemblies[index].blocks.iter().any(Option::is_none) {
            return;
        }
        let context = self.reassemblies.remove(index);
        if self.duplicates.len() >= super::DUPLICATE_ENTRIES {
            self.dropped += 1;
            return;
        }
        self.duplicates
            .push_back((source, frame.counter, now + super::DUPLICATE_MS));
        let secured = context.secured;
        let payload = context.blocks.into_iter().flatten().flatten().collect();
        self.deliver(
            false,
            source,
            source_ieee,
            aps::Frame { payload, ..frame },
            secured,
            lqi,
        );
    }
    /// Drop incoming transfers whose next block did not come in time.
    pub(super) fn expire_reassemblies(&mut self) {
        let now = self.now;
        let before = self.reassemblies.len();
        self.reassemblies.retain(|r| r.expires > now);
        self.dropped += (before - self.reassemblies.len()) as u64;
    }
}
