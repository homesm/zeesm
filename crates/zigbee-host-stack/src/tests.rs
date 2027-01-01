//! Engine scenarios driven by a device built from this crate's codecs. Interoperability
//! with independently written peers is covered by the zeesm RCP emulator tests.
use crate::{
    aps,
    engine::*,
    mac, nwk,
    security::{self, DEFAULT_TC_LINK_KEY},
};

const COORDINATOR: u64 = 0x0012_4b00_0000_0001;
const DEVICE: u64 = 0x0012_4b00_aabb_ccdd;
const PAN: u16 = 0x1a62;

fn network() -> Network {
    Network {
        ieee: COORDINATOR,
        channel: 15,
        pan_id: PAN,
        extended_pan_id: 0xdddd_dddd_dddd_dddd,
        network_key: [0x5a; 16],
        key_sequence: 0,
        tc_link_key: DEFAULT_TC_LINK_KEY,
        update_id: 0,
    }
}
fn state() -> State {
    State {
        network: network(),
        counter_reserved: 0,
        aps_next: 0,
        devices: vec![],
        unaddressed: vec![],
        incoming: Default::default(),
        aps_incoming: Default::default(),
        channel_change: None,
        pan_change: None,
        key_update: None,
        previous_key: None,
        running: false,
    }
}
fn drain(engine: &mut Engine) -> Vec<Output> {
    std::iter::from_fn(|| engine.poll()).collect()
}
fn transmits(outputs: &[Output]) -> Vec<(u32, mac::Frame)> {
    outputs
        .iter()
        .filter_map(|o| match o {
            Output::Transmit { token, psdu } => Some((*token, mac::Frame::decode(psdu).unwrap())),
            _ => None,
        })
        .collect()
}
fn started() -> Engine {
    let mut engine = Engine::new(state(), Limits::default(), 1_000, 7);
    let outputs = drain(&mut engine);
    assert!(matches!(&outputs[..], [Output::Persist(s)] if s.counter_reserved == COUNTER_BLOCK));
    engine.handle(1_000, Input::Persisted);
    engine
}
fn mac_from_device(
    source: mac::Address,
    destination: mac::Address,
    kind: mac::Kind,
    payload: Vec<u8>,
) -> Vec<u8> {
    mac::Frame {
        kind,
        pending: false,
        ack_request: true,
        sequence: 1,
        destination_pan: Some(PAN),
        destination,
        source_pan: Some(if matches!(source, mac::Address::Extended(_)) {
            0xffff
        } else {
            PAN
        }),
        source,
        payload,
    }
    .encode()
}
/// Join DEVICE and return its short address and the network key it received.
fn join(engine: &mut Engine, capability: u8) -> (u16, security::Key) {
    join_with(engine, capability, &DEFAULT_TC_LINK_KEY)
}
/// Join DEVICE holding `link` as its Trust Center link key.
fn join_with(engine: &mut Engine, capability: u8, link: &security::Key) -> (u16, security::Key) {
    engine.handle(2_000, Input::Request(Request::PermitJoin { seconds: 60 }));
    drain(engine);
    engine.handle(
        2_001,
        Input::Received {
            psdu: &[0x03, 0x08, 0x5a, 0xff, 0xff, 0xff, 0xff, 0x07],
            lqi: 200,
            rssi: None,
        },
    );
    let beacons = transmits(&drain(engine));
    assert_eq!(beacons[0].1.kind, mac::Kind::Beacon);
    assert_eq!(
        &beacons[0].1.payload[..2],
        &[0xff, 0xcf],
        "association permitted"
    );
    let request = mac_from_device(
        mac::Address::Extended(DEVICE),
        mac::Address::Short(0),
        mac::Kind::Command,
        vec![mac::CMD_ASSOCIATION_REQUEST, capability],
    );
    engine.handle(
        2_010,
        Input::Received {
            psdu: &request,
            lqi: 200,
            rssi: None,
        },
    );
    let outputs = drain(engine);
    assert!(outputs.contains(&Output::SourceMatch(SourceMatch::AddExtended(DEVICE))));
    assert!(
        transmits(&outputs).is_empty(),
        "association responses wait for a poll"
    );
    let poll = mac_from_device(
        mac::Address::Extended(DEVICE),
        mac::Address::Short(0),
        mac::Kind::Command,
        vec![mac::CMD_DATA_REQUEST],
    );
    engine.handle(
        2_500,
        Input::Received {
            psdu: &poll,
            lqi: 200,
            rssi: None,
        },
    );
    let outputs = drain(engine);
    let frames = transmits(&outputs);
    let response = &frames[0].1;
    assert_eq!(response.payload[0], mac::CMD_ASSOCIATION_RESPONSE);
    assert_eq!(response.payload[3], 0, "association succeeded");
    assert!(
        response.pending,
        "the network key follows, so the response says more is pending"
    );
    let short = u16::from_le_bytes([response.payload[1], response.payload[2]]);
    // The transport key follows: NWK unsecured, APS secured with the key-transport key.
    // A sleepy child polls once more for it.
    let frames = if frames.len() == 1 {
        engine.handle(
            2_600,
            Input::Received {
                psdu: &poll,
                lqi: 200,
                rssi: None,
            },
        );
        transmits(&drain(engine))
    } else {
        frames[1..].to_vec()
    };
    let key_frame = &frames[0].1;
    assert_eq!(key_frame.destination, mac::Address::Short(short));
    let decoded = nwk::decode(&key_frame.payload, &[0; 16], 0).unwrap();
    assert!(!decoded.header.secure);
    let kt = security::key_transport_key(link);
    let (command, _) = aps::parse(&decoded.payload).unwrap().open(&kt, 0).unwrap();
    assert_eq!(
        command.payload[..2],
        [aps::CMD_TRANSPORT_KEY, aps::KEY_TYPE_NETWORK]
    );
    let key: security::Key = command.payload[2..18].try_into().unwrap();
    assert_eq!(
        u64::from_le_bytes(command.payload[19..27].try_into().unwrap()),
        DEVICE
    );
    (short, key)
}
fn secured_from_device(
    short: u16,
    key: &security::Key,
    counter: u32,
    destination: u16,
    aps: Vec<u8>,
) -> Vec<u8> {
    let header = nwk::Header {
        command: false,
        discover_route: 1,
        secure: true,
        destination,
        source: short,
        radius: 30,
        sequence: counter as u8,
        destination_ieee: None,
        source_ieee: Some(DEVICE),
        end_device_initiator: false,
        source_route: None,
    };
    let nwk = nwk::encode(
        &header,
        Some(nwk::Auxiliary {
            counter,
            source: DEVICE,
            key_sequence: 0,
        }),
        key,
        &aps,
    );
    mac_from_device(
        mac::Address::Short(short),
        mac::Address::Short(if destination >= 0xfff8 { 0xffff } else { 0 }),
        mac::Kind::Data,
        nwk,
    )
}
fn announce(short: u16, capability: u8) -> Vec<u8> {
    let mut payload = vec![0x80];
    payload.extend(short.to_le_bytes());
    payload.extend(DEVICE.to_le_bytes());
    payload.push(capability);
    aps::Frame {
        kind: aps::Kind::Data,
        delivery: aps::DELIVERY_BROADCAST,
        ack_request: false,
        destination_endpoint: Some(0),
        group: None,
        cluster: 0x0013,
        profile: 0,
        source_endpoint: 0,
        counter: 1,
        payload,
    }
    .encode()
}

#[test]
fn a_device_repeating_its_association_request_gets_one_answer_then_the_key() {
    // Some sleepy devices send their request three times before they poll for the answer.
    let mut engine = started();
    let capability = mac::CAP_ALLOCATE_ADDRESS;
    engine.handle(2_000, Input::Request(Request::PermitJoin { seconds: 60 }));
    drain(&mut engine);
    let request = mac_from_device(
        mac::Address::Extended(DEVICE),
        mac::Address::Short(0),
        mac::Kind::Command,
        vec![mac::CMD_ASSOCIATION_REQUEST, capability],
    );
    for at in [2_010, 2_810, 3_610] {
        engine.handle(
            at,
            Input::Received {
                psdu: &request,
                lqi: 200,
                rssi: None,
            },
        );
    }
    drain(&mut engine);
    let poll = mac_from_device(
        mac::Address::Extended(DEVICE),
        mac::Address::Short(0),
        mac::Kind::Command,
        vec![mac::CMD_DATA_REQUEST],
    );
    engine.handle(
        3_900,
        Input::Received {
            psdu: &poll,
            lqi: 200,
            rssi: None,
        },
    );
    let frames = transmits(&drain(&mut engine));
    let responses = frames
        .iter()
        .filter(|(_, f)| f.payload.first() == Some(&mac::CMD_ASSOCIATION_RESPONSE))
        .count();
    assert_eq!(responses, 1, "{frames:?}");
    let short = u16::from_le_bytes([frames[0].1.payload[1], frames[0].1.payload[2]]);
    // The next poll, now with its new address, collects the network key, not a second answer.
    let poll = mac_from_device(
        mac::Address::Short(short),
        mac::Address::Short(0),
        mac::Kind::Command,
        vec![mac::CMD_DATA_REQUEST],
    );
    engine.handle(
        3_950,
        Input::Received {
            psdu: &poll,
            lqi: 200,
            rssi: None,
        },
    );
    let frames = transmits(&drain(&mut engine));
    assert_eq!(frames.len(), 1, "{frames:?}");
    assert_eq!(
        frames[0].1.kind,
        mac::Kind::Data,
        "the network key, not an association response"
    );
    assert_eq!(frames[0].1.destination, mac::Address::Short(short));
}
#[test]
fn a_router_joins_announces_and_exchanges_acknowledged_data() {
    let mut engine = started();
    let capability = mac::CAP_DEVICE_TYPE_FFD
        | mac::CAP_MAINS_POWER
        | mac::CAP_RX_ON_WHEN_IDLE
        | mac::CAP_ALLOCATE_ADDRESS;
    let (short, key) = join(&mut engine, capability);
    assert_eq!(key, [0x5a; 16]);
    engine.handle(
        3_000,
        Input::Received {
            psdu: &secured_from_device(short, &key, 1, 0xfffd, announce(short, capability)),
            lqi: 180,
            rssi: None,
        },
    );
    let outputs = drain(&mut engine);
    assert!(
        outputs
            .iter()
            .any(|o| matches!(o, Output::Joined(d) if d.ieee == DEVICE && d.short == short))
    );
    assert!(outputs.iter().any(|o| matches!(o, Output::Indication(i) if i.cluster == 0x0013 && i.source_ieee == Some(DEVICE))));
    // A replayed frame is dropped.
    let dropped = engine.dropped;
    engine.handle(
        3_001,
        Input::Received {
            psdu: &secured_from_device(short, &key, 1, 0xfffd, announce(short, capability)),
            lqi: 180,
            rssi: None,
        },
    );
    assert!(drain(&mut engine).is_empty());
    assert_eq!(engine.dropped, dropped + 1);

    // On/Off "on" with an APS acknowledgement request.
    engine.handle(
        4_000,
        Input::Request(Request::Data(DataRequest {
            handle: 9,
            destination: Destination::Device(short),
            profile: 0x0104,
            cluster: 6,
            source_endpoint: 1,
            destination_endpoint: 1,
            payload: vec![0x01, 0x10, 0x01],
            ack: true,
            secured: false,
            alias: None,
            radius: None,
        })),
    );
    let sent = transmits(&drain(&mut engine));
    let decoded = nwk::decode(&sent[0].1.payload, &key, 0).unwrap();
    let request = aps::parse(&decoded.payload).unwrap().frame;
    assert!(request.ack_request);
    engine.handle(
        4_001,
        Input::TransmitDone {
            token: sent[0].0,
            acknowledged: true,
        },
    );
    assert!(
        drain(&mut engine).is_empty(),
        "MAC acknowledgement alone confirms nothing"
    );
    let ack = aps::Frame {
        kind: aps::Kind::Ack,
        delivery: aps::DELIVERY_UNICAST,
        ack_request: false,
        destination_endpoint: Some(1),
        group: None,
        cluster: 6,
        profile: 0x0104,
        source_endpoint: 1,
        counter: request.counter,
        payload: vec![],
    }
    .encode();
    engine.handle(
        4_050,
        Input::Received {
            psdu: &secured_from_device(short, &key, 2, 0, ack),
            lqi: 180,
            rssi: None,
        },
    );
    assert_eq!(
        drain(&mut engine),
        [Output::Confirm {
            handle: 9,
            outcome: Outcome::Delivered
        }]
    );

    // A missing APS acknowledgement is retried with fresh NWK counters, then uncertain.
    engine.handle(
        5_000,
        Input::Request(Request::Data(DataRequest {
            handle: 10,
            destination: Destination::Device(short),
            profile: 0x0104,
            cluster: 6,
            source_endpoint: 1,
            destination_endpoint: 1,
            payload: vec![0x01, 0x11, 0x00],
            ack: true,
            secured: false,
            alias: None,
            radius: None,
        })),
    );
    // Copies of the frame to the router; broadcasts the coordinator repeats meanwhile until
    // its neighbors repeat them are not counted.
    let to_router = |outputs: &[Output]| -> Vec<mac::Frame> {
        transmits(outputs)
            .into_iter()
            .map(|(_, f)| f)
            .filter(|f| f.destination == mac::Address::Short(short))
            .collect()
    };
    let mut counters = vec![];
    let mut now = 5_000;
    loop {
        for frame in to_router(&drain(&mut engine)) {
            counters.push(
                nwk::decode(&frame.payload, &key, 0)
                    .unwrap()
                    .auxiliary
                    .unwrap()
                    .counter,
            );
        }
        now = engine.next_deadline().max(now);
        engine.handle(now, Input::Tick);
        let outputs = drain(&mut engine);
        if outputs.contains(&Output::Confirm {
            handle: 10,
            outcome: Outcome::Uncertain,
        }) {
            break;
        }
        for frame in to_router(&outputs) {
            counters.push(
                nwk::decode(&frame.payload, &key, 0)
                    .unwrap()
                    .auxiliary
                    .unwrap()
                    .counter,
            );
        }
        assert!(now < 20_000);
    }
    assert_eq!(counters.len(), 4);
    assert!(counters.windows(2).all(|w| w[1] > w[0]));
}

