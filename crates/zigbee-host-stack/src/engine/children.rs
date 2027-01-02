//! End-device timeouts of the coordinator's children (Zigbee PRO 3.4.11, 3.4.12, 3.6.10).
//!
//! Each end-device child negotiates its timeout with an End Device Timeout Request; one that
//! never does gets nwkEndDeviceTimeoutDefault. A MAC data poll or any frame the child sends
//! the coordinator directly keeps it alive; a child silent for its whole timeout is aged out:
//! it is no longer the coordinator's child, its queued frames are dropped with their source
//! match entry, and the Trust Center keeps its record so it can rejoin. An aged-out end device
//! that polls again is told to leave and rejoin.
use super::{Engine, Outcome, Output, Purpose};
use crate::{mac, nwk};

impl Engine {
    /// An end-device child was heard: its timeout starts again.
    pub(super) fn keep_alive(&mut self, ieee: u64) {
        let Some(device) = self
            .device(ieee)
            .filter(|d| d.child && !d.router())
            .cloned()
        else {
            return;
        };
        let timeout = nwk::timeout_ms(device.timeout.unwrap_or(nwk::TIMEOUT_DEFAULT));
        self.child_deadlines.insert(ieee, self.now + timeout);
    }
    /// End Device Timeout Request from a child (3.4.11): a valid timeout is kept with the
    /// child's record and answered with success and the keepalive the coordinator takes, an
    /// invalid one with INCORRECT_VALUE. Requests from devices that are not the coordinator's
    /// end-device children, or that did not come from them directly, are ignored.
    pub(super) fn timeout_request(
        &mut self,
        header: &nwk::Header,
        payload: &[u8],
        ieee: u64,
        neighbor: u16,
    ) {
        let Some(device) = self.device(ieee).cloned() else {
            return;
        };
        if !device.child || device.router() || header.source != neighbor {
            return;
        }
        let status = match (payload.get(1), payload.get(2)) {
            (Some(&requested), Some(&0)) if requested <= nwk::TIMEOUT_MAX => {
                if device.timeout != Some(requested)
                    && let Some(child) = self.state.devices.iter_mut().find(|d| d.ieee == ieee)
                {
                    child.timeout = Some(requested);
                    self.persist();
                }
                self.keep_alive(ieee);
                nwk::TIMEOUT_SUCCESS
            }
            _ => nwk::TIMEOUT_INCORRECT_VALUE,
        };
        let header = self.nwk_header(device.short, true, true, 1);
        self.unicast(
            header,
            &[
                nwk::CMD_END_DEVICE_TIMEOUT_RESPONSE,
                status,
                nwk::PARENT_MAC_DATA_POLL_KEEPALIVE,
            ],
            Purpose::Plain,
        );
    }
    /// Age out every end-device child whose timeout passed.
    pub(super) fn age_children(&mut self) {
        let now = self.now;
        let expired: Vec<u64> = self
            .child_deadlines
            .iter()
            .filter(|(_, deadline)| **deadline <= now)
            .map(|(ieee, _)| *ieee)
            .collect();
        for ieee in expired {
            self.age_out(ieee);
        }
    }
    fn age_out(&mut self, ieee: u64) {
        self.child_deadlines.remove(&ieee);
        let Some(device) = self.state.devices.iter_mut().find(|d| d.ieee == ieee) else {
            return;
        };
        if !device.child {
            return;
        }
        device.child = false;
        device.timeout = None;
        let short = device.short;
        self.persist();
        // Frames queued for it will not be fetched: their requests are uncertain.
        if let Some(queue) = self.indirect.remove(&ieee) {
            for handle in queue.into_iter().filter_map(|p| p.handle) {
                self.emit(Output::Confirm {
                    handle,
                    outcome: Outcome::Uncertain,
                });
            }
        }
        self.release_source_match(ieee);
        self.neighbors.remove(&short);
        self.emit(Output::ChildAged { ieee, short });
    }
    /// A data poll from `ieee` (MAC source `from`): a keepalive from a child. An end device
    /// that is no longer the coordinator's child but still polls it gets a leave request with
    /// rejoin, queued for its next poll (3.6.10.4). Returns whether the poll can take a
    /// queued frame now.
    pub(super) fn polled_by(&mut self, ieee: u64, from: mac::Address) -> bool {
        let Some(device) = self.device(ieee).cloned() else {
            return true;
        };
        if device.child || device.router() {
            self.keep_alive(ieee);
            return true;
        }
        let mac::Address::Short(short) = from else {
            return true;
        };
        if short != device.short || self.indirect.contains_key(&ieee) {
            return true;
        }
        let mut header = self.nwk_header(short, true, true, 1);
        header.discover_route = 0;
        header.destination_ieee = Some(ieee);
        let Some(frame) = self.nwk_frame_as_built(
            header,
            &[nwk::CMD_LEAVE, nwk::LEAVE_REQUEST | nwk::LEAVE_REJOIN],
        ) else {
            return true;
        };
        let psdu = self
            .mac_frame(mac::Address::Short(short), frame, mac::Kind::Data)
            .encode();
        self.queue_indirect(ieee, Some(short), psdu, None, None);
        false
    }
}
