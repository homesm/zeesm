//! Zigbee PRO 2023 joining: the TLVs a joiner sends in a Network Commissioning Request (3.4.14)
//! and its parent router relays in the APS Update Device (4.4.11.2.5), the admission of Zigbee
//! Direct Virtual Devices (4.6.3.2.2.4; Zigbee Direct 1.1, 7.7.4.3), and the coordinator as
//! the parent of a device that joins or rejoins with a Network Commissioning Request.
//!
//! A Zigbee Direct Virtual Device (ZVD), such as a phone, reaches the network over Bluetooth
//! through a Zigbee Direct Device (ZDD) that acts as its parent router. The ZDD relays its
//! joiner TLVs, which mark it as a virtual device, in an Update Device; the Trust Center then
//! never sends it the network key but the Basic Authorization Key derived from it, under the
//! key-load key of the ZVD's link key, which the ZDD and the ZVD use to secure their Bluetooth
//! session. Network key updates send each ZVD the key derived from the new network key.
use super::{Device, Engine};
use crate::{
    aps, dlk, mac, nwk,
    security::{self, Key},
};

/// What a joiner tells the Trust Center about itself in its TLVs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Joiner {
    /// A Zigbee Direct Virtual Device: the Device Capability Extension TLV sets bit 0.
    pub(super) virtual_device: bool,
}

/// The joiner TLVs of an Update Device or a Network Commissioning Request. General TLV
/// processing (Annex I) applies to the message's TLVs and to those inside the Joiner
/// Encapsulation TLV, which may not hold another encapsulation TLV (I.4.9). `None` rejects the
/// message. A Device Capability Extension TLV marks a virtual device inside the encapsulation
/// or beside it: a device that says it is one never receives the network key.
pub(super) fn joiner(tlvs: &[u8]) -> Option<Joiner> {
    let outer = dlk::parse(tlvs)?;
    let inner = match dlk::find(&outer, dlk::TLV_JOINER_ENCAPSULATION) {
        Some(value) => dlk::parse(value)?,
        None => vec![],
    };
    if inner.iter().any(|t| {
        matches!(
            t.tag,
            dlk::TLV_JOINER_ENCAPSULATION | dlk::TLV_BEACON_APPENDIX_ENCAPSULATION
        )
    }) {
        return None;
    }
    let virtual_device = [&outer, &inner].into_iter().any(|tlvs| {
        dlk::find(tlvs, dlk::TLV_DEVICE_CAPABILITY_EXTENSION)
            .is_some_and(|v| u16::from_le_bytes([v[0], v[1]]) & dlk::CAPABILITY_VIRTUAL_DEVICE != 0)
    });
    Some(Joiner { virtual_device })
}

impl Engine {
    /// The APS Transport-Key command `device` receives under its link key `link`: the network
    /// key `key` with its sequence number, secured with the key-transport key; for a Zigbee
    /// Direct Virtual Device, the Basic Authorization Key derived from it, secured with the
    /// key-load key (4.6.3.2.2.4). `None` while no frame counter is reserved.
    pub(super) fn key_command(
        &mut self,
        device: &Device,
        link: &Key,
        key: &Key,
        sequence: u8,
    ) -> Option<Vec<u8>> {
        let coordinator = self.state.network.ieee;
        let counter = self.next_counter()?;
        let (payload, protection, key_id) = if device.virtual_device {
            (
                aps::transport_basic_authorization_key(
                    &security::basic_authorization_key(device.ieee, key),
                    sequence,
                    device.ieee,
                    coordinator,
                ),
                security::key_load_key(link),
                security::KEY_ID_LOAD,
            )
        } else {
            (
                aps::transport_network_key(key, sequence, device.ieee, coordinator),
                security::key_transport_key(link),
                security::KEY_ID_TRANSPORT,
            )
        };
        Some(
            aps::Frame {
                kind: aps::Kind::Command,
                delivery: aps::DELIVERY_UNICAST,
                ack_request: false,
                destination_endpoint: None,
                group: None,
                cluster: 0,
                profile: 0,
                source_endpoint: 0,
                counter: self.next_aps(),
                payload,
            }
            .encode_secured(&protection, key_id, counter, coordinator),
        )
    }

