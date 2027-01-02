//! Engine scenarios for Zigbee PRO 2023 joining: joiner TLVs that routers relay, Zigbee Direct
//! Virtual Devices, Network Commissioning Requests at the coordinator, and frames sent with an
//! alias.
use super::*;

/// The virtual device of the Zigbee Direct 1.1 Annex B.3 example.
const ZVD: u64 = 0x001f_ee00_0000_0001;
const ZVD_SHORT: u16 = 0x2001;
const NETWORK_KEY: security::Key = [0x5a; 16];

fn tlv(tag: u8, value: &[u8]) -> Vec<u8> {
    let mut out = vec![];
    crate::dlk::encode(tag, value, &mut out);
    out
}
/// The joiner TLVs a parent router relays: the joiner encapsulation with the key negotiation
/// methods, the fragmentation parameters and, where given, the capability extension.
fn joiner_tlvs(ieee: u64, capability: Option<u16>) -> Vec<u8> {
    let mut methods = vec![0x06, 0x02];
    methods.extend(ieee.to_le_bytes());
    let mut inner = tlv(crate::dlk::TLV_SUPPORTED_KEY_NEGOTIATION, &methods);
    inner.extend(tlv(crate::dlk::TLV_FRAGMENTATION, &[0, 0, 1, 0x52, 0]));
    if let Some(capability) = capability {
        inner.extend(tlv(
            crate::dlk::TLV_DEVICE_CAPABILITY_EXTENSION,
            &capability.to_le_bytes(),
        ));
    }
    tlv(crate::dlk::TLV_JOINER_ENCAPSULATION, &inner)
}
/// R1's APS Update Device for `joiner` with `tlvs` appended, secured with R1's link key (the
/// default Trust Center link key), in a NWK frame R1 sends the coordinator.
fn update_from_r1(joiner: (u16, u64), status: u8, tlvs: &[u8], counter: u32) -> Vec<u8> {
    let mut payload = vec![aps::CMD_UPDATE_DEVICE];
    payload.extend(joiner.1.to_le_bytes());
    payload.extend(joiner.0.to_le_bytes());
    payload.push(status);
    payload.extend_from_slice(tlvs);
    let command = aps::Frame {
        kind: aps::Kind::Command,
        delivery: aps::DELIVERY_UNICAST,
        ack_request: false,
        destination_endpoint: None,
        group: None,
        cluster: 0,
        profile: 0,
        source_endpoint: 0,
        counter: counter as u8,
        payload,
    }
    .encode_secured(&DEFAULT_TC_LINK_KEY, security::KEY_ID_DATA, counter, R1.1);
    let header = nwk::Header {
        command: false,
        discover_route: 1,
        ..command_header(R1, 0, true, 30)
    };
    nwk_from(
        mac::Address::Short(R1.0),
        mac::Address::Short(0),
        header,
        R1.1,
        counter,
        &command,
    )
}
/// Open an APS command secured under `link` with the key its key identifier names.
fn open_command(parsed: aps::Parsed, link: &security::Key) -> (u8, Vec<u8>) {
    let id = parsed.security.as_ref().map(|s| s.key_id);
    match id {
        Some(security::KEY_ID_TRANSPORT) => (
            security::KEY_ID_TRANSPORT,
            parsed
                .open(&security::key_transport_key(link), COORDINATOR)
                .unwrap()
                .0
                .payload,
        ),
        Some(security::KEY_ID_LOAD) => (
            security::KEY_ID_LOAD,
            parsed
                .open(&security::key_load_key(link), COORDINATOR)
                .unwrap()
                .0
                .payload,
        ),
        other => panic!("unexpected APS key identifier {other:?}"),
    }
}
/// The commands the coordinator tunnelled to `joiner` through R1: key identifier and payload.
fn tunnelled(outputs: &[Output], joiner: u64) -> Vec<(u8, Vec<u8>)> {
    transmits(outputs)
        .into_iter()
        .filter(|(_, f)| f.destination == mac::Address::Short(R1.0))
        .filter_map(|(_, f)| aps::parse(&decode_sent(&f).payload))
        .filter(|p| {
            p.frame.kind == aps::Kind::Command
                && p.frame.payload.first() == Some(&aps::CMD_TUNNEL)
                && p.frame.payload[1..9] == joiner.to_le_bytes()
        })
        .map(|p| {
            open_command(
                aps::parse(&p.frame.payload[9..]).unwrap(),
                &DEFAULT_TC_LINK_KEY,
            )
        })
        .collect()
}
/// A Transport-Key payload: command, key type, key, sequence number, destination, source.
fn transport(key_type: u8, key: &security::Key, sequence: u8, destination: u64) -> Vec<u8> {
    let mut out = vec![aps::CMD_TRANSPORT_KEY, key_type];
    out.extend(key);
    out.push(sequence);
    out.extend(destination.to_le_bytes());
    out.extend(COORDINATOR.to_le_bytes());
    out
}
fn virtual_devices_allowed() -> Engine {
    let mut engine = started_mesh_for_joining();
    engine.set_policy(Policy {
        virtual_devices: true,
        ..Policy::default()
    });
    engine.handle(1_100, Input::Request(Request::Admit { seconds: 60 }));
    drain(&mut engine);
    engine
}
fn started_mesh_for_joining() -> Engine {
    let mut engine = mesh();
    engine.handle(1_001, Input::Tick);
    drain(&mut engine);
    engine
}