#[test]
fn sleepy_children_receive_through_polls_and_restarts_never_reuse_counters() {
    let mut engine = started();
    let capability = mac::CAP_ALLOCATE_ADDRESS;
    let (short, key) = join(&mut engine, capability);
    engine.handle(
        3_000,
        Input::Received {
            psdu: &secured_from_device(short, &key, 1, 0xfffd, announce(short, capability)),
            lqi: 180,
            rssi: None,
        },
    );
    // The coordinator relays its child's announcement after the broadcast jitter.
    let relayed = transmits(&run_until(&mut engine, 3_999));
    assert_eq!(relayed.len(), 1);
    let decoded = decode_sent(&relayed[0].1);
    assert_eq!((decoded.header.source, decoded.header.radius), (short, 29));
    engine.handle(
        4_000,
        Input::Request(Request::Data(DataRequest {
            handle: 1,
            destination: Destination::Device(short),
            profile: 0x0104,
            cluster: 0,
            source_endpoint: 1,
            destination_endpoint: 1,
            payload: vec![0x00, 0x01, 0x00, 0x04, 0x00],
            ack: false,
            secured: false,
            alias: None,
            radius: None,
        })),
    );
    let outputs = drain(&mut engine);
    assert_eq!(outputs, [Output::SourceMatch(SourceMatch::AddShort(short))]);
    let poll = mac_from_device(
        mac::Address::Short(short),
        mac::Address::Short(0),
        mac::Kind::Command,
        vec![mac::CMD_DATA_REQUEST],
    );
    engine.handle(
        4_500,
        Input::Received {
            psdu: &poll,
            lqi: 200,
            rssi: None,
        },
    );
    let outputs = drain(&mut engine);
    let sent = transmits(&outputs);
    assert_eq!(sent.len(), 1);
    assert!(outputs.contains(&Output::SourceMatch(SourceMatch::RemoveShort(short))));
    engine.handle(
        4_501,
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
    let used = nwk::decode(&sent[0].1.payload, &key, 0)
        .unwrap()
        .auxiliary
        .unwrap()
        .counter;

    // Undelivered indirect frames expire with an uncertain outcome.
    engine.handle(
        5_000,
        Input::Request(Request::Data(DataRequest {
            handle: 2,
            destination: Destination::Device(short),
            profile: 0x0104,
            cluster: 0,
            source_endpoint: 1,
            destination_endpoint: 1,
            payload: vec![0x00, 0x02, 0x00, 0x04, 0x00],
            ack: false,
            secured: false,
            alias: None,
            radius: None,
        })),
    );
    drain(&mut engine);
    engine.handle(20_000, Input::Tick);
    assert!(drain(&mut engine).contains(&Output::Confirm {
        handle: 2,
        outcome: Outcome::Uncertain
    }));

    // Restart from the durable state: counters start above the last reservation.
    let saved = engine.state().clone();
    assert_eq!(saved.devices.len(), 1);
    let mut restarted = Engine::new(saved.clone(), Limits::default(), 30_000, 9);
    let outputs = drain(&mut restarted);
    assert!(
        matches!(&outputs[..], [Output::Persist(s)] if s.counter_reserved == saved.counter_reserved + COUNTER_BLOCK)
    );
    restarted.handle(
        30_000,
        Input::Request(Request::Data(DataRequest {
            handle: 3,
            destination: Destination::Broadcast(0xfffd),
            profile: 0x0104,
            cluster: 6,
            source_endpoint: 1,
            destination_endpoint: 0xff,
            payload: vec![0x01, 0x12, 0x02],
            ack: false,
            secured: false,
            alias: None,
            radius: None,
        })),
    );
    assert_eq!(
        drain(&mut restarted),
        [Output::Confirm {
            handle: 3,
            outcome: Outcome::Rejected("security counter reservation pending")
        }],
        "no secure frame before the reservation is durable"
    );
    restarted.handle(30_001, Input::Persisted);
    restarted.handle(
        30_002,
        Input::Request(Request::Data(DataRequest {
            handle: 4,
            destination: Destination::Broadcast(0xfffd),
            profile: 0x0104,
            cluster: 6,
            source_endpoint: 1,
            destination_endpoint: 0xff,
            payload: vec![0x01, 0x13, 0x02],
            ack: false,
            secured: false,
            alias: None,
            radius: None,
        })),
    );
    let sent = transmits(&drain(&mut restarted));
    let counter = nwk::decode(&sent[0].1.payload, &key, 0)
        .unwrap()
        .auxiliary
        .unwrap()
        .counter;
    assert!(counter >= saved.counter_reserved && counter > used);
}

#[test]
fn joining_is_refused_when_closed_and_trust_center_issues_a_verified_link_key() {
    let mut engine = started();
    let request = mac_from_device(
        mac::Address::Extended(DEVICE),
        mac::Address::Short(0),
        mac::Kind::Command,
        vec![mac::CMD_ASSOCIATION_REQUEST, 0x8e],
    );
    engine.handle(
        2_000,
        Input::Received {
            psdu: &request,
            lqi: 200,
            rssi: None,
        },
    );
    drain(&mut engine);
    let poll = mac_from_device(
        mac::Address::Extended(DEVICE),
        mac::Address::Short(0),
        mac::Kind::Command,
        vec![mac::CMD_DATA_REQUEST],
    );
    engine.handle(
        2_100,
        Input::Received {
            psdu: &poll,
            lqi: 200,
            rssi: None,
        },
    );
    let sent = transmits(&drain(&mut engine));
    assert_eq!(sent.len(), 1, "no key is transported to a refused device");
    assert_eq!(
        sent[0].1.payload[3], 0x02,
        "access denied while joining is closed"
    );
    assert!(engine.state().devices.is_empty());

    let (short, key) = join(&mut engine, 0x8e);
    let request_key = aps::Frame {
        kind: aps::Kind::Command,
        delivery: aps::DELIVERY_UNICAST,
        ack_request: false,
        destination_endpoint: None,
        group: None,
        cluster: 0,
        profile: 0,
        source_endpoint: 0,
        counter: 4,
        payload: vec![aps::CMD_REQUEST_KEY, aps::KEY_TYPE_TC_LINK],
    }
    .encode_secured(&DEFAULT_TC_LINK_KEY, security::KEY_ID_DATA, 1, DEVICE);
    engine.handle(
        3_000,
        Input::Received {
            psdu: &secured_from_device(short, &key, 5, 0, request_key),
            lqi: 200,
            rssi: None,
        },
    );
    let sent = transmits(&drain(&mut engine));
    let decoded = nwk::decode(&sent[0].1.payload, &key, 0).unwrap();
    let kt = security::key_transport_key(&DEFAULT_TC_LINK_KEY);
    let (transport, _) = aps::parse(&decoded.payload)
        .unwrap()
        .open(&kt, COORDINATOR)
        .unwrap();
    assert_eq!(transport.payload[1], aps::KEY_TYPE_TC_LINK);
    let link: security::Key = transport.payload[2..18].try_into().unwrap();
    assert_ne!(link, DEFAULT_TC_LINK_KEY);
    let mut verify = vec![aps::CMD_VERIFY_KEY, aps::KEY_TYPE_TC_LINK];
    verify.extend(DEVICE.to_le_bytes());
    verify.extend(security::hmac(&link, &[0x03]));
    let verify = aps::Frame {
        kind: aps::Kind::Command,
        delivery: aps::DELIVERY_UNICAST,
        ack_request: false,
        destination_endpoint: None,
        group: None,
        cluster: 0,
        profile: 0,
        source_endpoint: 0,
        counter: 5,
        payload: verify,
    }
    .encode_secured(&link, security::KEY_ID_DATA, 2, DEVICE);
    engine.handle(
        3_100,
        Input::Received {
            psdu: &secured_from_device(short, &key, 6, 0, verify),
            lqi: 200,
            rssi: None,
        },
    );
    let sent = transmits(&drain(&mut engine));
    let decoded = nwk::decode(&sent[0].1.payload, &key, 0).unwrap();
    let (confirm, _) = aps::parse(&decoded.payload)
        .unwrap()
        .open(&link, COORDINATOR)
        .unwrap();
    assert_eq!(
        confirm.payload[..3],
        [aps::CMD_CONFIRM_KEY, 0x00, aps::KEY_TYPE_TC_LINK]
    );
    assert_eq!(engine.device(DEVICE).unwrap().link_key, Some(link));
}

const JOINER: u64 = 0x0012_4b00_1122_3344;

/// A frame `originator` sends through the router at `hop`: the router secures the hop with
/// its own identity and counter and keeps the originator in the NWK header.
fn relayed(
    hop: u16,
    key: &security::Key,
    counter: u32,
    originator: (u16, u64),
    destination: u16,
    aps: Vec<u8>,
) -> Vec<u8> {
    let header = nwk::Header {
        command: false,
        discover_route: 1,
        secure: true,
        destination,
        source: originator.0,
        radius: 29,
        sequence: counter as u8,
        destination_ieee: None,
        source_ieee: Some(originator.1),
        end_device_initiator: false,
        source_route: None,
    };
    let nwk = nwk::encode(
        &header,
        Some(nwk::Auxiliary {
            counter,
            source: DEVICE,
            key_sequence: 0,
        }),
        key,
        &aps,
    );
    mac_from_device(
        mac::Address::Short(hop),
        mac::Address::Short(if destination >= 0xfff8 { 0xffff } else { 0 }),
        mac::Kind::Data,
        nwk,
    )
}
/// The router's APS Update Device for a joining device, secured with its Trust Center link
/// key.
fn update_device(ieee: u64, short: u16, counter: u32) -> Vec<u8> {
    update_device_with(ieee, short, counter, aps::UPDATE_UNSECURED_JOIN)
}
/// The router's APS Update Device reporting `status` for a device.
fn update_device_with(ieee: u64, short: u16, counter: u32, status: u8) -> Vec<u8> {
    let mut payload = vec![aps::CMD_UPDATE_DEVICE];
    payload.extend(ieee.to_le_bytes());
    payload.extend(short.to_le_bytes());
    payload.push(status);
    aps::Frame {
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
    .encode_secured(&DEFAULT_TC_LINK_KEY, security::KEY_ID_DATA, counter, DEVICE)
}

#[test]
fn routed_joins_are_admitted_only_while_the_trust_center_window_is_open() {
    let mut engine = started();
    let capability = mac::CAP_DEVICE_TYPE_FFD
        | mac::CAP_MAINS_POWER
        | mac::CAP_RX_ON_WHEN_IDLE
        | mac::CAP_ALLOCATE_ADDRESS;
    let (router, key) = join(&mut engine, capability);
    engine.handle(2_900, Input::Request(Request::PermitJoin { seconds: 0 }));
    drain(&mut engine);
    let joiner = 0x4321;

    // Closed: the Trust Center asks the router to remove the device.
    let update = update_device(JOINER, joiner, 1);
    engine.handle(
        3_000,
        Input::Received {
            psdu: &secured_from_device(router, &key, 10, 0, update),
            lqi: 200,
            rssi: None,
        },
    );
    let sent = transmits(&drain(&mut engine));
    assert!(engine.device(JOINER).is_none());
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].1.destination, mac::Address::Short(router));
    let decoded = nwk::decode(&sent[0].1.payload, &key, 0).unwrap();
    let (remove, _) = aps::parse(&decoded.payload)
        .unwrap()
        .open(&DEFAULT_TC_LINK_KEY, COORDINATOR)
        .unwrap();
    assert_eq!(remove.payload[0], aps::CMD_REMOVE_DEVICE);
    assert_eq!(remove.payload[1..], JOINER.to_le_bytes());

    // Open: the device is admitted and its network key travels through the router.
    engine.handle(3_100, Input::Request(Request::Admit { seconds: 60 }));
    let update = update_device(JOINER, joiner, 2);
    engine.handle(
        3_200,
        Input::Received {
            psdu: &secured_from_device(router, &key, 11, 0, update),
            lqi: 200,
            rssi: None,
        },
    );
    let sent = transmits(&drain(&mut engine));
    assert_eq!(engine.device(JOINER).map(|d| d.short), Some(joiner));
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].1.destination, mac::Address::Short(router));
    let decoded = nwk::decode(&sent[0].1.payload, &key, 0).unwrap();
    assert!(decoded.header.secure);
    assert_eq!(decoded.header.destination, router);
    let tunnel = aps::parse(&decoded.payload).unwrap();
    assert!(tunnel.security.is_none());
    assert_eq!(tunnel.frame.payload[0], aps::CMD_TUNNEL);
    assert_eq!(tunnel.frame.payload[1..9], JOINER.to_le_bytes());
    let kt = security::key_transport_key(&DEFAULT_TC_LINK_KEY);
    let (transport, _) = aps::parse(&tunnel.frame.payload[9..])
        .unwrap()
        .open(&kt, 0)
        .unwrap();
    assert_eq!(
        transport.payload[..2],
        [aps::CMD_TRANSPORT_KEY, aps::KEY_TYPE_NETWORK]
    );
    assert_eq!(transport.payload[2..18], [0x5a; 16]);
    assert_eq!(transport.payload[19..27], JOINER.to_le_bytes());

    // The relayed announcement names the joiner, and frames to it go through the router.
    let mut announcement = vec![0x81];
    announcement.extend(joiner.to_le_bytes());
    announcement.extend(JOINER.to_le_bytes());
    announcement.push(capability);
    let announcement = aps::Frame {
        kind: aps::Kind::Data,
        delivery: aps::DELIVERY_BROADCAST,
        ack_request: false,
        destination_endpoint: Some(0),
        group: None,
        cluster: 0x0013,
        profile: 0,
        source_endpoint: 0,
        counter: 7,
        payload: announcement,
    }
    .encode();
    engine.handle(
        3_300,
        Input::Received {
            psdu: &relayed(router, &key, 12, (joiner, JOINER), 0xfffd, announcement),
            lqi: 180,
            rssi: None,
        },
    );
    let outputs = drain(&mut engine);
    assert!(
        outputs
            .iter()
            .any(|o| matches!(o, Output::Joined(d) if d.ieee == JOINER && d.short == joiner))
    );
    assert!(outputs.iter().any(|o| matches!(o, Output::Indication(i) if i.source == joiner && i.source_ieee == Some(JOINER))));
    engine.handle(
        3_400,
        Input::Request(Request::Data(DataRequest {
            handle: 5,
            destination: Destination::Device(joiner),
            profile: 0x0104,
            cluster: 6,
            source_endpoint: 1,
            destination_endpoint: 1,
            payload: vec![0x01, 0x20, 0x01],
            ack: false,
            secured: false,
            alias: None,
            radius: None,
        })),
    );
    let sent = transmits(&drain(&mut engine));
    assert_eq!(sent[0].1.destination, mac::Address::Short(router));
    let decoded = nwk::decode(&sent[0].1.payload, &key, 0).unwrap();
    assert_eq!(decoded.header.destination, joiner);

    // The window closes after its duration; a later join is refused again.
    engine.handle(63_200, Input::Tick);
    drain(&mut engine);
    let late = 0x0012_4b00_5555_6666;
    let update = update_device(late, 0x5555, 3);
    engine.handle(
        63_300,
        Input::Received {
            psdu: &secured_from_device(router, &key, 13, 0, update),
            lqi: 200,
            rssi: None,
        },
    );
    drain(&mut engine);
    assert!(engine.device(late).is_none());
}

/// Send `count` unacknowledged APS frames to `short` and return their APS counters. Each
/// state the engine asks to persist is acknowledged and kept in `durable`, as a crash would
/// find it.
fn aps_counters(
    engine: &mut Engine,
    short: u16,
    key: &security::Key,
    count: usize,
    now: u64,
    durable: &mut State,
) -> Vec<u8> {
    let mut counters = vec![];
    for i in 0..count {
        engine.handle(
            now,
            Input::Request(Request::Data(DataRequest {
                handle: i as u32,
                destination: Destination::Device(short),
                profile: 0x0104,
                cluster: 6,
                source_endpoint: 1,
                destination_endpoint: 1,
                payload: vec![0x01, i as u8, 0x02],
                ack: false,
                secured: false,
                alias: None,
                radius: None,
            })),
        );
        let outputs = drain(engine);
        for output in &outputs {
            if let Output::Persist(state) = output {
                *durable = State::clone(state);
                engine.handle(now, Input::Persisted);
            }
        }
        let mut sent = transmits(&outputs);
        sent.extend(transmits(&drain(engine)));
        for (_, frame) in sent {
            let decoded = nwk::decode(&frame.payload, key, 0).unwrap();
            // Many-to-one route requests and link status carry no APS frame.
            if !decoded.header.command {
                counters.push(aps::parse(&decoded.payload).unwrap().frame.counter);
            }
        }
    }
    counters
}

#[test]
fn a_restart_never_reuses_the_aps_counters_a_device_saw_last() {
    // A device acknowledges and drops an APS frame whose counter it recently saw from the
    // same sender. A restart must not start inside that window, whatever its seed.
    let mut engine = started();
    let (short, key) = join(&mut engine, 0x8e);
    drain(&mut engine);
    let mut durable = engine.state().clone();
    // Long enough for several renewals and wraps of the 8-bit counter.
    let before = aps_counters(&mut engine, short, &key, 300, 3_000, &mut durable);
    assert_eq!(before.len(), 300);
    let recent = &before[before.len() - 16..];
    for seed in [0, 7, u64::from(recent[0]) << 16, u64::MAX] {
        let mut restarted = Engine::new(durable.clone(), Limits::default(), 4_000, seed);
        let mut again = durable.clone();
        // Secure frames wait for the startup reservation to be durable.
        for output in drain(&mut restarted) {
            if let Output::Persist(state) = output {
                again = *state;
            }
        }
        restarted.handle(4_000, Input::Persisted);
        let after = aps_counters(&mut restarted, short, &key, 112, 4_000, &mut again);
        assert_eq!(after.len(), 112);
        assert!(
            after.iter().all(|c| !recent.contains(c)),
            "seed {seed}: {after:?} reuses {recent:?}"
        );
    }
}