    /// A Network Commissioning Request for the coordinator as the device's parent (3.4.14),
    /// `secured` when it came under the network key. An initial join follows the association
    /// rules and a rejoin the rejoin rules; the device keeps the address it chose unless another
    /// device holds it, in which case the response names a free one with status 0xF0 and the
    /// device asks again (3.6.1.10.3). The response travels with the request's security; after
    /// an unsecured request an admitted device receives its key under its link key.
    pub(super) fn commissioning_request(
        &mut self,
        header: &nwk::Header,
        payload: &[u8],
        secured: bool,
    ) {
        let (Some(ieee), Some(&kind), Some(&capability)) =
            (header.source_ieee, payload.get(1), payload.get(2))
        else {
            self.dropped += 1;
            return;
        };
        let requested = header.source;
        let Some(joiner) = joiner(&payload[3..]) else {
            self.dropped += 1;
            return;
        };
        if ieee == self.state.network.ieee
            || [0, u64::MAX].contains(&ieee)
            || !(1..0xfff8).contains(&requested)
        {
            self.dropped += 1;
            return;
        }
        let known = self.device(ieee).cloned();
        let virtual_device =
            joiner.virtual_device || known.as_ref().is_some_and(|d| d.virtual_device);
        let open = self.permit_until.is_some() || self.admit_until.is_some();
        let allowed = match (kind, &known) {
            // An initial join is unsecured; like an association, a known device may return.
            (nwk::COMMISSIONING_INITIAL_JOIN, _) if secured => {
                self.dropped += 1;
                return;
            }
            (nwk::COMMISSIONING_INITIAL_JOIN, Some(_)) => true,
            (nwk::COMMISSIONING_INITIAL_JOIN, None) => {
                self.permit_until.is_some() && self.admits_new(ieee)
            }
            (nwk::COMMISSIONING_REJOIN, Some(device)) => {
                secured || device.link_key.is_some() || open || self.policy.unsecured_rejoins
            }
            (nwk::COMMISSIONING_REJOIN, None) => open && self.admits_new(ieee),
            _ => {
                self.dropped += 1;
                return;
            }
        } && (!virtual_device || self.policy.virtual_devices);
        let router = capability & mac::CAP_DEVICE_TYPE_FFD != 0;
        let place = router
            || known.as_ref().is_some_and(|d| d.child && !d.router())
            || self.end_device_children() < self.limits.direct_children;
        let capacity = known.is_some() || self.state.devices.len() < self.limits.devices;
        let taken = self
            .device_by_short(requested)
            .is_some_and(|d| d.ieee != ieee);
        let (address, status) = if !allowed {
            (0xffff, 0x02)
        } else if !place || !capacity {
            (0xffff, 0x01)
        } else if taken {
            (self.allocate(ieee), nwk::COMMISSIONING_ADDRESS_CONFLICT)
        } else {
            (requested, 0)
        };
        if status == 0 {
            self.attach_commissioned(ieee, requested, capability, kind, secured, virtual_device);
        }
        let mut response = self.nwk_header(requested, true, secured, 1);
        response.discover_route = 0;
        response.destination_ieee = Some(ieee);
        let mut body = vec![nwk::CMD_COMMISSIONING_RESPONSE];
        body.extend(address.to_le_bytes());
        body.push(status);
        let Some(frame) = self.nwk_frame_as_built(response, &body) else {
            return;
        };
        let mac = self.mac_frame(mac::Address::Short(requested), frame, mac::Kind::Data);
        // After an unsecured request the device needs its key, under its own link key.
        let link = self
            .device(ieee)
            .and_then(|d| d.link_key)
            .unwrap_or(self.state.network.tc_link_key);
        let key = (status == 0 && !secured).then_some((ieee, link));
        if capability & mac::CAP_RX_ON_WHEN_IDLE != 0 {
            self.transmit(mac.encode(), super::Purpose::Plain);
            if let Some((ieee, link)) = key {
                self.transport_key(ieee, &link);
            }
        } else {
            self.queue_indirect(ieee, Some(requested), mac.encode(), None, key);
        }
    }
    /// Record a device the coordinator accepted as its child through a Network Commissioning
    /// Request at `short`.
    fn attach_commissioned(
        &mut self,
        ieee: u64,
        short: u16,
        capability: u8,
        kind: u8,
        secured: bool,
        virtual_device: bool,
    ) {
        if !secured {
            // Without the network key the device starts its frame and APS counters again.
            self.restart_counter(ieee);
            self.duplicates.retain(|d| d.0 != short);
        }
        // An initial join uses the key derived from the device's install code while pairing
        // holds it, as an association does.
        let install_key = (kind == nwk::COMMISSIONING_INITIAL_JOIN)
            .then(|| self.install_keys.get(&ieee).copied())
            .flatten();
        if self.device(ieee).is_some() {
            self.readdress(ieee, short);
            if let Some(device) = self.state.devices.iter_mut().find(|d| d.ieee == ieee) {
                device.capability = capability;
                device.child = true;
                device.timeout = None;
                device.virtual_device = virtual_device;
                if install_key.is_some() {
                    device.link_key = install_key;
                    device.negotiated = false;
                    device.token = None;
                }
            }
        } else {
            self.state.devices.push(Device {
                ieee,
                short,
                capability,
                link_key: install_key,
                negotiated: false,
                token: None,
                child: true,
                timeout: None,
                virtual_device,
            });
            // A secured rejoin keeps the counter heard before the device was joined.
            if secured && let Some(counter) = self.strangers.remove(&ieee) {
                self.state.incoming.insert(ieee, counter);
            }
        }
        // A direct child needs no router.
        self.routes.remove(&short);
        self.source_routes.remove(&short);
        self.persist();
        self.keep_alive(ieee);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tlv(tag: u8, value: &[u8]) -> Vec<u8> {
        let mut out = vec![];
        dlk::encode(tag, value, &mut out);
        out
    }

    #[test]
    fn joiner_tlvs_name_virtual_devices_and_malformed_ones_are_refused() {
        // Supported key negotiation methods, fragmentation parameters and the capability
        // extension with the virtual device bit, inside the joiner encapsulation.
        let mut inner = tlv(
            dlk::TLV_SUPPORTED_KEY_NEGOTIATION,
            &[0x06, 0x02, 1, 2, 3, 4, 5, 6, 7, 8],
        );
        inner.extend(tlv(dlk::TLV_FRAGMENTATION, &[0x34, 0x12, 1, 0x52, 0]));
        inner.extend(tlv(dlk::TLV_DEVICE_CAPABILITY_EXTENSION, &[0x01, 0x00]));
        let message = tlv(dlk::TLV_JOINER_ENCAPSULATION, &inner);
        assert_eq!(
            joiner(&message),
            Some(Joiner {
                virtual_device: true
            })
        );
        // Without the bit, or without the TLV, an ordinary joiner.
        let mut plain = tlv(dlk::TLV_FRAGMENTATION, &[0x34, 0x12, 1, 0x52, 0]);
        plain.extend(tlv(dlk::TLV_DEVICE_CAPABILITY_EXTENSION, &[0x02, 0x00]));
        assert_eq!(
            joiner(&tlv(dlk::TLV_JOINER_ENCAPSULATION, &plain)),
            Some(Joiner::default())
        );
        assert_eq!(joiner(&[]), Some(Joiner::default()));
        // Beside the encapsulation the bit counts too: such a device never gets the key.
        let beside = tlv(dlk::TLV_DEVICE_CAPABILITY_EXTENSION, &[0x01, 0x00]);
        assert_eq!(
            joiner(&beside),
            Some(Joiner {
                virtual_device: true
            })
        );
        // A nested encapsulation, a truncated TLV and a capability extension shorter than
        // its two bytes reject the message.
        let nested = tlv(
            dlk::TLV_JOINER_ENCAPSULATION,
            &tlv(dlk::TLV_JOINER_ENCAPSULATION, &[0]),
        );
        assert_eq!(joiner(&nested), None);
        assert_eq!(joiner(&message[..message.len() - 1]), None);
        assert_eq!(
            joiner(&tlv(
                dlk::TLV_JOINER_ENCAPSULATION,
                &tlv(dlk::TLV_DEVICE_CAPABILITY_EXTENSION, &[0x01])
            )),
            None
        );
    }
}