#[test]
fn virtual_devices_receive_a_basic_authorization_key_and_never_the_network_key() {
    let mut engine = virtual_devices_allowed();
    // The Zigbee Direct Device R1 reports a virtual device joining through it.
    engine.handle(
        2_000,
        Input::Received {
            psdu: &update_from_r1(
                (ZVD_SHORT, ZVD),
                aps::UPDATE_UNSECURED_JOIN,
                &joiner_tlvs(ZVD, Some(1)),
                10,
            ),
            lqi: 200,
            rssi: None,
        },
    );
    let outputs = drain(&mut engine);
    let basic = security::basic_authorization_key(ZVD, &NETWORK_KEY);
    assert_eq!(
        tunnelled(&outputs, ZVD),
        [(
            security::KEY_ID_LOAD,
            transport(aps::KEY_TYPE_BASIC_AUTHORIZATION, &basic, 0, ZVD)
        )],
        "the basic key under the key-load key, and no network key"
    );
    let device = engine.device(ZVD).unwrap();
    assert!(device.virtual_device && !device.child && device.short == ZVD_SHORT);
    // The record is written before the key leaves.
    let written = outputs
        .iter()
        .position(|o| matches!(o, Output::Persist(s) if s.devices.iter().any(|d| d.ieee == ZVD && d.virtual_device)))
        .expect("the virtual device is written");
    let sent = outputs
        .iter()
        .position(|o| matches!(o, Output::Transmit { .. }))
        .unwrap();
    assert!(written < sent);

    // A Trust Center rejoin of the recorded virtual device, even without the TLVs, brings the
    // basic key again.
    engine.handle(
        2_100,
        Input::Received {
            psdu: &update_from_r1((ZVD_SHORT, ZVD), aps::UPDATE_TC_REJOIN, &[], 11),
            lqi: 200,
            rssi: None,
        },
    );
    assert_eq!(
        tunnelled(&drain(&mut engine), ZVD),
        [(
            security::KEY_ID_LOAD,
            transport(aps::KEY_TYPE_BASIC_AUTHORIZATION, &basic, 0, ZVD)
        )]
    );

    // An ordinary R23 joiner (no virtual device bit) receives the network key.
    let other = (0x2002, 0x0012_4b00_0000_00b2);
    engine.handle(
        2_200,
        Input::Received {
            psdu: &update_from_r1(
                other,
                aps::UPDATE_UNSECURED_JOIN,
                &joiner_tlvs(other.1, Some(0)),
                12,
            ),
            lqi: 200,
            rssi: None,
        },
    );
    assert_eq!(
        tunnelled(&drain(&mut engine), other.1),
        [(
            security::KEY_ID_TRANSPORT,
            transport(aps::KEY_TYPE_NETWORK, &NETWORK_KEY, 0, other.1)
        )]
    );
    assert!(!engine.device(other.1).unwrap().virtual_device);

    // Malformed joiner TLVs (an encapsulation inside the encapsulation) drop the update.
    let nested = tlv(
        crate::dlk::TLV_JOINER_ENCAPSULATION,
        &tlv(crate::dlk::TLV_JOINER_ENCAPSULATION, &[0]),
    );
    let third = (0x2003, 0x0012_4b00_0000_00b3);
    let dropped = engine.dropped;
    engine.handle(
        2_300,
        Input::Received {
            psdu: &update_from_r1(third, aps::UPDATE_UNSECURED_JOIN, &nested, 13),
            lqi: 200,
            rssi: None,
        },
    );
    assert!(transmits(&drain(&mut engine)).is_empty());
    assert!(engine.device(third.1).is_none());
    assert_eq!(engine.dropped, dropped + 1);
}

