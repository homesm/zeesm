//! ZigbeeHostStack: an original, I/O-independent Zigbee coordinator and Trust Center for
//! IEEE 802.15.4 radio co-processors (RCPs) speaking Spinel.
//!
//! The crate owns frame codecs, security and the per-network engine. Callers supply I/O,
//! time and durable storage. See `docs/host-stack.md` in the zeesm repository for the
//! design, resource contracts and the validation that remains pending.
#![forbid(unsafe_code)]

pub mod aps;
pub mod dlk;
pub mod engine;
pub mod gp;
pub mod hdlc;
pub mod mac;
pub mod nwk;
pub mod rcp;
pub mod security;
pub mod spinel;

pub use engine::{
    Alias, CHILD_QUEUE_FULL, ChannelChange, DataRequest, Destination, Device, Engine, Indication,
    Input, KeyUpdate, Limits, MAX_TRANSFER, NO_ROUTE, Network, Outcome, Output, PanChange, Policy,
    PreviousKey, Request, SourceMatch, State, Unaddressed,
};

#[cfg(test)]
mod tests;