#[test]
fn install_code_keys_protect_the_network_key_while_pairing_is_open() {
    // The widely published install code with its CRC.
    let code = [
        0x83, 0xfe, 0xd3, 0x40, 0x7a, 0x93, 0x97, 0x23, 0xa5, 0xc6, 0x39, 0xb2, 0x69, 0x16, 0xd5,
        0x05, 0xc3, 0xb5,
    ];
    let link = security::install_code_key(&code);
    let mut engine = started();
    assert!(engine.install_code(DEVICE, link));
    assert_eq!(engine.install_codes(), 1);
    // The device receives the network key under its install-code key and keeps it as its
    // Trust Center link key.
    let (_, key) = join_with(&mut engine, 0x8e, &link);
    assert_eq!(key, [0x5a; 16]);
    assert_eq!(engine.device(DEVICE).unwrap().link_key, Some(link));
    // Closing on the coordinator alone keeps the key; closing everywhere forgets it.
    engine.handle(3_000, Input::Request(Request::Admit { seconds: 60 }));
    engine.handle(3_000, Input::Request(Request::PermitJoin { seconds: 0 }));
    assert_eq!(engine.install_codes(), 1);
    engine.handle(3_100, Input::Request(Request::Admit { seconds: 0 }));
    assert_eq!(engine.install_codes(), 0);
    // The table is bounded; a listed device may replace its own key.
    for ieee in 1..=MAX_INSTALL_CODES as u64 {
        assert!(engine.install_code(ieee, link));
    }
    assert!(!engine.install_code(0x0012_4b00_0000_9999, link));
    assert!(engine.install_code(1, DEFAULT_TC_LINK_KEY));
    assert_eq!(engine.install_codes(), MAX_INSTALL_CODES);
}

#[test]
fn the_green_power_endpoint_is_listed_and_described_only_where_the_application_serves_it() {
    let mut engine = started();
    let (short, key) = join_with(&mut engine, 0x8e, &DEFAULT_TC_LINK_KEY);
    let mut counter = 10u32;
    let mut ask = |engine: &mut Engine, cluster: u16, payload: Vec<u8>| {
        counter += 1;
        engine.handle(
            3_000 + u64::from(counter),
            Input::Received {
                psdu: &secured_from_device(
                    short,
                    &key,
                    counter,
                    0,
                    zdo_request(cluster, payload, counter as u8, None),
                ),
                lqi: 200,
                rssi: None,
            },
        );
        reply(engine, &key, &DEFAULT_TC_LINK_KEY)
    };
    assert_eq!(
        ask(&mut engine, 0x0005, vec![1, 0, 0]),
        (0x8005, vec![1, 0, 0, 0, 1, 1], false)
    );
    assert_eq!(
        ask(&mut engine, 0x0004, vec![2, 0, 0, 242]),
        (0x8004, vec![2, 0x83, 0, 0, 0], false)
    );
    engine.set_policy(Policy {
        green_power: true,
        ..Policy::default()
    });
    assert_eq!(
        ask(&mut engine, 0x0005, vec![3, 0, 0]),
        (0x8005, vec![3, 0, 0, 0, 2, 1, 242], false)
    );
    // GP Combo Basic on the Green Power profile: the cluster's server and client.
    assert_eq!(
        ask(&mut engine, 0x0004, vec![4, 0, 0, 242]),
        (
            0x8004,
            vec![
                4, 0, 0, 0, 12, 242, 0xe0, 0xa1, 0x66, 0x00, 0x00, 1, 0x21, 0x00, 1, 0x21, 0x00
            ],
            false
        )
    );
    let endpoint_1 = ask(&mut engine, 0x0004, vec![5, 0, 0, 1]);
    assert_eq!(
        (endpoint_1.0, endpoint_1.1[1], endpoint_1.1[5]),
        (0x8004, 0, 1)
    );
}

#[test]
fn a_device_finds_the_coordinators_ota_and_time_servers_by_a_match_request() {
    let mut engine = started();
    let (short, key) = join_with(&mut engine, 0x8e, &DEFAULT_TC_LINK_KEY);
    let mut counter = 10u32;
    let mut ask = |engine: &mut Engine, payload: Vec<u8>| {
        counter += 1;
        engine.handle(
            3_000 + u64::from(counter),
            Input::Received {
                psdu: &secured_from_device(
                    short,
                    &key,
                    counter,
                    0,
                    zdo_request(0x0006, payload, counter as u8, None),
                ),
                lqi: 200,
                rssi: None,
            },
        );
        reply(engine, &key, &DEFAULT_TC_LINK_KEY)
    };
    // An OTA client looks for a server of the OTA Upgrade cluster (0x0019) on the Home
    // Automation profile; the coordinator's endpoint 1 serves it, as it serves Time (0x000a).
    for (sequence, cluster) in [(1u8, 0x0019u16), (2, 0x000a)] {
        let mut request = vec![sequence, 0, 0, 0x04, 0x01, 1];
        request.extend(cluster.to_le_bytes());
        request.push(0);
        assert_eq!(
            ask(&mut engine, request),
            (0x8006, vec![sequence, 0, 0, 0, 1, 1], false),
            "{cluster:#06x}"
        );
    }
    // A cluster the coordinator does not serve still gets an empty answer.
    assert_eq!(
        ask(&mut engine, vec![3, 0, 0, 0x04, 0x01, 1, 0x02, 0x04, 0]),
        (0x8006, vec![3, 0, 0, 0, 0], false)
    );
}

/// A ZDO request from DEVICE to the coordinator, APS-secured under `link` when given.
fn zdo_request(
    cluster: u16,
    payload: Vec<u8>,
    counter: u8,
    link: Option<&security::Key>,
) -> Vec<u8> {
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
        payload,
    };
    match link {
        Some(key) => frame.encode_secured(key, security::KEY_ID_DATA, u32::from(counter), DEVICE),
        None => frame.encode(),
    }
}
/// The coordinator's latest APS frame to the device: (cluster, payload, APS-secured).
fn reply(
    engine: &mut Engine,
    network_key: &security::Key,
    link: &security::Key,
) -> (u16, Vec<u8>, bool) {
    let sent = transmits(&drain(engine));
    let decoded = nwk::decode(&sent.last().unwrap().1.payload, network_key, 0).unwrap();
    let parsed = aps::parse(&decoded.payload).unwrap();
    if parsed.security.is_some() {
        let (frame, _) = parsed
            .open(link, COORDINATOR)
            .expect("secured under the link key");
        (frame.cluster, frame.payload, true)
    } else {
        (parsed.frame.cluster, parsed.frame.payload, false)
    }
}
/// An APS command from DEVICE without APS security.
fn plain_command(payload: Vec<u8>, counter: u8) -> Vec<u8> {
    aps::Frame {
        kind: aps::Kind::Command,
        delivery: aps::DELIVERY_UNICAST,
        ack_request: false,
        destination_endpoint: None,
        group: None,
        cluster: 0,
        profile: 0,
        source_endpoint: 0,
        counter,
        payload,
    }
    .encode()
}
/// A node descriptor request listing DEVICE's key negotiation methods and secrets.
fn node_descriptor_request(sequence: u8, protocols: u8, secrets: u8) -> Vec<u8> {
    let mut payload = vec![sequence, 0, 0];
    crate::dlk::encode(
        crate::dlk::TLV_FRAGMENTATION,
        &[0, 0, 0, 0x52, 0],
        &mut payload,
    );
    let mut supported = vec![protocols, secrets];
    supported.extend(DEVICE.to_le_bytes());
    crate::dlk::encode(
        crate::dlk::TLV_SUPPORTED_KEY_NEGOTIATION,
        &supported,
        &mut payload,
    );
    payload
}

#[test]
fn zigbee_4_devices_negotiate_a_link_key_verify_it_and_obtain_a_token() {
    use crate::dlk;
    let mut engine = started();
    engine.set_entropy([0x17; 32]);
    let code = security::install_code_key(&[
        0x83, 0xfe, 0xd3, 0x40, 0x7a, 0x93, 0x97, 0x23, 0xa5, 0xc6, 0x39, 0xb2, 0x69, 0x16, 0xd5,
        0x05, 0xc3, 0xb5,
    ]);
    assert!(engine.install_code(DEVICE, code));
    let (short, key) = join_with(&mut engine, 0x8e, &code);
    let mut counter = 10u32;
    let mut send = |engine: &mut Engine, aps: Vec<u8>| {
        counter += 1;
        engine.handle(
            3_000 + u64::from(counter),
            Input::Received {
                psdu: &secured_from_device(short, &key, counter, 0, aps),
                lqi: 200,
                rssi: None,
            },
        );
    };
    // Without a pre-shared secret the coordinator keeps the Zigbee 3.0 key request, since
    // BDB 3.1 forbids anonymous key negotiation.
    send(
        &mut engine,
        zdo_request(0x0002, node_descriptor_request(0, 0x06, 0), 0, None),
    );
    let body = reply(&mut engine, &key, &code).1;
    let tlvs = dlk::parse(&body[17..]).unwrap();
    assert_eq!(
        dlk::find(&tlvs, 0).unwrap()[..2],
        [0, dlk::SECRET_WELL_KNOWN]
    );
    // The device lists both SPEKE hashes and its install code; the coordinator selects
    // SHA-256 with the install-code key.
    send(
        &mut engine,
        zdo_request(
            0x0002,
            node_descriptor_request(1, 0x06, dlk::SECRETS_INSTALL_CODE),
            1,
            None,
        ),
    );
    let (cluster, body, _) = reply(&mut engine, &key, &code);
    assert_eq!((cluster, body[1]), (0x8002, 0));
    let tlvs = dlk::parse(&body[17..]).unwrap();
    // APS fragmentation is supported, up to the coordinator's largest transfer.
    assert_eq!(
        dlk::find(&tlvs, dlk::TLV_FRAGMENTATION).unwrap(),
        [0, 0, 1, 0x00, 0x04]
    );
    assert_eq!(body[9], 82, "maximum buffer size");
    assert_eq!(
        &body[10..12],
        &[0x00, 0x04],
        "maximum incoming transfer size"
    );
    assert_eq!(
        &body[14..16],
        &[0x00, 0x04],
        "maximum outgoing transfer size"
    );
    let mut selected = vec![dlk::Method::Sha256 as u8, dlk::SECRET_INSTALL_CODE];
    selected.extend(COORDINATOR.to_le_bytes());
    assert_eq!(dlk::find(&tlvs, 0).unwrap(), selected);

    // The device starts the negotiation with its Curve25519 public point.
    let private = [0x42; 32];
    let g = dlk::generator(dlk::Method::Sha256, &code);
    let mine = dlk::public_point(private, g);
    let mut point = DEVICE.to_le_bytes().to_vec();
    point.extend(mine);
    let start = |sequence: u8| {
        let mut request = vec![sequence];
        dlk::encode(0, &point, &mut request);
        request
    };
    send(&mut engine, zdo_request(0x0040, start(2), 2, None));
    let (cluster, body, secured) = reply(&mut engine, &key, &code);
    assert_eq!((cluster, body[1], secured), (0x8040, 0, false));
    let tlvs = dlk::parse(&body[2..]).unwrap();
    let theirs = dlk::find(&tlvs, 0).unwrap();
    assert_eq!(
        u64::from_le_bytes(theirs[..8].try_into().unwrap()),
        COORDINATOR
    );
    let theirs: [u8; 32] = theirs[8..].try_into().unwrap();
    let link = dlk::derive(
        dlk::Method::Sha256,
        &code,
        private,
        (DEVICE, mine),
        (COORDINATOR, theirs),
        theirs,
    )
    .unwrap();
    // A second start while one awaits verification is refused.
    send(&mut engine, zdo_request(0x0040, start(3), 3, None));
    assert_eq!(reply(&mut engine, &key, &code).1[1], 0xad);

    // Verify-Key, with NWK security only, makes the negotiated key the device's key.
    let mut verify = vec![aps::CMD_VERIFY_KEY, aps::KEY_TYPE_TC_LINK];
    verify.extend(DEVICE.to_le_bytes());
    verify.extend(security::hmac(&link, &[0x03]));
    send(&mut engine, plain_command(verify, 4));
    let (_, confirm, secured) = reply(&mut engine, &key, &link);
    assert!(secured);
    assert_eq!(
        confirm[..3],
        [aps::CMD_CONFIRM_KEY, 0x00, aps::KEY_TYPE_TC_LINK]
    );
    let device = engine.device(DEVICE).unwrap();
    assert_eq!((device.link_key, device.negotiated), (Some(link), true));

    // The device obtains its authentication token under the new key, and the same token
    // again when it asks twice.
    let token_request = |sequence: u8| vec![sequence, 0, 0, dlk::TLV_SYMMETRIC_PASSPHRASE];
    send(
        &mut engine,
        zdo_request(0x0041, token_request(5), 5, Some(&link)),
    );
    let (cluster, body, secured) = reply(&mut engine, &key, &link);
    assert_eq!((cluster, body[1], secured), (0x8041, 0, true));
    let tlvs = dlk::parse(&body[2..]).unwrap();
    let token: security::Key = dlk::find(&tlvs, dlk::TLV_SYMMETRIC_PASSPHRASE)
        .unwrap()
        .try_into()
        .unwrap();
    assert_eq!(engine.device(DEVICE).unwrap().token, Some(token));
    send(
        &mut engine,
        zdo_request(0x0041, token_request(6), 6, Some(&link)),
    );
    assert_eq!(&reply(&mut engine, &key, &link).1[4..], &token);

    // Without its token the device cannot renegotiate: the selection falls back to the
    // Zigbee 3.0 key request, and a start without a selection is refused.
    send(
        &mut engine,
        zdo_request(0x0002, node_descriptor_request(7, 0x06, 0), 7, None),
    );
    let body = reply(&mut engine, &key, &link).1;
    let tlvs = dlk::parse(&body[17..]).unwrap();
    assert_eq!(
        dlk::find(&tlvs, 0).unwrap()[..2],
        [0, dlk::SECRET_WELL_KNOWN]
    );
    send(&mut engine, zdo_request(0x0040, start(8), 8, Some(&link)));
    let (_, body, secured) = reply(&mut engine, &key, &link);
    assert_eq!((body[1], secured), (0x8d, true));

    // With the token, an authenticated renegotiation is offered; a wrong verification keeps
    // the verified key.
    send(
        &mut engine,
        zdo_request(
            0x0002,
            node_descriptor_request(9, 0x06, dlk::SECRETS_AUTHENTICATION_TOKEN),
            9,
            None,
        ),
    );
    let body = reply(&mut engine, &key, &link).1;
    let tlvs = dlk::parse(&body[17..]).unwrap();
    assert_eq!(
        dlk::find(&tlvs, 0).unwrap()[..2],
        [dlk::Method::Sha256 as u8, dlk::SECRET_AUTHENTICATION_TOKEN]
    );
    send(&mut engine, zdo_request(0x0040, start(10), 10, Some(&link)));
    assert_eq!(reply(&mut engine, &key, &link).1[1], 0);
    let mut wrong = vec![aps::CMD_VERIFY_KEY, aps::KEY_TYPE_TC_LINK];
    wrong.extend(DEVICE.to_le_bytes());
    wrong.extend([0; 16]);
    send(&mut engine, plain_command(wrong, 11));
    let (_, confirm, _) = reply(&mut engine, &key, &link);
    assert_eq!(confirm[1], 0xad);
    assert_eq!(engine.device(DEVICE).unwrap().link_key, Some(link));
}