#[test]
fn virtual_devices_are_refused_when_the_policy_does_not_allow_them() {
    let mut engine = started_mesh_for_joining();
    engine.handle(1_100, Input::Request(Request::Admit { seconds: 60 }));
    drain(&mut engine);
    engine.handle(
        2_000,
        Input::Received {
            psdu: &update_from_r1(
                (ZVD_SHORT, ZVD),
                aps::UPDATE_UNSECURED_JOIN,
                &joiner_tlvs(ZVD, Some(1)),
                10,
            ),
            lqi: 200,
            rssi: None,
        },
    );
    let outputs = drain(&mut engine);
    assert!(engine.device(ZVD).is_none());
    assert!(tunnelled(&outputs, ZVD).is_empty());
    // The Trust Center tells the Zigbee Direct Device to drop it (APS Remove Device).
    let removals: Vec<Vec<u8>> = transmits(&outputs)
        .into_iter()
        .filter_map(|(_, f)| aps::parse(&decode_sent(&f).payload))
        .map(|p| p.open(&DEFAULT_TC_LINK_KEY, COORDINATOR).unwrap().0.payload)
        .collect();
    let mut remove = vec![aps::CMD_REMOVE_DEVICE];
    remove.extend(ZVD.to_le_bytes());
    assert_eq!(removals, [remove]);
}

/// A frame `source` sends the coordinator directly under network key `key` with sequence
/// number `sequence`.
fn under(source: (u16, u64), key: &security::Key, sequence: u8, counter: u32) -> Vec<u8> {
    let header = nwk::Header {
        command: false,
        discover_route: 1,
        ..command_header(source, 0, true, 30)
    };
    let nwk = nwk::encode(
        &header,
        Some(nwk::Auxiliary {
            counter,
            source: source.1,
            key_sequence: sequence,
        }),
        key,
        &aps::Frame {
            kind: aps::Kind::Data,
            delivery: aps::DELIVERY_UNICAST,
            ack_request: false,
            destination_endpoint: Some(1),
            group: None,
            cluster: 6,
            profile: 0x0104,
            source_endpoint: 1,
            counter: counter as u8,
            payload: vec![0x18, counter as u8, 0x0a, 0, 0, 0x10, 1],
        }
        .encode(),
    );
    mac_from_device(
        mac::Address::Short(source.0),
        mac::Address::Short(0),
        mac::Kind::Data,
        nwk,
    )
}
/// Transport-Key payloads the coordinator sent for `destination`, under `nwk_key`.
fn keys_for(outputs: &[Output], destination: u64, nwk_key: &security::Key) -> Vec<(u8, Vec<u8>)> {
    transmits(outputs)
        .into_iter()
        .filter_map(|(_, f)| nwk::decode(&f.payload, nwk_key, 0).ok())
        .filter_map(|d| aps::parse(&d.payload))
        .filter(|p| p.frame.kind == aps::Kind::Command && p.security.is_some())
        .map(|p| open_command(p, &DEFAULT_TC_LINK_KEY))
        .filter(|(_, payload)| {
            payload.first() == Some(&aps::CMD_TRANSPORT_KEY)
                && payload.get(19..27) == Some(&destination.to_le_bytes()[..])
        })
        .collect()
}

#[test]
fn network_key_updates_send_virtual_devices_a_basic_key_derived_from_the_new_key() {
    let mut engine = virtual_devices_allowed();
    engine.handle(
        2_000,
        Input::Received {
            psdu: &update_from_r1(
                (ZVD_SHORT, ZVD),
                aps::UPDATE_UNSECURED_JOIN,
                &joiner_tlvs(ZVD, Some(1)),
                10,
            ),
            lqi: 200,
            rssi: None,
        },
    );
    drain(&mut engine);
    let new = [0x77; 16];
    engine.handle(
        3_000,
        Input::Request(Request::RotateKey {
            key: new,
            broadcast: false,
            handle: 1,
        }),
    );
    let outputs = run_until(&mut engine, 3_500);
    let basic = security::basic_authorization_key(ZVD, &new);
    assert_eq!(
        keys_for(&outputs, ZVD, &NETWORK_KEY),
        [(
            security::KEY_ID_LOAD,
            transport(aps::KEY_TYPE_BASIC_AUTHORIZATION, &basic, 1, ZVD)
        )],
        "only the basic key derived from the new key"
    );
    assert_eq!(
        keys_for(&outputs, R1.1, &NETWORK_KEY),
        [(
            security::KEY_ID_TRANSPORT,
            transport(aps::KEY_TYPE_NETWORK, &new, 1, R1.1)
        )]
    );
    // After the switch (which waits for the sleeping child's copy of the first Switch-Key to
    // expire) the previous key ends once every other device was heard under the new one: the
    // virtual device's frames are secured by its Zigbee Direct Device.
    run_until(&mut engine, 30_000);
    assert_eq!(engine.state().network.network_key, new);
    assert!(engine.state().previous_key.is_some());
    for (index, device) in [R1, R2, FAR, SLEEPY].into_iter().enumerate() {
        engine.handle(
            31_000 + index as u64,
            Input::Received {
                psdu: &under(device, &new, 1, 50 + index as u32),
                lqi: 200,
                rssi: None,
            },
        );
    }
    drain(&mut engine);
    assert!(engine.state().previous_key.is_none());
}

#[test]
fn a_broadcast_key_update_still_sends_virtual_devices_their_basic_key_by_unicast() {
    let mut engine = virtual_devices_allowed();
    engine.handle(
        2_000,
        Input::Received {
            psdu: &update_from_r1(
                (ZVD_SHORT, ZVD),
                aps::UPDATE_UNSECURED_JOIN,
                &joiner_tlvs(ZVD, Some(1)),
                10,
            ),
            lqi: 200,
            rssi: None,
        },
    );
    drain(&mut engine);
    let new = [0x66; 16];
    engine.handle(
        3_000,
        Input::Request(Request::RotateKey {
            key: new,
            broadcast: true,
            handle: 1,
        }),
    );
    let outputs = drain(&mut engine);
    // One broadcast carries the network key to everyone else ...
    let broadcast = transmits(&outputs)
        .into_iter()
        .filter(|(_, f)| f.destination == mac::Address::Short(0xffff))
        .filter_map(|(_, f)| aps::parse(&decode_sent(&f).payload))
        .filter(|p| p.frame.kind == aps::Kind::Command && p.security.is_none())
        .map(|p| p.frame.payload)
        .collect::<Vec<_>>();
    assert_eq!(broadcast, [transport(aps::KEY_TYPE_NETWORK, &new, 1, 0)]);
    // ... and the virtual device its basic key alone, in a unicast through its Zigbee Direct
    // Device (which never forwards a network key to it).
    assert_eq!(
        keys_for(&outputs, ZVD, &NETWORK_KEY),
        [(
            security::KEY_ID_LOAD,
            transport(
                aps::KEY_TYPE_BASIC_AUTHORIZATION,
                &security::basic_authorization_key(ZVD, &new),
                1,
                ZVD
            )
        )]
    );
}