#[test]
fn key_negotiation_needs_entropy_a_selection_and_a_matching_identity() {
    use crate::dlk;
    let mut engine = started();
    let code = [0x5c; 16];
    assert!(engine.install_code(DEVICE, code));
    let (short, key) = join_with(&mut engine, 0x8e, &code);
    let g = dlk::generator(dlk::Method::AesMmo, &code);
    let mut point = DEVICE.to_le_bytes().to_vec();
    point.extend(dlk::public_point([1; 32], g));
    let mut counter = 20u32;
    let mut status = |engine: &mut Engine, cluster: u16, payload: Vec<u8>| {
        counter += 1;
        let request = zdo_request(cluster, payload, counter as u8, None);
        engine.handle(
            4_000 + u64::from(counter),
            Input::Received {
                psdu: &secured_from_device(short, &key, counter, 0, request),
                lqi: 200,
                rssi: None,
            },
        );
        reply(engine, &key, &code).1[1]
    };
    let mut start = vec![1];
    dlk::encode(0, &point, &mut start);
    // No method was selected for the device yet.
    assert_eq!(status(&mut engine, 0x0040, start.clone()), 0x8d);
    // AES-MMO only, offered after a node descriptor exchange; without entropy the coordinator
    // cannot make an ephemeral key.
    assert_eq!(
        status(
            &mut engine,
            0x0002,
            node_descriptor_request(2, 0x02, dlk::SECRETS_INSTALL_CODE),
        ),
        0
    );
    assert_eq!(status(&mut engine, 0x0040, start.clone()), 0x92);
    engine.set_entropy([3; 32]);
    // Another device's public point, a missing point TLV and a truncated TLV list.
    let mut other = 0x0012_4b00_0000_0042_u64.to_le_bytes().to_vec();
    other.extend(&point[8..]);
    let mut foreign = vec![3];
    dlk::encode(0, &other, &mut foreign);
    assert_eq!(status(&mut engine, 0x0040, foreign), 0x8d);
    assert_eq!(status(&mut engine, 0x0040, vec![4]), 0xd6);
    assert_eq!(status(&mut engine, 0x0040, vec![5, 0, 39]), 0xd7);
    assert_eq!(status(&mut engine, 0x0040, start), 0);
    // An unverified key expires after the security timeout.
    engine.handle(30_000, Input::Tick);
    drain(&mut engine);
    assert!(!engine.device(DEVICE).unwrap().negotiated);
}

/// Ask to associate `ieee` with `capability`, poll for the answer and return its status.
fn association_status(engine: &mut Engine, ieee: u64, capability: u8, at: u64) -> u8 {
    let request = mac_from_device(
        mac::Address::Extended(ieee),
        mac::Address::Short(0),
        mac::Kind::Command,
        vec![mac::CMD_ASSOCIATION_REQUEST, capability],
    );
    engine.handle(
        at,
        Input::Received {
            psdu: &request,
            lqi: 200,
            rssi: None,
        },
    );
    drain(engine);
    let poll = mac_from_device(
        mac::Address::Extended(ieee),
        mac::Address::Short(0),
        mac::Kind::Command,
        vec![mac::CMD_DATA_REQUEST],
    );
    engine.handle(
        at + 1,
        Input::Received {
            psdu: &poll,
            lqi: 200,
            rssi: None,
        },
    );
    let frames = transmits(&drain(engine));
    let response = frames
        .iter()
        .find(|(_, f)| f.payload.first() == Some(&mac::CMD_ASSOCIATION_RESPONSE))
        .expect("association response");
    // Only an admitted device gets the network key next, so only its response says more is
    // pending.
    assert_eq!(response.1.pending, response.1.payload[3] == 0);
    response.1.payload[3]
}

#[test]
fn only_end_devices_take_the_coordinators_child_places() {
    let mut engine = Engine::new(
        state(),
        Limits {
            devices: 10,
            direct_children: 2,
        },
        1_000,
        7,
    );
    drain(&mut engine);
    engine.handle(1_000, Input::Persisted);
    engine.handle(2_000, Input::Request(Request::PermitJoin { seconds: 60 }));
    drain(&mut engine);
    let sleepy = mac::CAP_ALLOCATE_ADDRESS;
    let router = mac::CAP_DEVICE_TYPE_FFD
        | mac::CAP_MAINS_POWER
        | mac::CAP_RX_ON_WHEN_IDLE
        | mac::CAP_ALLOCATE_ADDRESS;
    // Routers do not count, so more routers than child places can join directly.
    for (n, ieee) in [0x10u64, 0x11, 0x12].into_iter().enumerate() {
        assert_eq!(
            association_status(&mut engine, ieee, router, 3_000 + n as u64 * 10),
            0
        );
    }
    assert_eq!(association_status(&mut engine, 0x20, sleepy, 4_000), 0);
    assert_eq!(association_status(&mut engine, 0x21, sleepy, 4_010), 0);
    // Both child places are taken: the next end device is told the network is full and the
    // beacon stops offering end-device capacity, while routers are still welcome.
    assert_eq!(association_status(&mut engine, 0x22, sleepy, 4_020), 0x01);
    assert_eq!(association_status(&mut engine, 0x13, router, 4_030), 0);
    engine.handle(
        4_040,
        Input::Received {
            psdu: &[0x03, 0x08, 0x5a, 0xff, 0xff, 0xff, 0xff, 0x07],
            lqi: 200,
            rssi: None,
        },
    );
    let beacon = transmits(&drain(&mut engine))[0].1.clone();
    assert_eq!(beacon.kind, mac::Kind::Beacon);
    assert_eq!(beacon.payload[6] & 0x80, 0, "no end-device capacity");
    assert_ne!(beacon.payload[6] & 0x04, 0, "router capacity");
    let children = engine.state().devices.iter().filter(|d| d.child).count();
    assert_eq!(children, 6);
}

#[test]
fn the_coordinator_lists_its_neighbors_for_the_map() {
    let mut engine = started();
    let capability = mac::CAP_DEVICE_TYPE_FFD
        | mac::CAP_MAINS_POWER
        | mac::CAP_RX_ON_WHEN_IDLE
        | mac::CAP_ALLOCATE_ADDRESS;
    let (short, key) = join(&mut engine, capability);
    engine.handle(
        3_000,
        Input::Received {
            psdu: &secured_from_device(short, &key, 1, 0xfffd, announce(short, capability)),
            lqi: 180,
            rssi: None,
        },
    );
    // The announcement is relayed after the broadcast jitter, before the map is read.
    run_until(&mut engine, 3_099);
    let ask = |engine: &mut Engine, at: u64| {
        engine.handle(
            at,
            Input::Request(Request::Data(DataRequest {
                handle: 5,
                destination: Destination::Device(0),
                profile: 0,
                cluster: 0x0031,
                source_endpoint: 0,
                destination_endpoint: 0,
                payload: vec![0x42, 0],
                ack: true,
                secured: false,
                alias: None,
                radius: None,
            })),
        );
        let outputs = drain(engine);
        assert!(outputs.contains(&Output::Confirm {
            handle: 5,
            outcome: Outcome::Delivered
        }));
        let sent = transmits(&outputs);
        let answer = outputs
            .into_iter()
            .find_map(|o| match o {
                Output::Indication(i) if i.cluster == 0x8031 => Some(i),
                _ => None,
            })
            .unwrap();
        (answer, sent)
    };
    let (answer, sent) = ask(&mut engine, 3_100);
    assert!(sent.is_empty(), "answered without the radio");
    assert_eq!(answer.source, 0);
    assert_eq!(answer.source_ieee, Some(COORDINATOR));
    let p = &answer.payload;
    assert_eq!(&p[..5], &[0x42, 0, 1, 0, 1]);
    assert_eq!(&p[5..13], &0xdddd_dddd_dddd_dddd_u64.to_le_bytes());
    assert_eq!(&p[13..21], &DEVICE.to_le_bytes());
    assert_eq!(&p[21..23], &short.to_le_bytes());
    // Router, receiver on, child; permit joining unknown; depth 1; the last frame's LQI.
    assert_eq!(&p[23..27], &[0x15, 2, 1, 180]);
    // A child stays listed when it has not been heard for a while.
    let (later, sent) = ask(&mut engine, 3_100 + 10 * 60_000);
    assert_eq!(later.payload[2], 1);
    // The only frames on the air are the link status and many-to-one route request that
    // fell due meanwhile.
    for (_, frame) in sent {
        assert_eq!(frame.destination, mac::Address::Short(mac::BROADCAST));
        let decoded = nwk::decode(&frame.payload, &[0x5a; 16], 0).unwrap();
        assert!(decoded.header.command);
        assert!(matches!(
            decoded.payload[0],
            nwk::CMD_LINK_STATUS | nwk::CMD_ROUTE_REQUEST
        ));
    }
}

// ----- routing, rejoin and relaying -----

const R1: (u16, u64) = (0x1001, 0x0012_4b00_0000_00a1);
const R2: (u16, u64) = (0x1002, 0x0012_4b00_0000_00a2);
const FAR: (u16, u64) = (0x1003, 0x0012_4b00_0000_00a3);
const SLEEPY: (u16, u64) = (0x1004, 0x0012_4b00_0000_00a4);
const ROUTER_CAPABILITY: u8 = mac::CAP_DEVICE_TYPE_FFD
    | mac::CAP_MAINS_POWER
    | mac::CAP_RX_ON_WHEN_IDLE
    | mac::CAP_ALLOCATE_ADDRESS;

fn device(at: (u16, u64), capability: u8, child: bool) -> Device {
    Device {
        ieee: at.1,
        short: at.0,
        capability,
        link_key: None,
        negotiated: false,
        token: None,
        child,
        timeout: None,
        virtual_device: false,
    }
}
/// A mesh: R1 is the coordinator's router child, R2 and FAR routers further out, SLEEPY a
/// sleeping end device whose parent is the coordinator.
fn mesh() -> Engine {
    let mut state = state();
    state.devices = vec![
        device(R1, ROUTER_CAPABILITY, true),
        device(R2, ROUTER_CAPABILITY, false),
        device(FAR, ROUTER_CAPABILITY, false),
        device(SLEEPY, mac::CAP_ALLOCATE_ADDRESS, true),
    ];
    let mut engine = Engine::new(state, Limits::default(), 1_000, 7);
    drain(&mut engine);
    engine.handle(1_000, Input::Persisted);
    engine
}
/// A NWK frame on the air: `mac_source` sent it; the hop secures it with `hop_ieee`.
fn nwk_from(
    mac_source: mac::Address,
    mac_destination: mac::Address,
    header: nwk::Header,
    hop_ieee: u64,
    counter: u32,
    payload: &[u8],
) -> Vec<u8> {
    let auxiliary = header.secure.then_some(nwk::Auxiliary {
        counter,
        source: hop_ieee,
        key_sequence: 0,
    });
    let nwk = nwk::encode(&header, auxiliary, &[0x5a; 16], payload);
    let mut frame = mac::Frame {
        kind: mac::Kind::Data,
        pending: false,
        ack_request: mac_destination != mac::Address::Short(0xffff),
        sequence: counter as u8,
        destination_pan: Some(PAN),
        destination: mac_destination,
        source_pan: None,
        source: mac_source,
        payload: nwk,
    };
    if matches!(mac_source, mac::Address::Extended(_)) {
        frame.source_pan = Some(PAN);
    }
    frame.encode()
}
fn command_header(source: (u16, u64), destination: u16, secure: bool, radius: u8) -> nwk::Header {
    nwk::Header {
        command: true,
        discover_route: 0,
        secure,
        destination,
        source: source.0,
        radius,
        sequence: 1,
        destination_ieee: None,
        source_ieee: Some(source.1),
        end_device_initiator: false,
        source_route: None,
    }
}
fn decode_sent(frame: &mac::Frame) -> nwk::Decoded {
    nwk::decode(&frame.payload, &[0x5a; 16], 0).unwrap()
}
fn data_to(engine: &mut Engine, at: u64, destination: u16, handle: u32) -> Vec<Output> {
    engine.handle(
        at,
        Input::Request(Request::Data(DataRequest {
            handle,
            destination: Destination::Device(destination),
            profile: 0x0104,
            cluster: 6,
            source_endpoint: 1,
            destination_endpoint: 1,
            payload: vec![0x01, 0x10, 0x01],
            ack: false,
            secured: false,
            alias: None,
            radius: None,
        })),
    );
    drain(engine)
}

#[test]
fn the_coordinator_routes_to_far_devices_through_their_recorded_relays() {
    let mut engine = mesh();
    // Routers are joined: a many-to-one route request goes out, with the greeting link status.
    engine.handle(1_001, Input::Tick);
    let sent = transmits(&drain(&mut engine));
    let requests: Vec<_> = sent
        .iter()
        .map(|(_, f)| decode_sent(f))
        .filter(|d| d.payload.first() == Some(&nwk::CMD_ROUTE_REQUEST))
        .collect();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].header.destination, nwk::BROADCAST_ROUTERS);
    assert_eq!(requests[0].header.radius, 10);
    let request = nwk::RouteRequest::decode(&requests[0].payload).unwrap();
    assert_eq!(request.options, nwk::ROUTE_REQUEST_MANY_TO_ONE);
    assert_eq!(request.destination, nwk::BROADCAST_ROUTERS);

    // FAR records its route: through R2, then R1, which delivers it.
    let record = [nwk::CMD_ROUTE_RECORD, 2, 0x02, 0x10, 0x01, 0x10];
    engine.handle(
        2_000,
        Input::Received {
            psdu: &nwk_from(
                mac::Address::Short(R1.0),
                mac::Address::Short(0),
                command_header(FAR, 0, true, 28),
                R1.1,
                1,
                &record,
            ),
            lqi: 220,
            rssi: None,
        },
    );
    drain(&mut engine);
    let outputs = data_to(&mut engine, 2_100, FAR.0, 1);
    let sent = transmits(&outputs);
    assert_eq!(sent.len(), 1);
    assert_eq!(
        sent[0].1.destination,
        mac::Address::Short(R1.0),
        "first relay"
    );
    let decoded = decode_sent(&sent[0].1);
    assert_eq!(decoded.header.destination, FAR.0);
    assert_eq!(
        decoded.header.source_route,
        Some(nwk::SourceRoute {
            index: 1,
            relays: vec![R2.0, R1.0]
        })
    );
    // The routing table lists FAR through R1.
    engine.handle(
        2_150,
        Input::Request(Request::Data(DataRequest {
            handle: 2,
            destination: Destination::Device(0),
            profile: 0,
            cluster: 0x0032,
            source_endpoint: 0,
            destination_endpoint: 0,
            payload: vec![9, 0],
            ack: true,
            secured: false,
            alias: None,
            radius: None,
        })),
    );
    let table = drain(&mut engine)
        .into_iter()
        .find_map(|o| match o {
            Output::Indication(i) if i.cluster == 0x8032 => Some(i.payload),
            _ => None,
        })
        .unwrap();
    assert_eq!(&table[..5], &[9, 0, 1, 0, 1]);
    assert_eq!(&table[5..], &[0x03, 0x10, 0, 0x01, 0x10]);

    // R1 does not acknowledge: the route is dropped and rebuilt 10 s after the last request.
    engine.handle(
        2_200,
        Input::TransmitDone {
            token: sent[0].0,
            acknowledged: false,
        },
    );
    drain(&mut engine);
    // The next frame for FAR has no route left: it waits for a route discovery of its own,
    // without a source route.
    let outputs = data_to(&mut engine, 2_300, FAR.0, 3);
    let sent = transmits(&outputs);
    assert_eq!(sent.len(), 1);
    let decoded = decode_sent(&sent[0].1);
    assert_eq!(decoded.header.source_route, None);
    let discovery = nwk::RouteRequest::decode(&decoded.payload).unwrap();
    assert_eq!(
        (discovery.destination, discovery.options & (3 << 3)),
        (FAR.0, 0)
    );
    let many_to_one = |outputs: &[Output]| {
        transmits(outputs)
            .iter()
            .filter_map(|(_, f)| nwk::RouteRequest::decode(&decode_sent(f).payload))
            .filter(|r| r.options & nwk::ROUTE_REQUEST_MANY_TO_ONE != 0)
            .count()
    };
    assert_eq!(
        many_to_one(&run_until(&mut engine, 10_000)),
        0,
        "at most one request per 10 s"
    );
    assert_eq!(engine.next_deadline(), 11_000);
    engine.handle(11_000, Input::Tick);
    assert_eq!(many_to_one(&drain(&mut engine)), 1);
}