/// A Network Commissioning Request `ieee` sends the coordinator from `requested`, unsecured,
/// or secured under the network key with `counter`.
fn commissioning(
    ieee: u64,
    requested: u16,
    kind: u8,
    capability: u8,
    tlvs: &[u8],
    secured: Option<u32>,
) -> Vec<u8> {
    let mut payload = vec![nwk::CMD_COMMISSIONING_REQUEST, kind, capability];
    payload.extend_from_slice(tlvs);
    let mut header = command_header((requested, ieee), 0, secured.is_some(), 1);
    header.destination_ieee = Some(COORDINATOR);
    nwk_from(
        mac::Address::Short(requested),
        mac::Address::Short(0),
        header,
        ieee,
        secured.unwrap_or(0),
        &payload,
    )
}
/// The Network Commissioning Responses the coordinator sent: MAC destination, whether the
/// NWK frame was secured, assigned address and status.
fn responses(outputs: &[Output]) -> Vec<(mac::Address, bool, u16, u8)> {
    transmits(outputs)
        .into_iter()
        .filter_map(|(_, f)| {
            let decoded = nwk::decode(&f.payload, &NETWORK_KEY, 0).ok()?;
            (decoded.header.command
                && decoded.payload.first() == Some(&nwk::CMD_COMMISSIONING_RESPONSE))
            .then(|| {
                (
                    f.destination,
                    decoded.header.secure,
                    u16::from_le_bytes([decoded.payload[1], decoded.payload[2]]),
                    decoded.payload[3],
                )
            })
        })
        .collect()
}
/// Network keys the coordinator sent without NWK security, opened under the default key.
fn unsecured_keys(outputs: &[Output]) -> Vec<(mac::Address, Vec<u8>)> {
    transmits(outputs)
        .into_iter()
        .filter_map(|(_, f)| {
            let decoded = nwk::decode(&f.payload, &NETWORK_KEY, 0).ok()?;
            let parsed = aps::parse(&decoded.payload)?;
            (!decoded.header.secure && parsed.security.is_some())
                .then(|| (f.destination, open_command(parsed, &DEFAULT_TC_LINK_KEY).1))
        })
        .collect()
}