#[test]
fn route_requests_for_the_coordinator_are_answered_once_through_the_last_hop() {
    let mut engine = mesh();
    engine.handle(1_001, Input::Tick);
    drain(&mut engine);
    let request = nwk::RouteRequest {
        options: 0,
        id: 5,
        destination: 0,
        path_cost: 2,
        destination_ieee: None,
    }
    .encode();
    let frame = nwk_from(
        mac::Address::Short(R1.0),
        mac::Address::Short(0xffff),
        command_header(FAR, nwk::BROADCAST_ROUTERS, true, 28),
        R1.1,
        1,
        &request,
    );
    engine.handle(
        2_000,
        Input::Received {
            psdu: &frame,
            lqi: 230,
            rssi: None,
        },
    );
    let sent = transmits(&drain(&mut engine));
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].1.destination, mac::Address::Short(R1.0));
    let decoded = decode_sent(&sent[0].1);
    assert_eq!(decoded.header.destination, FAR.0);
    assert_eq!(
        &decoded.payload[..8],
        &[nwk::CMD_ROUTE_REPLY, 0x30, 5, 0x03, 0x10, 0, 0, 1]
    );
    // The same discovery through another router is not answered again.
    let again = nwk_from(
        mac::Address::Short(R2.0),
        mac::Address::Short(0xffff),
        command_header(FAR, nwk::BROADCAST_ROUTERS, true, 27),
        R2.1,
        1,
        &request,
    );
    engine.handle(
        2_010,
        Input::Received {
            psdu: &again,
            lqi: 230,
            rssi: None,
        },
    );
    assert!(transmits(&drain(&mut engine)).is_empty());
}

#[test]
fn rejoins_are_answered_like_the_request_and_unsecured_ones_need_a_known_key() {
    let mut engine = mesh();
    engine.handle(1_001, Input::Tick);
    drain(&mut engine);

    // R2 rejoins with NWK security directly: it becomes the coordinator's child.
    let mut header = command_header(R2, 0, true, 1);
    header.discover_route = 0;
    let request = [nwk::CMD_REJOIN_REQUEST, ROUTER_CAPABILITY];
    engine.handle(
        2_000,
        Input::Received {
            psdu: &nwk_from(
                mac::Address::Extended(R2.1),
                mac::Address::Short(0),
                header,
                R2.1,
                1,
                &request,
            ),
            lqi: 200,
            rssi: None,
        },
    );
    let sent = transmits(&drain(&mut engine));
    assert_eq!(sent.len(), 1, "a response and no key");
    assert_eq!(sent[0].1.destination, mac::Address::Extended(R2.1));
    let decoded = decode_sent(&sent[0].1);
    assert!(decoded.header.secure);
    assert_eq!(decoded.payload, [nwk::CMD_REJOIN_RESPONSE, 0x02, 0x10, 0]);
    assert!(engine.device(R2.1).unwrap().child);

    // SLEEPY rejoins without NWK security while pairing is closed: refused.
    let unsecured = nwk_from(
        mac::Address::Extended(SLEEPY.1),
        mac::Address::Short(0),
        command_header(SLEEPY, 0, false, 1),
        SLEEPY.1,
        0,
        &[nwk::CMD_REJOIN_REQUEST, mac::CAP_ALLOCATE_ADDRESS],
    );
    let poll = mac_from_device(
        mac::Address::Extended(SLEEPY.1),
        mac::Address::Short(0),
        mac::Kind::Command,
        vec![mac::CMD_DATA_REQUEST],
    );
    engine.handle(
        3_000,
        Input::Received {
            psdu: &unsecured,
            lqi: 200,
            rssi: None,
        },
    );
    let outputs = drain(&mut engine);
    assert!(outputs.contains(&Output::SourceMatch(SourceMatch::AddExtended(SLEEPY.1))));
    engine.handle(
        3_100,
        Input::Received {
            psdu: &poll,
            lqi: 200,
            rssi: None,
        },
    );
    let sent = transmits(&drain(&mut engine));
    assert_eq!(sent.len(), 1);
    let decoded = nwk::decode(&sent[0].1.payload, &[0; 16], 0).unwrap();
    assert!(!decoded.header.secure);
    assert_eq!(decoded.payload[3], 0x02, "refused");

    // With pairing open it is admitted and receives the network key under its link key.
    engine.handle(4_000, Input::Request(Request::PermitJoin { seconds: 60 }));
    drain(&mut engine);
    engine.handle(
        4_100,
        Input::Received {
            psdu: &unsecured,
            lqi: 200,
            rssi: None,
        },
    );
    drain(&mut engine);
    engine.handle(
        4_200,
        Input::Received {
            psdu: &poll,
            lqi: 200,
            rssi: None,
        },
    );
    let sent = transmits(&drain(&mut engine));
    let decoded = nwk::decode(&sent[0].1.payload, &[0; 16], 0).unwrap();
    assert_eq!(decoded.payload, [nwk::CMD_REJOIN_RESPONSE, 0x04, 0x10, 0]);
    let short_poll = mac_from_device(
        mac::Address::Short(SLEEPY.0),
        mac::Address::Short(0),
        mac::Kind::Command,
        vec![mac::CMD_DATA_REQUEST],
    );
    engine.handle(
        4_300,
        Input::Received {
            psdu: &short_poll,
            lqi: 200,
            rssi: None,
        },
    );
    let sent = transmits(&drain(&mut engine));
    let key_frame = nwk::decode(&sent[0].1.payload, &[0; 16], 0).unwrap();
    let transport = security::key_transport_key(&DEFAULT_TC_LINK_KEY);
    let (command, _) = aps::parse(&key_frame.payload)
        .unwrap()
        .open(&transport, 0)
        .unwrap();
    assert_eq!(
        command.payload[..2],
        [aps::CMD_TRANSPORT_KEY, aps::KEY_TYPE_NETWORK]
    );
}

#[test]
fn a_device_with_its_own_link_key_may_rejoin_unsecured_while_pairing_is_closed() {
    let mut state = state();
    let mut far = device(FAR, ROUTER_CAPABILITY, false);
    far.link_key = Some([7; 16]);
    state.devices = vec![far];
    let mut engine = Engine::new(state, Limits::default(), 1_000, 7);
    drain(&mut engine);
    engine.handle(1_000, Input::Persisted);
    drain(&mut engine);
    engine.handle(
        2_000,
        Input::Received {
            psdu: &nwk_from(
                mac::Address::Extended(FAR.1),
                mac::Address::Short(0),
                command_header(FAR, 0, false, 1),
                FAR.1,
                0,
                &[nwk::CMD_REJOIN_REQUEST, ROUTER_CAPABILITY],
            ),
            lqi: 200,
            rssi: None,
        },
    );
    let sent = transmits(&drain(&mut engine));
    assert_eq!(sent.len(), 2, "response, then the key");
    let response = nwk::decode(&sent[0].1.payload, &[0; 16], 0).unwrap();
    assert_eq!(response.payload[3], 0);
    let key_frame = nwk::decode(&sent[1].1.payload, &[0; 16], 0).unwrap();
    let transport = security::key_transport_key(&[7; 16]);
    assert!(
        aps::parse(&key_frame.payload)
            .unwrap()
            .open(&transport, 0)
            .is_some()
    );
}

#[test]
fn unicasts_for_a_sleeping_child_are_relayed_and_kept_until_its_poll_succeeds() {
    let mut engine = mesh();
    engine.handle(1_001, Input::Tick);
    drain(&mut engine);
    // R1 hands the coordinator a frame for SLEEPY.
    let mut header = command_header(R1, SLEEPY.0, true, 5);
    header.command = false;
    let aps = aps::Frame {
        kind: aps::Kind::Data,
        delivery: aps::DELIVERY_UNICAST,
        ack_request: false,
        destination_endpoint: Some(1),
        group: None,
        cluster: 6,
        profile: 0x0104,
        source_endpoint: 1,
        counter: 3,
        payload: vec![0x01, 0x10, 0x02],
    }
    .encode();
    engine.handle(
        2_000,
        Input::Received {
            psdu: &nwk_from(
                mac::Address::Short(R1.0),
                mac::Address::Short(0),
                header,
                R1.1,
                1,
                &aps,
            ),
            lqi: 200,
            rssi: None,
        },
    );
    let outputs = drain(&mut engine);
    assert!(outputs.contains(&Output::SourceMatch(SourceMatch::AddShort(SLEEPY.0))));
    assert!(!outputs.iter().any(|o| matches!(o, Output::Indication(_))));
    let poll = mac_from_device(
        mac::Address::Short(SLEEPY.0),
        mac::Address::Short(0),
        mac::Kind::Command,
        vec![mac::CMD_DATA_REQUEST],
    );
    engine.handle(
        2_100,
        Input::Received {
            psdu: &poll,
            lqi: 200,
            rssi: None,
        },
    );
    let sent = transmits(&drain(&mut engine));
    assert_eq!(sent.len(), 1);
    let decoded = decode_sent(&sent[0].1);
    assert_eq!(decoded.header.source, R1.0, "the originator stays");
    assert_eq!(decoded.header.radius, 4);
    assert_eq!(
        decoded.auxiliary.unwrap().source,
        COORDINATOR,
        "secured per hop"
    );
    assert_eq!(decoded.payload, aps);
    // The child slept through it: the frame waits for the next poll.
    engine.handle(
        2_110,
        Input::TransmitDone {
            token: sent[0].0,
            acknowledged: false,
        },
    );
    let outputs = drain(&mut engine);
    assert!(outputs.contains(&Output::SourceMatch(SourceMatch::AddShort(SLEEPY.0))));
    engine.handle(
        2_200,
        Input::Received {
            psdu: &poll,
            lqi: 200,
            rssi: None,
        },
    );
    let again = transmits(&drain(&mut engine));
    assert_eq!(decode_sent(&again[0].1).payload, aps);
}

#[test]
fn leaving_to_rejoin_keeps_the_device_and_link_status_reports_both_costs() {
    let mut engine = mesh();
    engine.handle(1_001, Input::Tick);
    drain(&mut engine);
    // R1 lists the coordinator with an incoming cost of 3.
    let mut header = command_header(R1, nwk::BROADCAST_ROUTERS, true, 1);
    header.source_ieee = Some(R1.1);
    let link_status = [nwk::CMD_LINK_STATUS, 0x61, 0x00, 0x00, 0x13];
    engine.handle(
        2_000,
        Input::Received {
            psdu: &nwk_from(
                mac::Address::Short(R1.0),
                mac::Address::Short(0xffff),
                header,
                R1.1,
                1,
                &link_status,
            ),
            lqi: 170,
            rssi: None,
        },
    );
    drain(&mut engine);
    engine.handle(16_001, Input::Tick);
    let status = transmits(&drain(&mut engine))
        .iter()
        .map(|(_, f)| decode_sent(f))
        .find(|d| d.payload.first() == Some(&nwk::CMD_LINK_STATUS))
        .unwrap();
    // R1 only (the others were not heard), incoming cost 2 for LQI 170, outgoing 3.
    assert_eq!(
        status.payload,
        [nwk::CMD_LINK_STATUS, 0x61, 0x01, 0x10, 0x32]
    );

    // Each leave is a broadcast of its own, with its own NWK sequence number.
    let leave = |options: u8, counter: u32| {
        nwk_from(
            mac::Address::Short(R1.0),
            mac::Address::Short(0xffff),
            nwk::Header {
                sequence: counter as u8,
                ..command_header(R1, 0xfffd, true, 1)
            },
            R1.1,
            counter,
            &[nwk::CMD_LEAVE, options],
        )
    };
    engine.handle(
        17_000,
        Input::Received {
            psdu: &leave(0x20, 2),
            lqi: 200,
            rssi: None,
        },
    );
    assert!(
        !drain(&mut engine)
            .iter()
            .any(|o| matches!(o, Output::Left { .. }))
    );
    assert!(engine.device(R1.1).is_some());
    // A leave request asks its recipient to leave, which the coordinator does not, and a
    // command without its options byte is not a leave: the sender keeps its place.
    let bare = nwk_from(
        mac::Address::Short(R1.0),
        mac::Address::Short(0xffff),
        nwk::Header {
            sequence: 4,
            ..command_header(R1, 0xfffd, true, 1)
        },
        R1.1,
        4,
        &[nwk::CMD_LEAVE],
    );
    for (at, psdu) in [(17_050, leave(nwk::LEAVE_REQUEST, 3)), (17_060, bare)] {
        engine.handle(
            at,
            Input::Received {
                psdu: &psdu,
                lqi: 200,
                rssi: None,
            },
        );
        assert!(
            !drain(&mut engine)
                .iter()
                .any(|o| matches!(o, Output::Left { .. }))
        );
        assert!(engine.device(R1.1).is_some());
    }
    engine.handle(
        17_100,
        Input::Received {
            psdu: &leave(0x00, 5),
            lqi: 200,
            rssi: None,
        },
    );
    assert!(
        drain(&mut engine)
            .iter()
            .any(|o| matches!(o, Output::Left { ieee, .. } if *ieee == R1.1))
    );
}

#[test]
fn routers_heard_directly_are_reported_reachable_once_a_minute() {
    let mut engine = mesh();
    engine.handle(1_001, Input::Tick);
    drain(&mut engine);
    let link_status = |from: (u16, u64), hop: u64, counter: u32| {
        nwk_from(
            mac::Address::Short(from.0),
            mac::Address::Short(0xffff),
            nwk::Header {
                sequence: counter as u8,
                ..command_header(from, nwk::BROADCAST_ROUTERS, true, 1)
            },
            hop,
            counter,
            &[nwk::CMD_LINK_STATUS, 0x60],
        )
    };
    let heard = |engine: &mut Engine, at: u64, psdu: &[u8]| -> Vec<(u64, u8)> {
        engine.handle(
            at,
            Input::Received {
                psdu,
                lqi: 170,
                rssi: None,
            },
        );
        drain(engine)
            .into_iter()
            .filter_map(|o| match o {
                Output::Heard { ieee, lqi } => Some((ieee, lqi)),
                _ => None,
            })
            .collect()
    };
    // A router's link status, which carries no application frame, makes it reachable.
    assert_eq!(
        heard(&mut engine, 2_000, &link_status(R1, R1.1, 1)),
        [(R1.1, 170)]
    );
    // The next ones within a minute are not reported again; the first after it is.
    assert_eq!(heard(&mut engine, 17_000, &link_status(R1, R1.1, 2)), []);
    assert_eq!(heard(&mut engine, 61_999, &link_status(R1, R1.1, 3)), []);
    assert_eq!(
        heard(&mut engine, 62_000, &link_status(R1, R1.1, 4)),
        [(R1.1, 170)]
    );
    // A replayed frame proves nothing.
    assert_eq!(heard(&mut engine, 130_000, &link_status(R1, R1.1, 4)), []);
    // A frame from R2's address secured with R1's identity names neither of them.
    assert_eq!(heard(&mut engine, 130_100, &link_status(R2, R1.1, 5)), []);
    // A frame R1 relays for FAR names R1, the hop the coordinator heard, not FAR.
    let relayed = nwk_from(
        mac::Address::Short(R1.0),
        mac::Address::Short(0),
        nwk::Header {
            sequence: 9,
            ..command_header(FAR, 0, true, 5)
        },
        R1.1,
        6,
        &[nwk::CMD_ROUTE_RECORD, 1, R1.0 as u8, (R1.0 >> 8) as u8],
    );
    assert_eq!(heard(&mut engine, 130_200, &relayed), [(R1.1, 170)]);
    // A device that is not joined is never reported.
    let stranger = (0x2001, 0x0012_4b00_0000_00ff);
    assert_eq!(
        heard(&mut engine, 200_000, &link_status(stranger, stranger.1, 1)),
        []
    );
}

#[test]
fn a_device_that_associates_again_restarts_its_frame_counter() {
    let mut engine = started();
    let (short, key) = join(&mut engine, ROUTER_CAPABILITY);
    engine.handle(
        3_000,
        Input::Received {
            psdu: &secured_from_device(
                short,
                &key,
                500,
                0xfffd,
                announce(short, ROUTER_CAPABILITY),
            ),
            lqi: 180,
            rssi: None,
        },
    );
    drain(&mut engine);
    // After a factory reset the device joins again and counts from 0.
    let (short, key) = join(&mut engine, ROUTER_CAPABILITY);
    engine.handle(
        4_000,
        Input::Received {
            psdu: &secured_from_device(short, &key, 0, 0xfffd, announce(short, ROUTER_CAPABILITY)),
            lqi: 180,
            rssi: None,
        },
    );
    assert!(
        drain(&mut engine)
            .iter()
            .any(|o| matches!(o, Output::Indication(i) if i.cluster == 0x0013))
    );
}

#[test]
fn a_known_device_joining_anew_is_told_apart_from_a_rejoin() {
    let mut engine = started();
    let (router, key) = join(&mut engine, ROUTER_CAPABILITY);
    let anew = |outputs: &[Output], ieee: u64| {
        outputs.iter().find_map(|o| match o {
            Output::Rejoined {
                ieee: i,
                secured: false,
                anew,
                ..
            } if *i == ieee => Some(*anew),
            _ => None,
        })
    };
    // A reset device associates at the coordinator as a new one would: it gets its address
    // back and is reported as joined anew.
    let request = mac_from_device(
        mac::Address::Extended(DEVICE),
        mac::Address::Short(0),
        mac::Kind::Command,
        vec![mac::CMD_ASSOCIATION_REQUEST, ROUTER_CAPABILITY],
    );
    engine.handle(
        5_000,
        Input::Received {
            psdu: &request,
            lqi: 200,
            rssi: None,
        },
    );
    let outputs = drain(&mut engine);
    assert!(outputs.contains(&Output::Rejoined {
        ieee: DEVICE,
        short: router,
        secured: false,
        anew: true,
    }));
    // The same request repeated before the device polls for its answer is the same join.
    engine.handle(
        5_050,
        Input::Received {
            psdu: &request,
            lqi: 200,
            rssi: None,
        },
    );
    assert_eq!(anew(&drain(&mut engine), DEVICE), None);
    // Through a router: an unsecured join (Update Device status 0x01) of a known device is a
    // join anew, a Trust Center rejoin (status 0x03) is not.
    engine.handle(5_100, Input::Request(Request::Admit { seconds: 60 }));
    drain(&mut engine);
    let first = update_device(JOINER, 0x4321, 1);
    engine.handle(
        5_200,
        Input::Received {
            psdu: &secured_from_device(router, &key, 10, 0, first),
            lqi: 200,
            rssi: None,
        },
    );
    assert_eq!(anew(&drain(&mut engine), JOINER), None, "a new device");
    let reset = update_device_with(JOINER, 0x4321, 2, aps::UPDATE_UNSECURED_JOIN);
    engine.handle(
        5_300,
        Input::Received {
            psdu: &secured_from_device(router, &key, 11, 0, reset),
            lqi: 200,
            rssi: None,
        },
    );
    assert_eq!(anew(&drain(&mut engine), JOINER), Some(true));
    let rejoin = update_device_with(JOINER, 0x4321, 3, aps::UPDATE_TC_REJOIN);
    engine.handle(
        5_400,
        Input::Received {
            psdu: &secured_from_device(router, &key, 12, 0, rejoin),
            lqi: 200,
            rssi: None,
        },
    );
    assert_eq!(anew(&drain(&mut engine), JOINER), Some(false));
}

/// The router's command to the coordinator's APS layer, as `routed_joins_…` decodes it.
fn routed_command(sent: &[(u32, mac::Frame)], key: &security::Key) -> Option<u8> {
    let decoded = nwk::decode(&sent.last()?.1.payload, key, 0).ok()?;
    let parsed = aps::parse(&decoded.payload)?;
    if parsed.security.is_none() {
        return parsed.frame.payload.first().copied();
    }
    parsed
        .open(&DEFAULT_TC_LINK_KEY, COORDINATOR)
        .and_then(|(frame, _)| frame.payload.first().copied())
}

#[test]
fn a_required_install_code_refuses_direct_and_routed_joins_without_one() {
    let mut engine = started();
    let capability = mac::CAP_DEVICE_TYPE_FFD
        | mac::CAP_MAINS_POWER
        | mac::CAP_RX_ON_WHEN_IDLE
        | mac::CAP_ALLOCATE_ADDRESS;
    let (router, key) = join(&mut engine, capability);
    // Devices already in the network stay; the rule applies to new ones.
    engine.set_policy(Policy {
        install_codes_required: true,
        ..Policy::default()
    });
    assert!(engine.device(DEVICE).is_some());

    // Pairing is still open, but a device without an install code is refused.
    let request = mac_from_device(
        mac::Address::Extended(JOINER),
        mac::Address::Short(0),
        mac::Kind::Command,
        vec![mac::CMD_ASSOCIATION_REQUEST, mac::CAP_ALLOCATE_ADDRESS],
    );
    engine.handle(
        3_000,
        Input::Received {
            psdu: &request,
            lqi: 200,
            rssi: None,
        },
    );
    drain(&mut engine);
    let poll = mac_from_device(
        mac::Address::Extended(JOINER),
        mac::Address::Short(0),
        mac::Kind::Command,
        vec![mac::CMD_DATA_REQUEST],
    );
    engine.handle(
        3_100,
        Input::Received {
            psdu: &poll,
            lqi: 200,
            rssi: None,
        },
    );
    let frames = transmits(&drain(&mut engine));
    assert_eq!(frames[0].1.payload[0], mac::CMD_ASSOCIATION_RESPONSE);
    assert_eq!(frames[0].1.payload[3], 0x02, "access denied");
    assert!(engine.device(JOINER).is_none());

    // Through a router, the Trust Center asks the router to remove it.
    engine.handle(3_200, Input::Request(Request::Admit { seconds: 60 }));
    drain(&mut engine);
    let update = update_device(JOINER, 0x4321, 1);
    engine.handle(
        3_300,
        Input::Received {
            psdu: &secured_from_device(router, &key, 10, 0, update),
            lqi: 200,
            rssi: None,
        },
    );
    let sent = transmits(&drain(&mut engine));
    assert!(engine.device(JOINER).is_none());
    assert_eq!(routed_command(&sent, &key), Some(aps::CMD_REMOVE_DEVICE));

    // With its install code it is admitted.
    assert!(engine.install_code(JOINER, [9; 16]));
    let update = update_device(JOINER, 0x4321, 2);
    engine.handle(
        3_400,
        Input::Received {
            psdu: &secured_from_device(router, &key, 11, 0, update),
            lqi: 200,
            rssi: None,
        },
    );
    let sent = transmits(&drain(&mut engine));
    assert!(engine.device(JOINER).is_some());
    assert_eq!(routed_command(&sent, &key), Some(aps::CMD_TUNNEL));
}

#[test]
fn trust_center_rejoins_without_a_device_key_follow_the_policy() {
    let mut engine = started();
    let capability = mac::CAP_DEVICE_TYPE_FFD
        | mac::CAP_MAINS_POWER
        | mac::CAP_RX_ON_WHEN_IDLE
        | mac::CAP_ALLOCATE_ADDRESS;
    let (router, key) = join(&mut engine, capability);
    engine.handle(2_900, Input::Request(Request::Admit { seconds: 60 }));
    drain(&mut engine);
    let update = update_device(JOINER, 0x4321, 1);
    engine.handle(
        3_000,
        Input::Received {
            psdu: &secured_from_device(router, &key, 10, 0, update),
            lqi: 200,
            rssi: None,
        },
    );
    drain(&mut engine);
    assert!(engine.device(JOINER).is_some());
    engine.handle(3_100, Input::Request(Request::PermitJoin { seconds: 0 }));
    engine.handle(3_100, Input::Request(Request::Admit { seconds: 0 }));
    drain(&mut engine);

    // Pairing closed: the known device holds no key of its own, so its unsecured rejoin
    // through the router gets no network key, and it keeps its place in the network.
    let rejoin = update_device_with(JOINER, 0x4321, 2, aps::UPDATE_TC_REJOIN);
    engine.handle(
        3_200,
        Input::Received {
            psdu: &secured_from_device(router, &key, 11, 0, rejoin),
            lqi: 200,
            rssi: None,
        },
    );
    let sent = transmits(&drain(&mut engine));
    assert_ne!(routed_command(&sent, &key), Some(aps::CMD_TUNNEL));
    assert_ne!(routed_command(&sent, &key), Some(aps::CMD_REMOVE_DEVICE));
    assert!(engine.device(JOINER).is_some());

    // Allowed by the policy, it receives the network key through the router.
    engine.set_policy(Policy {
        unsecured_rejoins: true,
        ..Policy::default()
    });
    let rejoin = update_device_with(JOINER, 0x4321, 3, aps::UPDATE_TC_REJOIN);
    engine.handle(
        3_300,
        Input::Received {
            psdu: &secured_from_device(router, &key, 12, 0, rejoin),
            lqi: 200,
            rssi: None,
        },
    );
    let sent = transmits(&drain(&mut engine));
    assert_eq!(routed_command(&sent, &key), Some(aps::CMD_TUNNEL));
}

#[test]
fn an_allowed_unsecured_rejoin_at_the_coordinator_is_admitted_while_pairing_is_closed() {
    let mut engine = mesh();
    engine.handle(1_001, Input::Tick);
    drain(&mut engine);
    engine.set_policy(Policy {
        unsecured_rejoins: true,
        ..Policy::default()
    });
    let unsecured = nwk_from(
        mac::Address::Extended(SLEEPY.1),
        mac::Address::Short(0),
        command_header(SLEEPY, 0, false, 1),
        SLEEPY.1,
        0,
        &[nwk::CMD_REJOIN_REQUEST, mac::CAP_ALLOCATE_ADDRESS],
    );
    engine.handle(
        3_000,
        Input::Received {
            psdu: &unsecured,
            lqi: 200,
            rssi: None,
        },
    );
    drain(&mut engine);
    let poll = mac_from_device(
        mac::Address::Extended(SLEEPY.1),
        mac::Address::Short(0),
        mac::Kind::Command,
        vec![mac::CMD_DATA_REQUEST],
    );
    engine.handle(
        3_100,
        Input::Received {
            psdu: &poll,
            lqi: 200,
            rssi: None,
        },
    );
    let sent = transmits(&drain(&mut engine));
    let decoded = nwk::decode(&sent[0].1.payload, &[0; 16], 0).unwrap();
    assert_eq!(decoded.payload[0], nwk::CMD_REJOIN_RESPONSE);
    assert_eq!(decoded.payload[3], 0, "admitted");
}

/// The Mgmt_NWK_Update_req in a frame the coordinator sent: NWK destination, ZDO payload.
fn channel_notice(frame: &mac::Frame) -> Option<(u16, Vec<u8>)> {
    let decoded = decode_sent(frame);
    if decoded.header.command {
        return None;
    }
    let parsed = aps::parse(&decoded.payload)?;
    (parsed.security.is_none()
        && parsed.frame.kind == aps::Kind::Data
        && parsed.frame.cluster == 0x0038
        && parsed.frame.profile == 0)
        .then_some((decoded.header.destination, parsed.frame.payload))
}
fn change_channel(engine: &mut Engine, at: u64, channel: u8, handle: u32) -> Vec<Output> {
    engine.handle(
        at,
        Input::Request(Request::ChangeChannel { channel, handle }),
    );
    drain(engine)
}
fn poll_from(short: u16) -> Vec<u8> {
    mac_from_device(
        mac::Address::Short(short),
        mac::Address::Short(0),
        mac::Kind::Command,
        vec![mac::CMD_DATA_REQUEST],
    )
}
/// Drive the engine by its own deadlines until `until`; every output on the way.
fn run_until(engine: &mut Engine, until: u64) -> Vec<Output> {
    let mut outputs = drain(engine);
    loop {
        let next = engine.next_deadline();
        if next > until {
            return outputs;
        }
        engine.handle(next, Input::Tick);
        outputs.extend(drain(engine));
    }
}

#[test]
fn a_channel_change_is_recorded_announced_to_sleeping_children_and_then_made() {
    let mut engine = mesh();
    engine.handle(1_001, Input::Tick);
    drain(&mut engine);
    for channel in [27, 10] {
        assert_eq!(
            change_channel(&mut engine, 1_500, channel, 1),
            [Output::Confirm {
                handle: 1,
                outcome: Outcome::Rejected("channel must be 11 to 26")
            }]
        );
    }
    // The current channel needs no change and writes nothing.
    assert_eq!(
        change_channel(&mut engine, 1_600, 15, 2),
        [Output::Confirm {
            handle: 2,
            outcome: Outcome::Delivered
        }]
    );

    let outputs = change_channel(&mut engine, 2_000, 20, 7);
    // The intent is written before anything announces it.
    let intent = Some(ChannelChange {
        channel: 20,
        update_id: 1,
    });
    let persist = outputs
        .iter()
        .position(|o| {
            matches!(o, Output::Persist(s) if s.channel_change == intent && s.network.channel == 15)
        })
        .expect("durable intent");
    let first = outputs
        .iter()
        .position(|o| matches!(o, Output::Transmit { .. }))
        .expect("first announcement");
    assert!(persist < first, "{outputs:?}");
    let sent = transmits(&outputs);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].1.destination, mac::Address::Short(0xffff));
    let (destination, payload) = channel_notice(&sent[0].1).expect("Mgmt_NWK_Update_req");
    assert_eq!(destination, nwk::BROADCAST_ALL);
    assert_eq!(
        payload[1..],
        [0, 0, 0x10, 0, 0xfe, 1],
        "channel 20, update ID 1"
    );
    // The sleeping child of the coordinator gets a copy when it polls.
    assert!(outputs.contains(&Output::SourceMatch(SourceMatch::AddShort(SLEEPY.0))));
    assert_eq!(
        change_channel(&mut engine, 2_100, 25, 8),
        [Output::Confirm {
            handle: 8,
            outcome: Outcome::Rejected("a channel change is in progress")
        }]
    );

    // Four more announcements, one second apart, still on the old channel; the coordinator
    // then waits for the copy its sleeping child has not fetched yet.
    let outputs = run_until(&mut engine, 7_050);
    assert!(
        !outputs.iter().any(|o| matches!(o, Output::Channel(_))),
        "{outputs:?}"
    );
    let announcements = transmits(&outputs)
        .iter()
        .filter(|(_, f)| f.destination == mac::Address::Short(0xffff))
        .filter_map(|(_, f)| channel_notice(f))
        .inspect(|(_, payload)| assert_eq!(payload[1..], [0, 0, 0x10, 0, 0xfe, 1]))
        .count();
    assert_eq!(announcements + 1, usize::from(CHANNEL_BROADCASTS));
    assert_eq!(engine.state().network.channel, 15);

    engine.handle(
        7_100,
        Input::Received {
            psdu: &poll_from(SLEEPY.0),
            lqi: 150,
            rssi: None,
        },
    );
    let outputs = drain(&mut engine);
    let copy = transmits(&outputs);
    assert_eq!(copy.len(), 1);
    assert_eq!(copy[0].1.destination, mac::Address::Short(SLEEPY.0));
    let (destination, payload) = channel_notice(&copy[0].1).expect("copy of the announcement");
    assert_eq!(destination, nwk::BROADCAST_ALL);
    assert_eq!(payload[1..], [0, 0, 0x10, 0, 0xfe, 1]);
    assert!(!outputs.iter().any(|o| matches!(o, Output::Channel(_))));
    engine.handle(
        7_101,
        Input::TransmitDone {
            token: copy[0].0,
            acknowledged: true,
        },
    );
    let outputs = drain(&mut engine);
    let moved = outputs
        .iter()
        .position(|o| {
            matches!(o, Output::Persist(s) if s.network.channel == 20
                && s.network.update_id == 1
                && s.channel_change.is_none())
        })
        .expect("the move is written");
    let channel = outputs
        .iter()
        .position(|o| *o == Output::Channel(20))
        .expect("the radio moves");
    let confirm = outputs
        .iter()
        .position(|o| {
            *o == Output::Confirm {
                handle: 7,
                outcome: Outcome::Delivered,
            }
        })
        .expect("the request is confirmed");
    assert!(moved < channel && channel < confirm, "{outputs:?}");
    assert_eq!(engine.state().network.channel, 20);
    // Beacons carry the new update ID.
    engine.handle(
        7_200,
        Input::Received {
            psdu: &[0x03, 0x08, 0x5a, 0xff, 0xff, 0xff, 0xff, 0x07],
            lqi: 200,
            rssi: None,
        },
    );
    let beacon = transmits(&drain(&mut engine));
    assert_eq!(beacon[0].1.kind, mac::Kind::Beacon);
    assert_eq!(beacon[0].1.payload.last(), Some(&1), "nwkUpdateId");
}