#[test]
fn network_commissioning_requests_join_and_rejoin_with_the_coordinator_as_parent() {
    let mut engine = started();
    let requested = 0x3456;
    // Pairing closed: an unknown device is refused, and keeps nothing.
    engine.handle(
        2_000,
        Input::Received {
            psdu: &commissioning(
                DEVICE,
                requested,
                nwk::COMMISSIONING_INITIAL_JOIN,
                ROUTER_CAPABILITY,
                &joiner_tlvs(DEVICE, None),
                None,
            ),
            lqi: 200,
            rssi: None,
        },
    );
    let outputs = drain(&mut engine);
    assert_eq!(
        responses(&outputs),
        [(mac::Address::Short(requested), false, 0xffff, 0x02)]
    );
    assert!(engine.device(DEVICE).is_none());
    assert!(unsecured_keys(&outputs).is_empty());

    // Open: admitted with the address it chose, then its network key under its link key.
    engine.handle(2_100, Input::Request(Request::PermitJoin { seconds: 60 }));
    drain(&mut engine);
    engine.handle(
        2_200,
        Input::Received {
            psdu: &commissioning(
                DEVICE,
                requested,
                nwk::COMMISSIONING_INITIAL_JOIN,
                ROUTER_CAPABILITY,
                &joiner_tlvs(DEVICE, None),
                None,
            ),
            lqi: 200,
            rssi: None,
        },
    );
    let outputs = drain(&mut engine);
    assert_eq!(
        responses(&outputs),
        [(mac::Address::Short(requested), false, requested, 0)]
    );
    assert_eq!(
        unsecured_keys(&outputs),
        [(
            mac::Address::Short(requested),
            transport(aps::KEY_TYPE_NETWORK, &NETWORK_KEY, 0, DEVICE)
        )]
    );
    let device = engine.device(DEVICE).unwrap();
    assert!(device.child && device.short == requested && !device.virtual_device);

    // Another device asking for that address is told to retry with a free one; nothing is
    // recorded until it does.
    let second = 0x0012_4b00_0000_0c02;
    engine.handle(
        2_300,
        Input::Received {
            psdu: &commissioning(
                second,
                requested,
                nwk::COMMISSIONING_INITIAL_JOIN,
                ROUTER_CAPABILITY,
                &[],
                None,
            ),
            lqi: 200,
            rssi: None,
        },
    );
    let outputs = drain(&mut engine);
    let [(destination, false, offered, status)] = responses(&outputs)[..] else {
        panic!("one unsecured response: {outputs:?}");
    };
    assert_eq!(
        (destination, status),
        (
            mac::Address::Short(requested),
            nwk::COMMISSIONING_ADDRESS_CONFLICT
        )
    );
    assert!(offered != requested && (1..0xfff8).contains(&offered));
    assert!(engine.device(second).is_none());
    assert!(unsecured_keys(&outputs).is_empty());
    engine.handle(
        2_400,
        Input::Received {
            psdu: &commissioning(
                second,
                offered,
                nwk::COMMISSIONING_INITIAL_JOIN,
                ROUTER_CAPABILITY,
                &[],
                None,
            ),
            lqi: 200,
            rssi: None,
        },
    );
    assert_eq!(
        responses(&drain(&mut engine)),
        [(mac::Address::Short(offered), false, offered, 0)]
    );
    assert_eq!(engine.device(second).map(|d| d.short), Some(offered));

    // A secured rejoin of the first device: a secured response and no key.
    engine.handle(
        2_500,
        Input::Received {
            psdu: &commissioning(
                DEVICE,
                requested,
                nwk::COMMISSIONING_REJOIN,
                ROUTER_CAPABILITY,
                &[],
                Some(7),
            ),
            lqi: 200,
            rssi: None,
        },
    );
    let outputs = drain(&mut engine);
    assert_eq!(
        responses(&outputs),
        [(mac::Address::Short(requested), true, requested, 0)]
    );
    assert!(unsecured_keys(&outputs).is_empty());

    // A secured initial join contradicts itself and is dropped.
    let dropped = engine.dropped;
    engine.handle(
        2_600,
        Input::Received {
            psdu: &commissioning(
                DEVICE,
                requested,
                nwk::COMMISSIONING_INITIAL_JOIN,
                ROUTER_CAPABILITY,
                &[],
                Some(8),
            ),
            lqi: 200,
            rssi: None,
        },
    );
    assert!(transmits(&drain(&mut engine)).is_empty());
    assert_eq!(engine.dropped, dropped + 1);
}