#[test]
fn a_channel_change_interrupted_by_a_restart_is_announced_again_and_completed() {
    let mut engine = mesh();
    engine.handle(1_001, Input::Tick);
    drain(&mut engine);
    let intent = change_channel(&mut engine, 2_000, 20, 7)
        .into_iter()
        .find_map(|o| match o {
            Output::Persist(s) if s.channel_change.is_some() => Some(s),
            _ => None,
        })
        .unwrap();
    // The process stopped after writing the intent; a new engine starts from it.
    let mut restarted = Engine::new(State::clone(&intent), Limits::default(), 50_000, 11);
    let outputs = drain(&mut restarted);
    assert!(
        matches!(&outputs[..], [Output::Persist(s)] if s.channel_change == intent.channel_change),
        "{outputs:?}"
    );
    assert!(
        transmits(&outputs).is_empty(),
        "nothing before a reservation"
    );
    restarted.handle(50_000, Input::Persisted);
    let outputs = run_until(&mut restarted, 70_000);
    let announcements = transmits(&outputs)
        .iter()
        .filter(|(_, f)| f.destination == mac::Address::Short(0xffff))
        .filter_map(|(_, f)| channel_notice(f))
        .inspect(|(_, payload)| {
            assert_eq!(payload[1..], [0, 0, 0x10, 0, 0xfe, 1], "the same update ID")
        })
        .count();
    assert_eq!(announcements, usize::from(CHANNEL_BROADCASTS));
    assert!(outputs.contains(&Output::Channel(20)), "{outputs:?}");
    assert!(
        !outputs.iter().any(|o| matches!(o, Output::Confirm { .. })),
        "no request waits for a resumed change"
    );
    // The sleeping child never polled: the move waited until its copy expired.
    let moved = outputs
        .iter()
        .position(|o| *o == Output::Channel(20))
        .unwrap();
    let expired_copy = outputs[..moved]
        .iter()
        .filter(|o| **o == Output::SourceMatch(SourceMatch::RemoveShort(SLEEPY.0)))
        .count();
    assert_eq!(expired_copy, 1, "{outputs:?}");
    assert_eq!(restarted.state().network.channel, 20);
    assert_eq!(restarted.state().network.update_id, 1);
    assert!(restarted.state().channel_change.is_none());
}

#[test]
fn incoming_counters_are_written_within_a_minute_and_survive_a_restart() {
    let mut engine = started();
    let (short, key) = join(&mut engine, ROUTER_CAPABILITY);
    let frame = |counter| {
        secured_from_device(
            short,
            &key,
            counter,
            0xfffd,
            announce(short, ROUTER_CAPABILITY),
        )
    };
    engine.handle(
        3_000,
        Input::Received {
            psdu: &frame(500),
            lqi: 180,
            rssi: None,
        },
    );
    drain(&mut engine);
    assert_eq!(engine.state().incoming.get(&DEVICE), Some(&500));
    engine.handle(
        4_000,
        Input::Received {
            psdu: &frame(501),
            lqi: 180,
            rssi: None,
        },
    );
    assert!(
        drain(&mut engine)
            .iter()
            .all(|o| !matches!(o, Output::Persist(_))),
        "a counter alone is not written at once"
    );
    // The write comes at the latest a minute after the counter first advanced unwritten.
    let outputs = run_until(&mut engine, 4_000 + FRESHNESS_MS);
    let saved = outputs
        .iter()
        .find_map(|o| match o {
            Output::Persist(s) => Some(s.clone()),
            _ => None,
        })
        .expect("freshness written");
    assert_eq!(saved.incoming.get(&DEVICE), Some(&501));
    // Without new frames nothing more is written.
    let outputs = run_until(&mut engine, 4_000 + 3 * FRESHNESS_MS);
    assert!(
        !outputs.iter().any(|o| matches!(o, Output::Persist(_))),
        "{outputs:?}"
    );

    // A restart from the written state rejects the frames heard before it.
    let mut restarted = Engine::new(*saved, Limits::default(), 300_000, 3);
    drain(&mut restarted);
    restarted.handle(300_000, Input::Persisted);
    drain(&mut restarted);
    let dropped = restarted.dropped;
    restarted.handle(
        300_001,
        Input::Received {
            psdu: &frame(501),
            lqi: 180,
            rssi: None,
        },
    );
    assert!(
        drain(&mut restarted).is_empty(),
        "a replayed frame is dropped"
    );
    assert_eq!(restarted.dropped, dropped + 1);
    restarted.handle(
        300_002,
        Input::Received {
            psdu: &frame(502),
            lqi: 180,
            rssi: None,
        },
    );
    assert!(
        drain(&mut restarted)
            .iter()
            .any(|o| matches!(o, Output::Indication(i) if i.cluster == 0x0013)),
        "a newer frame is accepted"
    );

    // A device that associates again counts from zero; its old counter is not kept.
    let (short, key) = join(&mut restarted, ROUTER_CAPABILITY);
    assert_eq!(restarted.state().incoming.get(&DEVICE), None);
    restarted.handle(
        310_000,
        Input::Received {
            psdu: &secured_from_device(short, &key, 0, 0xfffd, announce(short, ROUTER_CAPABILITY)),
            lqi: 180,
            rssi: None,
        },
    );
    drain(&mut restarted);
    assert_eq!(restarted.state().incoming.get(&DEVICE), Some(&0));
}

#[test]
fn senders_that_are_not_joined_are_checked_but_not_written() {
    let mut engine = mesh();
    engine.handle(1_001, Input::Tick);
    drain(&mut engine);
    const STRANGER: u64 = 0x0012_4b00_0000_0bad;
    let status = [nwk::CMD_NETWORK_STATUS, nwk::STATUS_NO_ROUTE, 0x03, 0x10];
    // A neighbor secures with an identity that is in no device record.
    let frame = |counter| {
        nwk_from(
            mac::Address::Short(R1.0),
            mac::Address::Short(0),
            command_header(R1, 0, true, 1),
            STRANGER,
            counter,
            &status,
        )
    };
    engine.handle(
        2_000,
        Input::Received {
            psdu: &frame(9),
            lqi: 150,
            rssi: None,
        },
    );
    drain(&mut engine);
    let dropped = engine.dropped;
    engine.handle(
        2_001,
        Input::Received {
            psdu: &frame(9),
            lqi: 150,
            rssi: None,
        },
    );
    assert_eq!(engine.dropped, dropped + 1, "replays are still refused");
    assert!(engine.state().incoming.is_empty());
    let outputs = run_until(&mut engine, 2_001 + 2 * FRESHNESS_MS);
    assert!(
        !outputs.iter().any(|o| matches!(o, Output::Persist(_))),
        "{outputs:?}"
    );
}

#[path = "tests/joining.rs"]
mod joining;
#[path = "tests/network.rs"]
mod network;

const ROUTER: u8 = mac::CAP_DEVICE_TYPE_FFD
    | mac::CAP_MAINS_POWER
    | mac::CAP_RX_ON_WHEN_IDLE
    | mac::CAP_ALLOCATE_ADDRESS;

#[test]
fn a_replayed_link_key_secured_aps_frame_is_refused_also_after_a_restart() {
    let mut engine = started();
    let (router, key) = join(&mut engine, ROUTER);
    engine.handle(2_900, Input::Request(Request::Admit { seconds: 60 }));
    drain(&mut engine);
    // The router reports JOINER joining, leaving and joining again, each report newer.
    let reports = [
        (3_000, 10, 1, aps::UPDATE_UNSECURED_JOIN),
        (3_100, 11, 2, aps::UPDATE_LEFT),
        (3_200, 12, 3, aps::UPDATE_UNSECURED_JOIN),
    ];
    for (at, nwk_counter, aps_counter, status) in reports {
        let update = update_device_with(JOINER, 0x4321, aps_counter, status);
        engine.handle(
            at,
            Input::Received {
                psdu: &secured_from_device(router, &key, nwk_counter, 0, update),
                lqi: 200,
                rssi: None,
            },
        );
        drain(&mut engine);
    }
    assert!(engine.device(JOINER).is_some());
    assert_eq!(engine.state().aps_incoming.get(&DEVICE), Some(&3));
    // The old "left" report again, under a fresh NWK counter: refused, the device stays.
    let replay = |engine: &mut Engine, at: u64, nwk_counter: u32| {
        let dropped = engine.dropped;
        let left = update_device_with(JOINER, 0x4321, 2, aps::UPDATE_LEFT);
        engine.handle(
            at,
            Input::Received {
                psdu: &secured_from_device(router, &key, nwk_counter, 0, left),
                lqi: 200,
                rssi: None,
            },
        );
        let outputs = drain(engine);
        assert!(!outputs.iter().any(|o| matches!(o, Output::Left { .. })));
        assert!(engine.device(JOINER).is_some());
        assert_eq!(engine.dropped, dropped + 1);
    };
    replay(&mut engine, 30_000, 13);
    // The counter is written with the NWK ones and refuses the replay after a restart.
    let written = run_until(&mut engine, 30_000 + FRESHNESS_MS + 1)
        .into_iter()
        .filter_map(|o| match o {
            Output::Persist(state) => Some(state),
            _ => None,
        })
        .next_back()
        .expect("the advanced counters are written within a minute");
    assert_eq!(written.aps_incoming.get(&DEVICE), Some(&3));
    let mut restarted = Engine::new(*written, Limits::default(), 100_000, 7);
    drain(&mut restarted);
    restarted.handle(100_000, Input::Persisted);
    replay(&mut restarted, 100_100, 14);
}

#[test]
fn an_aps_frame_naming_another_sender_than_its_originator_is_refused() {
    let mut engine = started();
    let (router, key) = join(&mut engine, ROUTER);
    engine.handle(2_900, Input::Request(Request::Admit { seconds: 60 }));
    drain(&mut engine);
    // The router's Update Device, its APS nonce naming another device.
    let mut payload = vec![aps::CMD_UPDATE_DEVICE];
    payload.extend(JOINER.to_le_bytes());
    payload.extend(0x4321u16.to_le_bytes());
    payload.push(aps::UPDATE_UNSECURED_JOIN);
    let update = aps::Frame {
        kind: aps::Kind::Command,
        delivery: aps::DELIVERY_UNICAST,
        ack_request: false,
        destination_endpoint: None,
        group: None,
        cluster: 0,
        profile: 0,
        source_endpoint: 0,
        counter: 1,
        payload,
    }
    .encode_secured(&DEFAULT_TC_LINK_KEY, security::KEY_ID_DATA, 1, JOINER);
    let dropped = engine.dropped;
    engine.handle(
        3_000,
        Input::Received {
            psdu: &secured_from_device(router, &key, 10, 0, update),
            lqi: 200,
            rssi: None,
        },
    );
    assert!(transmits(&drain(&mut engine)).is_empty());
    assert!(engine.device(JOINER).is_none());
    assert_eq!(engine.dropped, dropped + 1);
}

#[test]
fn the_frame_counter_stops_before_its_last_value_and_says_so_once() {
    let mut near = state();
    near.counter_reserved = u32::MAX - 40;
    let mut engine = Engine::new(near, Limits::default(), 1_000, 7);
    let outputs = drain(&mut engine);
    assert!(matches!(&outputs[..], [Output::Persist(s)] if s.counter_reserved == u32::MAX));
    engine.handle(1_000, Input::Persisted);
    let (short, key) = join(&mut engine, ROUTER);
    let mut counters = vec![];
    let mut exhausted = 0;
    for handle in 0..60 {
        let outputs = data_to(&mut engine, 5_000 + u64::from(handle), short, handle);
        exhausted += outputs
            .iter()
            .filter(|o| matches!(o, Output::CounterExhausted))
            .count();
        for (_, frame) in transmits(&outputs) {
            if let Ok(decoded) = nwk::decode(&frame.payload, &key, 0)
                && let Some(auxiliary) = decoded.auxiliary
            {
                counters.push(auxiliary.counter);
            }
        }
    }
    assert_eq!(exhausted, 1, "the exhaustion is reported once");
    assert_eq!(counters.iter().max(), Some(&(u32::MAX - 1)));
    assert!(!counters.contains(&u32::MAX));
}

#[test]
fn link_status_lists_more_routers_than_one_frame_holds_over_several_frames() {
    let routers: Vec<(u16, u64)> = (0..25u16)
        .map(|i| (0x2019 - i, 0x0012_4b00_0000_1000 + u64::from(i)))
        .collect();
    let mut state = state();
    state.devices = routers
        .iter()
        .map(|&at| device(at, ROUTER_CAPABILITY, true))
        .collect();
    let mut engine = Engine::new(state, Limits::default(), 1_000, 7);
    drain(&mut engine);
    engine.handle(1_000, Input::Persisted);
    engine.handle(1_001, Input::Tick);
    drain(&mut engine);
    // Each router is heard by its own link status.
    for (i, &router) in routers.iter().enumerate() {
        let header = command_header(router, nwk::BROADCAST_ROUTERS, true, 1);
        engine.handle(
            2_000 + i as u64,
            Input::Received {
                psdu: &nwk_from(
                    mac::Address::Short(router.0),
                    mac::Address::Short(0xffff),
                    header,
                    router.1,
                    1,
                    &[nwk::CMD_LINK_STATUS, 0x60],
                ),
                lqi: 200,
                rssi: None,
            },
        );
        drain(&mut engine);
    }
    engine.handle(16_001, Input::Tick);
    let statuses: Vec<Vec<u8>> = transmits(&drain(&mut engine))
        .iter()
        .map(|(_, f)| decode_sent(f).payload)
        .filter(|p| p.first() == Some(&nwk::CMD_LINK_STATUS))
        .collect();
    assert_eq!(statuses.len(), 2, "{statuses:?}");
    assert_eq!(
        statuses[0][1],
        20 | nwk::LINK_STATUS_FIRST_FRAME,
        "the first frame holds 20 entries"
    );
    assert_eq!(statuses[1][1], 5 | nwk::LINK_STATUS_LAST_FRAME);
    let listed: Vec<u16> = statuses
        .iter()
        .flat_map(|p| p[2..].chunks(3).map(|e| u16::from_le_bytes([e[0], e[1]])))
        .collect();
    let mut expected: Vec<u16> = routers.iter().map(|r| r.0).collect();
    expected.sort_unstable();
    assert_eq!(listed, expected, "every router, in address order");
}

/// A link-key secured APS command from DEVICE.
fn link_command(key: &security::Key, aps_counter: u32, payload: Vec<u8>) -> Vec<u8> {
    aps::Frame {
        kind: aps::Kind::Command,
        delivery: aps::DELIVERY_UNICAST,
        ack_request: false,
        destination_endpoint: None,
        group: None,
        cluster: 0,
        profile: 0,
        source_endpoint: 0,
        counter: aps_counter as u8,
        payload,
    }
    .encode_secured(key, security::KEY_ID_DATA, aps_counter, DEVICE)
}