#[test]
fn a_sleeping_device_commissioned_at_the_coordinator_fetches_its_response_and_key() {
    let mut engine = started();
    engine.handle(2_000, Input::Request(Request::PermitJoin { seconds: 60 }));
    drain(&mut engine);
    let requested = 0x4567;
    engine.handle(
        2_100,
        Input::Received {
            psdu: &commissioning(
                DEVICE,
                requested,
                nwk::COMMISSIONING_INITIAL_JOIN,
                mac::CAP_ALLOCATE_ADDRESS,
                &joiner_tlvs(DEVICE, None),
                None,
            ),
            lqi: 200,
            rssi: None,
        },
    );
    let outputs = drain(&mut engine);
    assert!(
        transmits(&outputs).is_empty(),
        "the response waits for a poll"
    );
    assert!(outputs.contains(&Output::SourceMatch(SourceMatch::AddShort(requested))));
    engine.handle(
        2_200,
        Input::Received {
            psdu: &poll_from(requested),
            lqi: 200,
            rssi: None,
        },
    );
    assert_eq!(
        responses(&drain(&mut engine)),
        [(mac::Address::Short(requested), false, requested, 0)]
    );
    engine.handle(
        2_300,
        Input::Received {
            psdu: &poll_from(requested),
            lqi: 200,
            rssi: None,
        },
    );
    assert_eq!(
        unsecured_keys(&drain(&mut engine)),
        [(
            mac::Address::Short(requested),
            transport(aps::KEY_TYPE_NETWORK, &NETWORK_KEY, 0, DEVICE)
        )]
    );
    assert!(engine.device(DEVICE).is_some_and(|d| d.child && !d.rx_on()));
}

#[test]
fn frames_sent_with_an_alias_carry_its_address_sequence_number_and_aps_counter() {
    let mut engine = started_mesh_for_joining();
    let request = |handle: u32, destination: Destination, secured: bool, radius: Option<u8>| {
        Input::Request(Request::Data(DataRequest {
            handle,
            destination,
            profile: 0xa1e0,
            cluster: 0x0021,
            source_endpoint: 242,
            destination_endpoint: 242,
            payload: vec![0x11, 0x01, 0x00, 0x00],
            ack: false,
            secured,
            alias: Some(Alias {
                source: 0x4321,
                sequence: 0x37,
            }),
            radius,
        }))
    };
    engine.handle(
        2_000,
        request(1, Destination::Group(0x4321), false, Some(5)),
    );
    let outputs = drain(&mut engine);
    let sent = transmits(&outputs);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].1.destination, mac::Address::Short(0xffff));
    let decoded = decode_sent(&sent[0].1);
    let header = &decoded.header;
    assert_eq!(
        (
            header.source,
            header.sequence,
            header.radius,
            header.destination
        ),
        (0x4321, 0x37, 5, 0xfffd)
    );
    assert_eq!(header.source_ieee, None, "an alias has no IEEE address");
    assert!(header.secure);
    assert_eq!(decoded.auxiliary.unwrap().source, COORDINATOR);
    let frame = aps::parse(&decoded.payload).unwrap().frame;
    assert_eq!(
        (frame.delivery, frame.group, frame.counter),
        (aps::DELIVERY_GROUP, Some(0x4321), 0x37)
    );
    engine.handle(
        2_001,
        Input::TransmitDone {
            token: sent[0].0,
            acknowledged: true,
        },
    );
    assert_eq!(
        drain(&mut engine),
        [Output::Confirm {
            handle: 1,
            outcome: Outcome::Delivered
        }]
    );
    // An alias is for broadcasts and group frames without APS security, and the radius is
    // at least one hop.
    for (handle, destination, secured, radius) in [
        (2, Destination::Device(R1.0), false, None),
        (3, Destination::Broadcast(0xfffd), true, None),
        (4, Destination::Broadcast(0xfffd), false, Some(0)),
    ] {
        engine.handle(2_100, request(handle, destination, secured, radius));
        let outputs = drain(&mut engine);
        assert!(transmits(&outputs).is_empty());
        assert!(matches!(
            outputs[..],
            [Output::Confirm { handle: h, outcome: Outcome::Rejected(_) }] if h == handle
        ));
    }
}