#[test]
fn the_aps_counter_starts_again_with_a_new_link_key_and_a_new_join() {
    let mut engine = started();
    let (short, key) = join(&mut engine, ROUTER);
    let request = || vec![aps::CMD_REQUEST_KEY, aps::KEY_TYPE_TC_LINK];
    // Counter 9 under the well-known key asks for a link key of its own.
    engine.handle(
        3_000,
        Input::Received {
            psdu: &secured_from_device(
                short,
                &key,
                5,
                0,
                link_command(&DEFAULT_TC_LINK_KEY, 9, request()),
            ),
            lqi: 200,
            rssi: None,
        },
    );
    let sent = transmits(&drain(&mut engine));
    let decoded = nwk::decode(&sent[0].1.payload, &key, 0).unwrap();
    let kt = security::key_transport_key(&DEFAULT_TC_LINK_KEY);
    let (transport, _) = aps::parse(&decoded.payload)
        .unwrap()
        .open(&kt, COORDINATOR)
        .unwrap();
    let link: security::Key = transport.payload[2..18].try_into().unwrap();
    // The new key starts its counter at 0, below the 9 heard under the old one.
    let mut verify = vec![aps::CMD_VERIFY_KEY, aps::KEY_TYPE_TC_LINK];
    verify.extend(DEVICE.to_le_bytes());
    verify.extend(security::hmac(&link, &[0x03]));
    engine.handle(
        3_100,
        Input::Received {
            psdu: &secured_from_device(short, &key, 6, 0, link_command(&link, 0, verify)),
            lqi: 200,
            rssi: None,
        },
    );
    let sent = transmits(&drain(&mut engine));
    let decoded = nwk::decode(&sent[0].1.payload, &key, 0).unwrap();
    let (confirm, _) = aps::parse(&decoded.payload)
        .unwrap()
        .open(&link, COORDINATOR)
        .unwrap();
    assert_eq!(
        confirm.payload[..3],
        [aps::CMD_CONFIRM_KEY, 0x00, aps::KEY_TYPE_TC_LINK]
    );
    assert_eq!(engine.state().aps_incoming.get(&DEVICE), Some(&0));
    // Associating anew restarts its counters; it keeps its link key and counts from 0 again.
    let (short, key) = join(&mut engine, ROUTER);
    assert_eq!(engine.state().aps_incoming.get(&DEVICE), None);
    engine.handle(
        5_000,
        Input::Received {
            psdu: &secured_from_device(short, &key, 0, 0, link_command(&link, 0, request())),
            lqi: 200,
            rssi: None,
        },
    );
    let sent = transmits(&drain(&mut engine));
    assert_eq!(sent.len(), 1, "a new link key is transported");
}

/// A device with its own link key that is factory reset associates again holding only the
/// default key. Its link key request under that key gets a new key of its own, sent under the
/// default key (on the SLZB-Ultima3 on 2026-10-20 an IKEA bulb whose request was dropped left
/// the network 21 s after joining); its former key no longer opens its frames.
#[test]
fn a_factory_reset_device_that_associates_again_gets_a_new_link_key_under_the_default_key() {
    let mut engine = started();
    let (short, key) = join(&mut engine, ROUTER);
    let request = || vec![aps::CMD_REQUEST_KEY, aps::KEY_TYPE_TC_LINK];
    let transport = security::key_transport_key(&DEFAULT_TC_LINK_KEY);
    let issued = |engine: &mut Engine| -> Option<security::Key> {
        let sent = transmits(&drain(engine));
        let decoded = nwk::decode(&sent.first()?.1.payload, &key, 0).ok()?;
        let (command, _) = aps::parse(&decoded.payload)?.open(&transport, COORDINATOR)?;
        command.payload.get(2..18)?.try_into().ok()
    };
    engine.handle(
        3_000,
        Input::Received {
            psdu: &secured_from_device(
                short,
                &key,
                5,
                0,
                link_command(&DEFAULT_TC_LINK_KEY, 9, request()),
            ),
            lqi: 200,
            rssi: None,
        },
    );
    let first = issued(&mut engine).expect("a link key of its own");
    // Reset, it associates again and asks under the default key.
    let (short, key) = join(&mut engine, ROUTER);
    engine.handle(
        5_000,
        Input::Received {
            psdu: &secured_from_device(
                short,
                &key,
                0,
                0,
                link_command(&DEFAULT_TC_LINK_KEY, 0, request()),
            ),
            lqi: 200,
            rssi: None,
        },
    );
    let second = issued(&mut engine).expect("a new link key under the default key");
    assert_ne!(second, first);
    assert_eq!(engine.device(DEVICE).and_then(|d| d.link_key), Some(second));
    // The former key opens nothing any more.
    engine.handle(
        5_100,
        Input::Received {
            psdu: &secured_from_device(short, &key, 1, 0, link_command(&first, 1, request())),
            lqi: 200,
            rssi: None,
        },
    );
    assert!(transmits(&drain(&mut engine)).is_empty());
}

/// The network key follows an association under the key the device joins with, never its own,
/// so a known device associates only while pairing is open, or while it is closed when known
/// devices may take the key under the well-known one (allow_unsecured_rejoins).
#[test]
fn a_known_device_associates_only_while_pairing_is_open_or_unsecured_rejoins_are_allowed() {
    let mut engine = started();
    let (short, _) = join(&mut engine, ROUTER_CAPABILITY);
    // join opened pairing for 60 s at 2 s.
    assert_eq!(
        association_status(&mut engine, DEVICE, ROUTER_CAPABILITY, 63_000),
        0x02
    );
    assert_eq!(engine.device(DEVICE).map(|d| d.short), Some(short));
    engine.set_policy(Policy {
        unsecured_rejoins: true,
        ..Policy::default()
    });
    assert_eq!(
        association_status(&mut engine, DEVICE, ROUTER_CAPABILITY, 64_000),
        0
    );
}

/// A sleepy child of the coordinator that takes a router as its parent without the router
/// reporting the rejoin sends its next unicast to the coordinator through that router. From
/// then on frames for it go by the route at once instead of waiting for polls that never come
/// (SLZB-Ultima3, 2026-10-20: a SONOFF sensor's reports went unanswered for half an hour after it
/// moved to the network's Z-Stack router). A broadcast of the child that a router repeats does
/// not move it.
#[test]
fn a_child_whose_unicast_comes_through_a_router_is_reached_by_the_route() {
    let mut engine = mesh();
    engine.handle(1_001, Input::Tick);
    drain(&mut engine);
    let held = |outputs: &[Output]| {
        outputs.contains(&Output::SourceMatch(SourceMatch::AddShort(SLEEPY.0)))
            && transmits(outputs).is_empty()
    };
    assert!(
        held(&data_to(&mut engine, 2_000, SLEEPY.0, 1)),
        "waits for the child's poll"
    );
    let mut header = command_header(SLEEPY, 0, true, 29);
    header.command = false;
    let report = aps::Frame {
        kind: aps::Kind::Data,
        delivery: aps::DELIVERY_UNICAST,
        ack_request: false,
        destination_endpoint: Some(1),
        group: None,
        cluster: 0x0402,
        profile: 0x0104,
        source_endpoint: 1,
        counter: 7,
        payload: vec![0x18, 0x01, 0x0a, 0x00, 0x00, 0x29, 0x10, 0x09],
    }
    .encode();
    // R1 repeats a broadcast of SLEEPY: SLEEPY is still the coordinator's child.
    let mut broadcast = header.clone();
    broadcast.destination = 0xfffd;
    let repeated = nwk_from(
        mac::Address::Short(R1.0),
        mac::Address::Short(0xffff),
        broadcast,
        R1.1,
        40,
        &report,
    );
    received(&mut engine, 2_500, &repeated);
    assert!(engine.device(SLEEPY.1).is_some_and(|d| d.child));
    // SLEEPY's report to the coordinator comes through R1: R1 is its parent now.
    let through = nwk_from(
        mac::Address::Short(R1.0),
        mac::Address::Short(0),
        header,
        R1.1,
        41,
        &report,
    );
    received(&mut engine, 3_000, &through);
    assert!(engine.device(SLEEPY.1).is_some_and(|d| !d.child));
    let after = data_to(&mut engine, 3_100, SLEEPY.0, 2);
    let sent = transmits(&after);
    assert_eq!(sent.len(), 1, "{after:?}");
    assert_eq!(sent[0].1.destination, mac::Address::Short(R1.0));
    assert_eq!(decode_sent(&sent[0].1).header.destination, SLEEPY.0);
}

/// FAR held without its address, with its own link key, beside R1 and R2.
fn kept_far(limits: Limits) -> Engine {
    let mut state = state();
    state.devices = vec![
        device(R1, ROUTER_CAPABILITY, true),
        device(R2, ROUTER_CAPABILITY, false),
    ];
    state.unaddressed = vec![Unaddressed {
        ieee: FAR.1,
        capability: ROUTER_CAPABILITY,
        link_key: Some([7; 16]),
        negotiated: false,
        token: None,
    }];
    let mut engine = Engine::new(state, limits, 1_000, 7);
    drain(&mut engine);
    engine.handle(1_000, Input::Persisted);
    drain(&mut engine);
    engine
}
fn received(engine: &mut Engine, at: u64, psdu: &[u8]) -> Vec<Output> {
    engine.handle(
        at,
        Input::Received {
            psdu,
            lqi: 170,
            rssi: None,
        },
    );
    drain(engine)
}
fn addressed(outputs: &[Output]) -> Vec<(u64, u16)> {
    outputs
        .iter()
        .filter_map(|o| match o {
            Output::Addressed { ieee, short } => Some((*ieee, *short)),
            _ => None,
        })
        .collect()
}
/// A link status FAR sends from its own address; its NWK header names no extended source.
fn far_link_status(counter: u32) -> Vec<u8> {
    nwk_from(
        mac::Address::Short(FAR.0),
        mac::Address::Short(0xffff),
        nwk::Header {
            sequence: counter as u8,
            source_ieee: None,
            ..command_header(FAR, nwk::BROADCAST_ROUTERS, true, 1)
        },
        FAR.1,
        counter,
        &[nwk::CMD_LINK_STATUS, 0x60],
    )
}

#[test]
fn a_device_held_without_its_address_takes_the_one_it_is_heard_from() {
    let mut engine = kept_far(Limits::default());
    assert!(engine.device(FAR.1).is_none());
    let outputs = received(&mut engine, 2_000, &far_link_status(1));
    assert_eq!(addressed(&outputs), [(FAR.1, FAR.0)]);
    // It keeps its link key, is durable as an ordinary device and is reachable at once.
    let persisted = outputs
        .iter()
        .find_map(|o| match o {
            Output::Persist(s) => Some(s.clone()),
            _ => None,
        })
        .expect("the address is written");
    assert!(persisted.unaddressed.is_empty());
    let far = persisted.devices.iter().find(|d| d.ieee == FAR.1).unwrap();
    assert_eq!((far.short, far.link_key), (FAR.0, Some([7; 16])));
    assert!(
        outputs
            .iter()
            .any(|o| matches!(o, Output::Heard { ieee, .. } if *ieee == FAR.1))
    );
    // The frame that named it counts: a replay of it is refused.
    assert_eq!(engine.state().incoming.get(&FAR.1), Some(&1));
    assert!(addressed(&received(&mut engine, 3_000, &far_link_status(1))).is_empty());
}

#[test]
fn a_relayed_frame_gives_the_originator_it_names_its_address() {
    let mut engine = kept_far(Limits::default());
    // R1 relays a route record FAR originated; its NWK header names FAR by extended address.
    let relayed = nwk_from(
        mac::Address::Short(R1.0),
        mac::Address::Short(0),
        nwk::Header {
            sequence: 9,
            ..command_header(FAR, 0, true, 5)
        },
        R1.1,
        6,
        &[nwk::CMD_ROUTE_RECORD, 1, R1.0 as u8, (R1.0 >> 8) as u8],
    );
    let outputs = received(&mut engine, 2_000, &relayed);
    assert_eq!(addressed(&outputs), [(FAR.1, FAR.0)]);
    // Only R1, the hop the coordinator heard, is reported reachable.
    assert!(
        !outputs
            .iter()
            .any(|o| matches!(o, Output::Heard { ieee, .. } if *ieee == FAR.1))
    );
    assert_eq!(engine.device(FAR.1).map(|d| d.short), Some(FAR.0));
}

#[test]
fn nothing_gives_a_held_device_an_address_another_device_has_or_a_frame_does_not_name() {
    let mut engine = kept_far(Limits::default());
    // Secured with FAR's identity from R2's address: R2 keeps it.
    let from_r2 = nwk_from(
        mac::Address::Short(R2.0),
        mac::Address::Short(0xffff),
        nwk::Header {
            sequence: 1,
            source_ieee: None,
            ..command_header(R2, nwk::BROADCAST_ROUTERS, true, 1)
        },
        FAR.1,
        1,
        &[nwk::CMD_LINK_STATUS, 0x60],
    );
    assert!(addressed(&received(&mut engine, 2_000, &from_r2)).is_empty());
    // A frame R1 relays without FAR's extended address names R1 only.
    let relayed = nwk_from(
        mac::Address::Short(R1.0),
        mac::Address::Short(0),
        nwk::Header {
            sequence: 10,
            source_ieee: None,
            ..command_header(FAR, 0, true, 5)
        },
        R1.1,
        2,
        &[nwk::CMD_ROUTE_RECORD, 1, R1.0 as u8, (R1.0 >> 8) as u8],
    );
    assert!(addressed(&received(&mut engine, 2_100, &relayed)).is_empty());
    assert!(engine.device(FAR.1).is_none());
    assert_eq!(engine.state().unaddressed.len(), 1);
}

#[test]
fn a_held_device_with_its_own_key_rejoins_unsecured_as_itself_while_pairing_is_closed() {
    let mut engine = kept_far(Limits::default());
    let outputs = received(
        &mut engine,
        2_000,
        &nwk_from(
            mac::Address::Extended(FAR.1),
            mac::Address::Short(0),
            command_header(FAR, 0, false, 1),
            FAR.1,
            0,
            &[nwk::CMD_REJOIN_REQUEST, ROUTER_CAPABILITY],
        ),
    );
    assert_eq!(addressed(&outputs), [(FAR.1, FAR.0)]);
    assert!(outputs.iter().any(|o| matches!(
        o,
        Output::Rejoined { ieee, short, .. } if *ieee == FAR.1 && *short == FAR.0
    )));
    let sent = transmits(&outputs);
    assert_eq!(sent.len(), 2, "response, then the key");
    let response = nwk::decode(&sent[0].1.payload, &[0; 16], 0).unwrap();
    assert_eq!(response.payload[3], 0);
    // The key travels under FAR's own link key, which the move kept.
    let key_frame = nwk::decode(&sent[1].1.payload, &[0; 16], 0).unwrap();
    let transport = security::key_transport_key(&[7; 16]);
    assert!(
        aps::parse(&key_frame.payload)
            .unwrap()
            .open(&transport, 0)
            .is_some()
    );
}

#[test]
fn a_device_held_without_its_address_takes_a_place_under_the_device_limit() {
    let router = mac::CAP_DEVICE_TYPE_FFD
        | mac::CAP_MAINS_POWER
        | mac::CAP_RX_ON_WHEN_IDLE
        | mac::CAP_ALLOCATE_ADDRESS;
    let open = |devices: usize| {
        let mut engine = kept_far(Limits {
            devices,
            ..Limits::default()
        });
        engine.handle(2_000, Input::Request(Request::PermitJoin { seconds: 60 }));
        drain(&mut engine);
        engine
    };
    // R1, R2 and FAR, held without its address, fill three places: a new device is told the
    // network is full, and the beacon offers no capacity.
    let mut full = open(3);
    assert_eq!(association_status(&mut full, 0x30, router, 3_000), 0x01);
    full.handle(
        3_010,
        Input::Received {
            psdu: &[0x03, 0x08, 0x5a, 0xff, 0xff, 0xff, 0xff, 0x07],
            lqi: 200,
            rssi: None,
        },
    );
    let beacon = transmits(&drain(&mut full))[0].1.clone();
    assert_eq!(beacon.kind, mac::Kind::Beacon);
    assert_eq!(
        beacon.payload[6] & 0x84,
        0,
        "no router or end-device capacity"
    );
    // With one place more, the same device joins.
    let mut roomier = open(4);
    assert_eq!(association_status(&mut roomier, 0x30, router, 3_000), 0);
}

#[test]
fn key_rotation_reaches_devices_held_without_their_address_only_by_broadcast() {
    // Sent device by device the new key would miss FAR.
    let mut engine = kept_far(Limits::default());
    engine.handle(
        3_000,
        Input::Request(Request::RotateKey {
            key: [0x44; 16],
            broadcast: false,
            handle: 1,
        }),
    );
    let refused = drain(&mut engine);
    assert!(
        refused.iter().any(|o| matches!(
            o,
            Output::Confirm { handle: 1, outcome: Outcome::Rejected(reason) }
                if reason.contains("addresses are not known")
        )),
        "{refused:?}"
    );
    assert!(engine.state().key_update.is_none());
    engine.handle(
        3_100,
        Input::Request(Request::RotateKey {
            key: [0x44; 16],
            broadcast: true,
            handle: 2,
        }),
    );
    drain(&mut engine);
    assert!(engine.state().key_update.is_some());
}
