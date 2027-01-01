//! Engine scenarios for end-device timeouts, address and PAN identifier conflicts, route
//! discovery, broadcast relaying, APS fragmentation, network key updates and restarts.
use super::*;

/// A NWK frame `source` sends straight to the coordinator (its MAC sender is itself).
fn from_device(source: (u16, u64), header: nwk::Header, counter: u32, payload: &[u8]) -> Vec<u8> {
    nwk_from(
        mac::Address::Short(source.0),
        if header.destination >= 0xfff8 {
            mac::Address::Short(0xffff)
        } else {
            mac::Address::Short(0)
        },
        header,
        source.1,
        counter,
        payload,
    )
}
fn data_header(source: (u16, u64), destination: u16, radius: u8) -> nwk::Header {
    nwk::Header {
        command: false,
        discover_route: 1,
        ..command_header(source, destination, true, radius)
    }
}
/// The NWK command payloads the coordinator transmitted, with their MAC destination.
fn commands(outputs: &[Output], command: u8) -> Vec<(mac::Address, nwk::Decoded)> {
    transmits(outputs)
        .into_iter()
        .map(|(_, f)| (f.destination, decode_sent(&f)))
        .filter(|(_, d)| d.header.command && d.payload.first() == Some(&command))
        .collect()
}
fn confirms(outputs: &[Output]) -> Vec<(u32, Outcome)> {
    outputs
        .iter()
        .filter_map(|o| match o {
            Output::Confirm { handle, outcome } => Some((*handle, *outcome)),
            _ => None,
        })
        .collect()
}
fn started_mesh() -> Engine {
    let mut engine = mesh();
    engine.handle(1_001, Input::Tick);
    drain(&mut engine);
    engine
}

// ----- end-device timeouts -----

#[test]
fn end_device_children_negotiate_a_timeout_and_age_out_when_silent() {
    let mut engine = started_mesh();
    let request = |timeout: u8, configuration: u8, counter: u32| {
        from_device(
            SLEEPY,
            command_header(SLEEPY, 0, true, 1),
            counter,
            &[nwk::CMD_END_DEVICE_TIMEOUT_REQUEST, timeout, configuration],
        )
    };
    // An invalid value or configuration is refused and changes nothing.
    engine.handle(
        2_000,
        Input::Received {
            psdu: &request(15, 0, 1),
            lqi: 200,
            rssi: None,
        },
    );
    drain(&mut engine);
    engine.handle(
        2_010,
        Input::Received {
            psdu: &poll_from(SLEEPY.0),
            lqi: 200,
            rssi: None,
        },
    );
    let sent = commands(&drain(&mut engine), nwk::CMD_END_DEVICE_TIMEOUT_RESPONSE);
    assert_eq!(sent.len(), 1);
    assert_eq!(
        sent[0].1.payload,
        [
            nwk::CMD_END_DEVICE_TIMEOUT_RESPONSE,
            nwk::TIMEOUT_INCORRECT_VALUE,
            nwk::PARENT_MAC_DATA_POLL_KEEPALIVE
        ]
    );
    assert_eq!(engine.device(SLEEPY.1).unwrap().timeout, None);

    // Ten seconds (Requested Timeout 0) are kept with the child and answered at its poll.
    engine.handle(
        2_100,
        Input::Received {
            psdu: &request(0, 0, 2),
            lqi: 200,
            rssi: None,
        },
    );
    let outputs = drain(&mut engine);
    assert!(outputs.iter().any(|o| matches!(o, Output::Persist(s)
        if s.devices.iter().any(|d| d.ieee == SLEEPY.1 && d.timeout == Some(0)))));
    engine.handle(
        2_200,
        Input::Received {
            psdu: &poll_from(SLEEPY.0),
            lqi: 200,
            rssi: None,
        },
    );
    let sent = commands(&drain(&mut engine), nwk::CMD_END_DEVICE_TIMEOUT_RESPONSE);
    assert_eq!(sent[0].0, mac::Address::Short(SLEEPY.0));
    assert_eq!(sent[0].1.payload[1], nwk::TIMEOUT_SUCCESS);

    // Polls keep it a child; a request queued for it waits.
    engine.handle(
        12_000,
        Input::Received {
            psdu: &poll_from(SLEEPY.0),
            lqi: 200,
            rssi: None,
        },
    );
    drain(&mut engine);
    data_to(&mut engine, 15_000, SLEEPY.0, 5);
    let outputs = run_until(&mut engine, 21_999);
    assert!(
        !outputs
            .iter()
            .any(|o| matches!(o, Output::ChildAged { .. })),
        "{outputs:?}"
    );
    // Ten seconds after its last poll it is no longer the coordinator's child.
    let outputs = run_until(&mut engine, 22_000);
    let aged = outputs
        .iter()
        .position(|o| {
            *o == Output::ChildAged {
                ieee: SLEEPY.1,
                short: SLEEPY.0,
            }
        })
        .expect("aged out");
    assert!(
        outputs[..aged]
            .iter()
            .any(|o| matches!(o, Output::Persist(s)
        if s.devices.iter().any(|d| d.ieee == SLEEPY.1 && !d.child && d.timeout.is_none())))
    );
    assert!(outputs.contains(&Output::Confirm {
        handle: 5,
        outcome: Outcome::Uncertain
    }));
    assert!(outputs.contains(&Output::SourceMatch(SourceMatch::RemoveShort(SLEEPY.0))));
    assert!(!engine.device(SLEEPY.1).unwrap().child);
    // Its next poll is told to leave and rejoin, at the poll after that.
    engine.handle(
        23_000,
        Input::Received {
            psdu: &poll_from(SLEEPY.0),
            lqi: 200,
            rssi: None,
        },
    );
    let outputs = drain(&mut engine);
    assert!(transmits(&outputs).is_empty());
    assert!(outputs.contains(&Output::SourceMatch(SourceMatch::AddShort(SLEEPY.0))));
    engine.handle(
        23_500,
        Input::Received {
            psdu: &poll_from(SLEEPY.0),
            lqi: 200,
            rssi: None,
        },
    );
    let leave = commands(&drain(&mut engine), nwk::CMD_LEAVE);
    assert_eq!(leave.len(), 1);
    assert_eq!(
        leave[0].1.payload,
        [nwk::CMD_LEAVE, nwk::LEAVE_REQUEST | nwk::LEAVE_REJOIN]
    );
    assert_eq!(leave[0].1.header.destination_ieee, Some(SLEEPY.1));
    // It rejoins with NWK security and is the coordinator's child again, with the default
    // timeout until it asks.
    engine.handle(
        24_000,
        Input::Received {
            psdu: &nwk_from(
                mac::Address::Extended(SLEEPY.1),
                mac::Address::Short(0),
                command_header(SLEEPY, 0, true, 1),
                SLEEPY.1,
                3,
                &[nwk::CMD_REJOIN_REQUEST, mac::CAP_ALLOCATE_ADDRESS],
            ),
            lqi: 200,
            rssi: None,
        },
    );
    drain(&mut engine);
    let device = engine.device(SLEEPY.1).unwrap();
    assert!(device.child);
    assert_eq!(device.timeout, None);
    let outputs = run_until(&mut engine, 24_000 + 60_000);
    assert!(
        !outputs
            .iter()
            .any(|o| matches!(o, Output::ChildAged { .. }))
    );
}

#[test]
fn routers_and_other_parents_children_are_never_aged_and_requests_from_them_are_ignored() {
    let mut engine = started_mesh();
    // A router child asking for a timeout gets no answer and no deadline.
    engine.handle(
        2_000,
        Input::Received {
            psdu: &from_device(
                R1,
                command_header(R1, 0, true, 1),
                1,
                &[nwk::CMD_END_DEVICE_TIMEOUT_REQUEST, 0, 0],
            ),
            lqi: 200,
            rssi: None,
        },
    );
    let outputs = drain(&mut engine);
    assert!(commands(&outputs, nwk::CMD_END_DEVICE_TIMEOUT_RESPONSE).is_empty());
    assert_eq!(engine.device(R1.1).unwrap().timeout, None);
    // nwkEndDeviceTimeoutDefault is 256 minutes from the start at 1 s.
    let outputs = run_until(&mut engine, 1_000 + 256 * 60_000);
    assert!(
        !outputs
            .iter()
            .any(|o| matches!(o, Output::ChildAged { ieee, .. } if *ieee != SLEEPY.1)),
        "{outputs:?}"
    );
    // The silent sleeping child is aged after nwkEndDeviceTimeoutDefault (256 minutes).
    assert!(
        outputs
            .iter()
            .any(|o| matches!(o, Output::ChildAged { ieee, .. } if *ieee == SLEEPY.1))
    );
}

// ----- address conflicts -----

/// Device_annce from `ieee` for `short`.
fn announcement(short: u16, ieee: u64, capability: u8) -> Vec<u8> {
    let mut payload = vec![0x80];
    payload.extend(short.to_le_bytes());
    payload.extend(ieee.to_le_bytes());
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
        counter: 7,
        payload,
    }
    .encode()
}

#[test]
fn address_conflicts_are_announced_and_the_coordinators_children_readdressed() {
    let mut engine = started_mesh();
    // R2 announces the address of the coordinator's sleeping child, sending from it.
    let claimed = (SLEEPY.0, R2.1);
    engine.handle(
        2_000,
        Input::Received {
            psdu: &from_device(
                claimed,
                data_header(claimed, nwk::BROADCAST_RX_ON, 30),
                1,
                &announcement(SLEEPY.0, R2.1, ROUTER_CAPABILITY),
            ),
            lqi: 200,
            rssi: None,
        },
    );
    let outputs = drain(&mut engine);
    let conflicts: Vec<_> = outputs
        .iter()
        .filter(|o| matches!(o, Output::AddressConflict { .. }))
        .collect();
    assert_eq!(
        conflicts,
        [&Output::AddressConflict { short: SLEEPY.0 }],
        "announced once"
    );
    let status = commands(&outputs, nwk::CMD_NETWORK_STATUS);
    assert_eq!(
        status.len(),
        1,
        "{:?}",
        status
            .iter()
            .map(|(to, d)| (to, &d.header, &d.payload))
            .collect::<Vec<_>>()
    );
    assert_eq!(status[0].1.header.destination, nwk::BROADCAST_RX_ON);
    assert_eq!(
        status[0].1.payload,
        nwk::network_status(nwk::STATUS_ADDRESS_CONFLICT, SLEEPY.0)
    );
    // The child got another address, durably, sent to it at its next poll with the old one.
    let fresh = engine.device(SLEEPY.1).unwrap().short;
    assert_ne!(fresh, SLEEPY.0);
    assert!(
        engine
            .device_by_short(fresh)
            .is_some_and(|d| d.ieee == SLEEPY.1)
    );
    assert!(outputs.iter().any(|o| matches!(o, Output::Persist(s)
        if s.devices.iter().any(|d| d.ieee == SLEEPY.1 && d.short == fresh))));
    assert!(outputs.contains(&Output::SourceMatch(SourceMatch::AddShort(SLEEPY.0))));
    // The announcement itself is relayed after the broadcast jitter.
    let relayed = transmits(&run_until(&mut engine, 2_099));
    assert_eq!(relayed.len(), 1);
    assert_eq!(decode_sent(&relayed[0].1).header.radius, 29);
    engine.handle(
        2_100,
        Input::Received {
            psdu: &poll_from(SLEEPY.0),
            lqi: 200,
            rssi: None,
        },
    );
    let sent = transmits(&drain(&mut engine));
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].1.destination, mac::Address::Extended(SLEEPY.1));
    let decoded = decode_sent(&sent[0].1);
    assert_eq!(decoded.header.destination, SLEEPY.0);
    assert_eq!(decoded.header.destination_ieee, Some(SLEEPY.1));
    let mut response = vec![nwk::CMD_REJOIN_RESPONSE];
    response.extend(fresh.to_le_bytes());
    response.push(0);
    assert_eq!(decoded.payload, response);
    // The same conflict is not announced again within ten seconds.
    engine.handle(
        2_200,
        Input::Received {
            psdu: &from_device(
                claimed,
                data_header(claimed, nwk::BROADCAST_RX_ON, 30),
                2,
                &announcement(SLEEPY.0, R2.1, ROUTER_CAPABILITY),
            ),
            lqi: 200,
            rssi: None,
        },
    );
    let outputs = drain(&mut engine);
    assert!(
        !outputs
            .iter()
            .any(|o| matches!(o, Output::AddressConflict { .. }))
    );
    // A router reporting a conflict on the child's new address readdresses it again.
    engine.handle(
        2_300,
        Input::Received {
            psdu: &from_device(
                R1,
                command_header(R1, nwk::BROADCAST_RX_ON, true, 29),
                1,
                &nwk::network_status(nwk::STATUS_ADDRESS_CONFLICT, fresh),
            ),
            lqi: 200,
            rssi: None,
        },
    );
    let outputs = drain(&mut engine);
    assert!(outputs.contains(&Output::AddressConflict { short: fresh }));
    let again = engine.device(SLEEPY.1).unwrap().short;
    assert!(again != fresh && again != SLEEPY.0);
    // A device sending from the coordinator's own address is in conflict with it.
    let impostor = (0x0000, 0x0012_4b00_0000_0bad);
    engine.handle(
        2_400,
        Input::Received {
            psdu: &nwk_from(
                mac::Address::Short(R1.0),
                mac::Address::Short(0xffff),
                command_header(impostor, nwk::BROADCAST_RX_ON, true, 29),
                R1.1,
                2,
                &[nwk::CMD_LINK_STATUS, 0x60],
            ),
            lqi: 200,
            rssi: None,
        },
    );
    assert!(drain(&mut engine).contains(&Output::AddressConflict { short: 0 }));
    assert_eq!(engine.state().network.ieee, COORDINATOR);
}

// ----- PAN identifier conflicts -----

fn foreign_beacon(pan: u16, extended_pan_id: u64) -> Vec<u8> {
    mac::Frame {
        kind: mac::Kind::Beacon,
        pending: false,
        ack_request: false,
        sequence: 3,
        destination_pan: None,
        destination: mac::Address::None,
        source_pan: Some(pan),
        source: mac::Address::Short(0),
        payload: mac::Beacon {
            association_permit: false,
            extended_pan_id,
            update_id: 0,
            router_capacity: true,
            end_device_capacity: true,
        }
        .payload(),
    }
    .encode()
}
fn pan_updates(outputs: &[Output]) -> Vec<Vec<u8>> {
    commands(outputs, nwk::CMD_NETWORK_UPDATE)
        .into_iter()
        .map(|(_, d)| d.payload)
        .collect()
}

#[test]
fn a_pan_identifier_conflict_moves_the_network_after_announcing_it() {
    let mut engine = started_mesh();
    let foreign = 0x1111_2222_3333_4444;
    // A beacon of this network or of another PAN identifier is no conflict.
    engine.handle(
        2_000,
        Input::Received {
            psdu: &foreign_beacon(0x2222, foreign),
            lqi: 100,
            rssi: None,
        },
    );
    engine.handle(
        2_001,
        Input::Received {
            psdu: &foreign_beacon(PAN, 0xdddd_dddd_dddd_dddd),
            lqi: 100,
            rssi: None,
        },
    );
    assert!(
        !drain(&mut engine)
            .iter()
            .any(|o| matches!(o, Output::PanConflict { .. }))
    );
    // Another network with this PAN identifier.
    engine.handle(
        3_000,
        Input::Received {
            psdu: &foreign_beacon(PAN, foreign),
            lqi: 100,
            rssi: None,
        },
    );
    let outputs = drain(&mut engine);
    assert!(outputs.contains(&Output::PanConflict {
        pan_id: PAN,
        changing: true
    }));
    let intent = outputs
        .iter()
        .position(|o| matches!(o, Output::Persist(s) if s.pan_change.is_some()))
        .expect("durable intent");
    let first = outputs
        .iter()
        .position(|o| matches!(o, Output::Transmit { .. }))
        .expect("first announcement");
    assert!(intent < first);
    let change = engine.state().pan_change.unwrap();
    assert_eq!(change.update_id, 1);
    assert!(![PAN, 0x2222, 0].contains(&change.pan_id) && change.pan_id <= 0x3fff);
    let mut announced = nwk::pan_update(0xdddd_dddd_dddd_dddd, 1, change.pan_id);
    assert_eq!(pan_updates(&outputs), [announced.clone()]);
    assert!(outputs.contains(&Output::SourceMatch(SourceMatch::AddShort(SLEEPY.0))));
    // Two more announcements a second apart; the move waits for the sleeping child's copy.
    let outputs = run_until(&mut engine, 6_000);
    assert_eq!(pan_updates(&outputs).len(), 2);
    assert!(!outputs.iter().any(|o| matches!(o, Output::PanId(_))));
    engine.handle(
        6_100,
        Input::Received {
            psdu: &poll_from(SLEEPY.0),
            lqi: 200,
            rssi: None,
        },
    );
    let outputs = drain(&mut engine);
    let copy = transmits(&outputs);
    assert_eq!(copy[0].1.destination, mac::Address::Short(SLEEPY.0));
    assert_eq!(pan_updates(&outputs), [announced.clone()]);
    engine.handle(
        6_101,
        Input::TransmitDone {
            token: copy[0].0,
            acknowledged: true,
        },
    );
    let outputs = drain(&mut engine);
    let moved = outputs
        .iter()
        .position(|o| {
            matches!(o, Output::Persist(s) if s.network.pan_id == change.pan_id
            && s.network.update_id == 1 && s.pan_change.is_none())
        })
        .expect("the move is written");
    let switched = outputs
        .iter()
        .position(|o| *o == Output::PanId(change.pan_id))
        .expect("the radio moves");
    assert!(moved < switched);
    // A new conflict within ten minutes is reported but moves nothing.
    engine.handle(
        10_000,
        Input::Received {
            psdu: &foreign_beacon(change.pan_id, foreign),
            lqi: 100,
            rssi: None,
        },
    );
    let outputs = drain(&mut engine);
    assert!(outputs.contains(&Output::PanConflict {
        pan_id: change.pan_id,
        changing: false
    }));
    assert!(engine.state().pan_change.is_none());

    // A restart that finds a recorded change announces it again and completes it.
    let mut state = engine.state().clone();
    state.pan_change = Some(PanChange {
        pan_id: 0x0123,
        update_id: 2,
    });
    let mut restarted = Engine::new(state, Limits::default(), 50_000, 5);
    drain(&mut restarted);
    restarted.handle(50_000, Input::Persisted);
    let outputs = run_until(&mut restarted, 70_000);
    announced = nwk::pan_update(0xdddd_dddd_dddd_dddd, 2, 0x0123);
    assert_eq!(
        pan_updates(&outputs)
            .iter()
            .filter(|p| **p == announced)
            .count(),
        3
    );
    assert!(outputs.contains(&Output::PanId(0x0123)));
    assert_eq!(restarted.state().network.pan_id, 0x0123);
}

#[test]
fn a_joined_routers_network_report_of_a_pan_conflict_moves_the_network() {
    let mut engine = started_mesh();
    let report = |extended_pan_id: u64| {
        let mut payload = vec![nwk::CMD_NETWORK_REPORT, 0x01];
        payload.extend(extended_pan_id.to_le_bytes());
        payload.extend(PAN.to_le_bytes());
        payload
    };
    // A report about another network is ignored.
    engine.handle(
        2_000,
        Input::Received {
            psdu: &from_device(R1, command_header(R1, 0, true, 30), 1, &report(7)),
            lqi: 200,
            rssi: None,
        },
    );
    assert!(engine.state().pan_change.is_none());
    engine.handle(
        2_100,
        Input::Received {
            psdu: &from_device(
                R1,
                command_header(R1, 0, true, 30),
                2,
                &report(0xdddd_dddd_dddd_dddd),
            ),
            lqi: 200,
            rssi: None,
        },
    );
    let outputs = drain(&mut engine);
    assert!(outputs.contains(&Output::PanConflict {
        pan_id: PAN,
        changing: true
    }));
    assert!(engine.state().pan_change.is_some_and(|c| c.pan_id != PAN));
    // A channel change waits until the PAN identifier change completed.
    assert_eq!(
        change_channel(&mut engine, 2_200, 20, 9),
        [Output::Confirm {
            handle: 9,
            outcome: Outcome::Rejected("a PAN identifier change is in progress")
        }]
    );
}

// ----- route discovery and broadcasts -----

fn route_requests(outputs: &[Output]) -> Vec<nwk::RouteRequest> {
    commands(outputs, nwk::CMD_ROUTE_REQUEST)
        .into_iter()
        .filter_map(|(_, d)| nwk::RouteRequest::decode(&d.payload))
        .collect()
}

#[test]
fn the_coordinator_discovers_a_route_to_a_device_it_has_none_for() {
    let mut engine = started_mesh();
    // FAR joined through routers and the coordinator knows no way to it: the frame waits.
    let outputs = data_to(&mut engine, 2_000, FAR.0, 1);
    assert!(confirms(&outputs).is_empty());
    let requests = route_requests(&outputs);
    assert_eq!(requests.len(), 1, "{outputs:?}");
    let request = requests[0].clone();
    assert_eq!(request.destination, FAR.0);
    assert_eq!(request.destination_ieee, Some(FAR.1));
    assert_eq!(request.path_cost, 0);
    assert_eq!(request.options & (3 << 3), 0, "not many-to-one");
    let header = commands(&outputs, nwk::CMD_ROUTE_REQUEST)[0]
        .1
        .header
        .clone();
    assert_eq!(header.destination, nwk::BROADCAST_ROUTERS);
    assert_eq!(header.radius, 30);
    // A second frame for FAR joins the same discovery.
    let outputs = data_to(&mut engine, 2_010, FAR.0, 2);
    assert!(route_requests(&outputs).is_empty());
    // Without a reply the request is repeated three times, 254 ms apart.
    let outputs = run_until(&mut engine, 2_900);
    let repeated = route_requests(&outputs);
    assert_eq!(repeated.len(), 3);
    assert!(repeated.iter().all(|r| r.id == request.id));
    // FAR answers through R1: both frames leave through R1, which is now FAR's next hop.
    let reply = nwk::RouteReply {
        id: request.id,
        originator: 0,
        responder: FAR.0,
        path_cost: 3,
        originator_ieee: Some(COORDINATOR),
        responder_ieee: Some(FAR.1),
    }
    .encode();
    engine.handle(
        3_000,
        Input::Received {
            psdu: &nwk_from(
                mac::Address::Short(R1.0),
                mac::Address::Short(0),
                command_header(FAR, 0, true, 28),
                R1.1,
                1,
                &reply,
            ),
            lqi: 220,
            rssi: None,
        },
    );
    let sent = transmits(&drain(&mut engine));
    assert_eq!(sent.len(), 2);
    for (token, frame) in &sent {
        assert_eq!(frame.destination, mac::Address::Short(R1.0));
        let decoded = decode_sent(frame);
        assert_eq!(decoded.header.destination, FAR.0);
        assert_eq!(decoded.header.source_route, None);
        engine.handle(
            3_001,
            Input::TransmitDone {
                token: *token,
                acknowledged: true,
            },
        );
    }
    assert_eq!(
        confirms(&drain(&mut engine)),
        [(1, Outcome::Delivered), (2, Outcome::Delivered)]
    );
    // Later frames take the learned route without a discovery.
    let outputs = data_to(&mut engine, 3_100, FAR.0, 3);
    assert!(route_requests(&outputs).is_empty());
    assert_eq!(
        transmits(&outputs)[0].1.destination,
        mac::Address::Short(R1.0)
    );

    // A discovery nobody answers refuses its acknowledged frame once it ends: nothing left.
    engine.handle(
        4_000,
        Input::Request(Request::Data(DataRequest {
            handle: 4,
            destination: Destination::Device(R2.0),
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
    let outputs = run_until(&mut engine, 4_000 + 20_000);
    assert_eq!(
        confirms(&outputs),
        [(4, Outcome::Rejected("no route to the device"))]
    );
}

#[test]
fn route_requests_of_other_devices_are_passed_on_and_their_replies_routed_back() {
    let mut engine = started_mesh();
    // R2 looks for FAR; its request reaches the coordinator directly.
    let request = nwk::RouteRequest {
        options: 0,
        id: 9,
        destination: FAR.0,
        path_cost: 1,
        destination_ieee: None,
    };
    let lqi = 220;
    engine.handle(
        2_000,
        Input::Received {
            psdu: &from_device(
                R2,
                command_header(R2, nwk::BROADCAST_ROUTERS, true, 29),
                1,
                &request.encode(),
            ),
            lqi,
            rssi: None,
        },
    );
    // The coordinator passes it on after a random jitter of at most 64 ms.
    assert!(route_requests(&drain(&mut engine)).is_empty());
    let outputs = run_until(&mut engine, 2_064);
    let passed = commands(&outputs, nwk::CMD_ROUTE_REQUEST);
    assert_eq!(passed.len(), 1);
    let (destination, decoded) = &passed[0];
    assert_eq!(*destination, mac::Address::Short(0xffff));
    assert_eq!(decoded.header.source, R2.0);
    assert_eq!(decoded.header.sequence, 1);
    assert_eq!(decoded.header.radius, 28);
    let onward = nwk::RouteRequest::decode(&decoded.payload).unwrap();
    assert_eq!(onward.path_cost, 1 + nwk::link_cost(lqi));
    // The same request through R1 at a higher cost is not passed on again.
    engine.handle(
        2_100,
        Input::Received {
            psdu: &nwk_from(
                mac::Address::Short(R1.0),
                mac::Address::Short(0xffff),
                command_header(R2, nwk::BROADCAST_ROUTERS, true, 27),
                R1.1,
                1,
                &nwk::RouteRequest {
                    path_cost: 5,
                    ..request.clone()
                }
                .encode(),
            ),
            lqi,
            rssi: None,
        },
    );
    assert!(route_requests(&run_until(&mut engine, 2_300)).is_empty());
    // FAR's reply comes back through R1 and goes on to R2, with the link it arrived over.
    let reply = nwk::RouteReply {
        id: 9,
        originator: R2.0,
        responder: FAR.0,
        path_cost: 2,
        originator_ieee: None,
        responder_ieee: Some(FAR.1),
    };
    let mut reply_header = command_header(FAR, R2.0, true, 29);
    reply_header.discover_route = 0;
    engine.handle(
        2_400,
        Input::Received {
            psdu: &nwk_from(
                mac::Address::Short(R1.0),
                mac::Address::Short(0),
                reply_header.clone(),
                R1.1,
                2,
                &reply.encode(),
            ),
            lqi,
            rssi: None,
        },
    );
    let forwarded = commands(&drain(&mut engine), nwk::CMD_ROUTE_REPLY);
    assert_eq!(forwarded.len(), 1);
    assert_eq!(forwarded[0].0, mac::Address::Short(R2.0));
    assert_eq!(forwarded[0].1.header.source, FAR.0);
    assert_eq!(forwarded[0].1.header.radius, 28);
    assert_eq!(
        nwk::RouteReply::decode(&forwarded[0].1.payload)
            .unwrap()
            .path_cost,
        2 + nwk::link_cost(lqi)
    );
    // FAR is now reached through R1.
    let outputs = data_to(&mut engine, 2_500, FAR.0, 1);
    assert!(route_requests(&outputs).is_empty());
    assert_eq!(
        transmits(&outputs)[0].1.destination,
        mac::Address::Short(R1.0)
    );
    // A reply for a request the coordinator did not pass on is dropped.
    let dropped = engine.dropped;
    engine.handle(
        2_600,
        Input::Received {
            psdu: &nwk_from(
                mac::Address::Short(R1.0),
                mac::Address::Short(0),
                reply_header,
                R1.1,
                3,
                &nwk::RouteReply { id: 10, ..reply }.encode(),
            ),
            lqi,
            rssi: None,
        },
    );
    assert!(commands(&drain(&mut engine), nwk::CMD_ROUTE_REPLY).is_empty());
    assert_eq!(engine.dropped, dropped + 1);
    // A request for the coordinator's sleeping child is answered for it.
    engine.handle(
        2_700,
        Input::Received {
            psdu: &from_device(
                R2,
                command_header(R2, nwk::BROADCAST_ROUTERS, true, 29),
                3,
                &nwk::RouteRequest {
                    id: 11,
                    destination: SLEEPY.0,
                    ..request.clone()
                }
                .encode(),
            ),
            lqi,
            rssi: None,
        },
    );
    let answered = commands(&drain(&mut engine), nwk::CMD_ROUTE_REPLY);
    assert_eq!(answered.len(), 1);
    assert_eq!(answered[0].0, mac::Address::Short(R2.0));
    let reply = nwk::RouteReply::decode(&answered[0].1.payload).unwrap();
    assert_eq!(
        (reply.originator, reply.responder, reply.responder_ieee),
        (R2.0, SLEEPY.0, Some(SLEEPY.1))
    );
}

#[test]
fn broadcasts_are_relayed_once_and_repeated_until_neighboring_routers_repeat_them() {
    let mut engine = started_mesh();
    // R1 and R2 are heard directly, so they are the coordinator's neighboring routers.
    for (counter, router) in [(1, R1), (1, R2)] {
        engine.handle(
            1_500,
            Input::Received {
                psdu: &from_device(
                    router,
                    command_header(router, nwk::BROADCAST_ROUTERS, true, 1),
                    counter,
                    &[nwk::CMD_LINK_STATUS, 0x60],
                ),
                lqi: 200,
                rssi: None,
            },
        );
    }
    drain(&mut engine);
    // FAR's announcement reaches the coordinator through R1.
    let through_r1 = nwk_from(
        mac::Address::Short(R1.0),
        mac::Address::Short(0xffff),
        data_header(FAR, nwk::BROADCAST_RX_ON, 29),
        R1.1,
        2,
        &announcement(FAR.0, FAR.1, ROUTER_CAPABILITY),
    );
    engine.handle(
        2_000,
        Input::Received {
            psdu: &through_r1,
            lqi: 200,
            rssi: None,
        },
    );
    let outputs = drain(&mut engine);
    assert_eq!(
        outputs
            .iter()
            .filter(|o| matches!(o, Output::Indication(i) if i.cluster == 0x0013))
            .count(),
        1
    );
    assert!(transmits(&outputs).is_empty(), "the relay waits its jitter");
    // Relayed once within 64 ms, with the radius decremented and the originator kept.
    let relays = |outputs: &[Output]| -> Vec<nwk::Decoded> {
        transmits(outputs)
            .into_iter()
            .map(|(_, f)| decode_sent(&f))
            .filter(|d| d.header.source == FAR.0)
            .collect()
    };
    let outputs = run_until(&mut engine, 2_064);
    let relayed = relays(&outputs);
    assert_eq!(relayed.len(), 1);
    assert_eq!(relayed[0].header.radius, 28);
    assert_eq!(relayed[0].header.destination, nwk::BROADCAST_RX_ON);
    // R2 did not repeat it: repeated twice more, half a second apart.
    let outputs = run_until(&mut engine, 4_000);
    assert_eq!(relays(&outputs).len(), 2);
    // A copy the coordinator hears again is not delivered or relayed again.
    engine.handle(
        4_100,
        Input::Received {
            psdu: &nwk_from(
                mac::Address::Short(R2.0),
                mac::Address::Short(0xffff),
                data_header(FAR, nwk::BROADCAST_RX_ON, 28),
                R2.1,
                2,
                &announcement(FAR.0, FAR.1, ROUTER_CAPABILITY),
            ),
            lqi: 200,
            rssi: None,
        },
    );
    let outputs = run_until(&mut engine, 6_000);
    assert!(!outputs.iter().any(|o| matches!(o, Output::Indication(_))));
    assert!(relays(&outputs).is_empty());

    // Next one: R2 repeats it in time, so the coordinator does not.
    let second = |sequence: u8, counter: u32| {
        let mut header = data_header(FAR, nwk::BROADCAST_ALL, 29);
        header.sequence = sequence;
        nwk_from(
            mac::Address::Short(R1.0),
            mac::Address::Short(0xffff),
            header,
            R1.1,
            counter,
            &announcement(FAR.0, FAR.1, ROUTER_CAPABILITY),
        )
    };
    engine.handle(
        7_000,
        Input::Received {
            psdu: &second(5, 3),
            lqi: 200,
            rssi: None,
        },
    );
    let outputs = drain(&mut engine);
    // A broadcast for every device also waits for the coordinator's sleeping child.
    assert!(outputs.contains(&Output::SourceMatch(SourceMatch::AddShort(SLEEPY.0))));
    let outputs = run_until(&mut engine, 7_064);
    assert_eq!(relays(&outputs).len(), 1);
    let mut repeat = data_header(FAR, nwk::BROADCAST_ALL, 28);
    repeat.sequence = 5;
    engine.handle(
        7_100,
        Input::Received {
            psdu: &nwk_from(
                mac::Address::Short(R2.0),
                mac::Address::Short(0xffff),
                repeat,
                R2.1,
                3,
                &announcement(FAR.0, FAR.1, ROUTER_CAPABILITY),
            ),
            lqi: 200,
            rssi: None,
        },
    );
    assert!(relays(&run_until(&mut engine, 9_000)).is_empty());
    // A broadcast of radius 1 is delivered but not relayed.
    let mut last = data_header(FAR, nwk::BROADCAST_RX_ON, 1);
    last.sequence = 6;
    engine.handle(
        9_100,
        Input::Received {
            psdu: &nwk_from(
                mac::Address::Short(R1.0),
                mac::Address::Short(0xffff),
                last,
                R1.1,
                4,
                &announcement(FAR.0, FAR.1, ROUTER_CAPABILITY),
            ),
            lqi: 200,
            rssi: None,
        },
    );
    assert!(relays(&run_until(&mut engine, 11_000)).is_empty());
}

#[test]
fn a_full_broadcast_transaction_table_drops_new_broadcasts_rather_than_forget_live_ones() {
    let mut engine = started_mesh();
    // The coordinator's own broadcasts at start leave the table after nine seconds.
    run_until(&mut engine, 10_100);
    let dropped = engine.dropped;
    let mut delivered = 0;
    // Distinct broadcasts from FAR through R1, radius 1 so none is relayed.
    for n in 0..(crate::engine::BROADCAST_TABLE as u32 + 1) {
        let mut header = data_header(FAR, nwk::BROADCAST_RX_ON, 1);
        header.sequence = n as u8;
        engine.handle(
            10_200 + u64::from(n),
            Input::Received {
                psdu: &nwk_from(
                    mac::Address::Short(R1.0),
                    mac::Address::Short(0xffff),
                    header,
                    R1.1,
                    n + 1,
                    &aps::Frame {
                        kind: aps::Kind::Data,
                        delivery: aps::DELIVERY_BROADCAST,
                        ack_request: false,
                        destination_endpoint: Some(1),
                        group: None,
                        cluster: 6,
                        profile: 0x0104,
                        source_endpoint: 1,
                        counter: n as u8,
                        payload: vec![0x18, n as u8, 0x0a],
                    }
                    .encode(),
                ),
                lqi: 200,
                rssi: None,
            },
        );
        delivered += drain(&mut engine)
            .iter()
            .filter(|o| matches!(o, Output::Indication(_)))
            .count();
    }
    assert_eq!(delivered, crate::engine::BROADCAST_TABLE);
    assert_eq!(engine.dropped, dropped + 1);
}

// ----- APS fragmentation -----

fn long_payload(length: usize) -> Vec<u8> {
    (0..length).map(|i| (i * 7) as u8).collect()
}
fn data_to_with(
    engine: &mut Engine,
    at: u64,
    destination: u16,
    request: DataRequest,
) -> Vec<Output> {
    engine.handle(
        at,
        Input::Request(Request::Data(DataRequest {
            destination: Destination::Device(destination),
            ..request
        })),
    );
    drain(engine)
}
fn long_request(handle: u32, payload: Vec<u8>, ack: bool, secured: bool) -> DataRequest {
    DataRequest {
        handle,
        destination: Destination::Device(0),
        profile: 0x0104,
        cluster: 0x0000,
        source_endpoint: 1,
        destination_endpoint: 1,
        payload,
        ack,
        secured,
        alias: None,
        radius: None,
    }
}
/// The APS frame and extended header in a frame the coordinator sent.
fn block(frame: &mac::Frame) -> (aps::Frame, Option<aps::Extended>, Option<aps::Secured>) {
    let parsed = aps::parse(&decode_sent(frame).payload).unwrap();
    (parsed.frame, parsed.extended, parsed.security)
}
/// R1's acknowledgement of block `number` of the transfer with this APS counter.
fn block_ack(counter: u8, number: u8, nwk_counter: u32) -> Vec<u8> {
    let ack = aps::Frame {
        kind: aps::Kind::Ack,
        delivery: aps::DELIVERY_UNICAST,
        ack_request: false,
        destination_endpoint: Some(1),
        group: None,
        cluster: 0x0000,
        profile: 0x0104,
        source_endpoint: 1,
        counter,
        payload: vec![],
    }
    .encode_with(Some(aps::Extended {
        fragmentation: if number == 0 {
            aps::FRAGMENT_FIRST
        } else {
            aps::FRAGMENT_LATER
        },
        block: number,
        ack_bitfield: Some(1),
    }));
    from_device(R1, data_header(R1, 0, 30), nwk_counter, &ack)
}

#[test]
fn long_payloads_are_sent_in_blocks_each_acknowledged_before_the_next() {
    let mut engine = started_mesh();
    let payload = long_payload(200);
    let outputs = data_to_with(
        &mut engine,
        2_000,
        R1.0,
        long_request(7, payload.clone(), true, false),
    );
    let sent = transmits(&outputs);
    assert_eq!(sent.len(), 1, "one block at a time");
    let (first, extended, _) = block(&sent[0].1);
    // 74 bytes of APS payload fit one frame to a neighbor; a block also carries its
    // extended header.
    assert_eq!(first.payload.len(), 72);
    assert!(first.ack_request);
    assert_eq!(
        extended,
        Some(aps::Extended {
            fragmentation: aps::FRAGMENT_FIRST,
            block: 3,
            ack_bitfield: None
        })
    );
    assert!(outputs.iter().all(|o| match o {
        Output::Transmit { psdu, .. } => psdu.len() == crate::engine::MAX_PSDU,
        _ => true,
    }));
    let mut received = first.payload.clone();
    let counter = first.counter;
    // The MAC acknowledgement alone moves nothing; the APS acknowledgement of each block
    // brings the next.
    engine.handle(
        2_001,
        Input::TransmitDone {
            token: sent[0].0,
            acknowledged: true,
        },
    );
    assert!(transmits(&drain(&mut engine)).is_empty());
    for (number, at) in [(0u8, 2_100u64), (1, 2_200)] {
        engine.handle(
            at,
            Input::Received {
                psdu: &block_ack(counter, number, 10 + u32::from(number)),
                lqi: 200,
                rssi: None,
            },
        );
        let sent = transmits(&drain(&mut engine));
        assert_eq!(sent.len(), 1);
        let (next, extended, _) = block(&sent[0].1);
        assert_eq!(next.counter, counter, "every block shares the APS counter");
        assert_eq!(
            extended,
            Some(aps::Extended {
                fragmentation: aps::FRAGMENT_LATER,
                block: number + 1,
                ack_bitfield: None
            })
        );
        received.extend(next.payload);
    }
    assert_eq!(received, payload);
    // An acknowledgement of a block already acknowledged changes nothing.
    engine.handle(
        2_250,
        Input::Received {
            psdu: &block_ack(counter, 1, 12),
            lqi: 200,
            rssi: None,
        },
    );
    assert!(drain(&mut engine).is_empty());
    engine.handle(
        2_300,
        Input::Received {
            psdu: &block_ack(counter, 2, 13),
            lqi: 200,
            rssi: None,
        },
    );
    assert_eq!(
        drain(&mut engine),
        [Output::Confirm {
            handle: 7,
            outcome: Outcome::Delivered
        }]
    );

    // Unacknowledged, a block is sent again three times with the same APS counter, then
    // the transfer is uncertain.
    let outputs = data_to_with(
        &mut engine,
        3_000,
        R1.0,
        long_request(8, payload.clone(), true, false),
    );
    let counter = block(&transmits(&outputs)[0].1).0.counter;
    let outputs = run_until(&mut engine, 20_000);
    let repeats: Vec<_> = transmits(&outputs)
        .iter()
        .filter(|(_, f)| !decode_sent(f).header.command)
        .map(|(_, f)| block(f))
        .filter(|(f, _, _)| f.counter == counter)
        .collect();
    assert_eq!(repeats.len(), 3);
    assert!(
        repeats
            .iter()
            .all(|(_, e, _)| e.is_some_and(|e| e.fragmentation == aps::FRAGMENT_FIRST))
    );
    assert_eq!(confirms(&outputs), [(8, Outcome::Uncertain)]);

    // Unacknowledged requests, payloads beyond the transfer limit and too many transfers at
    // once are refused before anything is sent.
    let outputs = data_to_with(
        &mut engine,
        21_000,
        R1.0,
        long_request(9, payload.clone(), false, false),
    );
    assert!(transmits(&outputs).is_empty());
    assert!(matches!(
        confirms(&outputs)[..],
        [(9, Outcome::Rejected(_))]
    ));
    let outputs = data_to_with(
        &mut engine,
        21_100,
        R1.0,
        long_request(
            10,
            long_payload(crate::engine::MAX_TRANSFER + 1),
            true,
            false,
        ),
    );
    assert_eq!(
        confirms(&outputs),
        [(
            10,
            Outcome::Rejected("payload exceeds the APS transfer limit")
        )]
    );
    for handle in 11..19 {
        data_to_with(
            &mut engine,
            21_200,
            R1.0,
            long_request(handle, payload.clone(), true, false),
        );
    }
    let outputs = data_to_with(
        &mut engine,
        21_300,
        R1.0,
        long_request(19, payload.clone(), true, false),
    );
    assert_eq!(
        confirms(&outputs),
        [(19, Outcome::Rejected("too many fragmented transfers"))]
    );
}

#[test]
fn aps_secured_blocks_each_carry_their_own_security() {
    let mut engine = started_mesh();
    let payload = long_payload(100);
    let outputs = data_to_with(
        &mut engine,
        2_000,
        R1.0,
        long_request(3, payload.clone(), true, true),
    );
    let sent = transmits(&outputs);
    let parsed = aps::parse(&decode_sent(&sent[0].1).payload).unwrap();
    assert_eq!(
        parsed.extended.map(|e| (e.fragmentation, e.block)),
        Some((aps::FRAGMENT_FIRST, 2))
    );
    // R1 holds the default Trust Center link key: the block opens with it.
    let (first, security) = parsed.open(&DEFAULT_TC_LINK_KEY, COORDINATOR).unwrap();
    // 74 - 17 bytes of APS security - 2 of the extended header.
    assert_eq!(first.payload.len(), 55);
    engine.handle(
        2_100,
        Input::Received {
            psdu: &block_ack(first.counter, 0, 10),
            lqi: 200,
            rssi: None,
        },
    );
    let sent = transmits(&drain(&mut engine));
    let parsed = aps::parse(&decode_sent(&sent[0].1).payload).unwrap();
    let (second, next_security) = parsed.open(&DEFAULT_TC_LINK_KEY, COORDINATOR).unwrap();
    assert!(next_security.counter > security.counter);
    let mut all = first.payload;
    all.extend(second.payload);
    assert_eq!(all, payload);
}

/// Block `number` of a transfer R1 sends the coordinator.
fn block_from_r1(counter: u8, number: u8, blocks: u8, payload: &[u8], nwk_counter: u32) -> Vec<u8> {
    let frame = aps::Frame {
        kind: aps::Kind::Data,
        delivery: aps::DELIVERY_UNICAST,
        ack_request: true,
        destination_endpoint: Some(1),
        group: None,
        cluster: 0x0702,
        profile: 0x0104,
        source_endpoint: 1,
        counter,
        payload: payload.to_vec(),
    }
    .encode_with(Some(aps::Extended {
        fragmentation: if number == 0 {
            aps::FRAGMENT_FIRST
        } else {
            aps::FRAGMENT_LATER
        },
        block: if number == 0 { blocks } else { number },
        ack_bitfield: None,
    }));
    from_device(R1, data_header(R1, 0, 30), nwk_counter, &frame)
}
fn acknowledged_blocks(outputs: &[Output]) -> Vec<u8> {
    transmits(outputs)
        .iter()
        .map(|(_, f)| aps::parse(&decode_sent(f).payload).unwrap())
        .filter(|p| p.frame.kind == aps::Kind::Ack)
        .map(|p| {
            let extended = p.extended.unwrap();
            assert_eq!(extended.ack_bitfield, Some(1));
            extended.block
        })
        .collect()
}

#[test]
fn fragmented_frames_are_reassembled_acknowledged_and_bounded() {
    let mut engine = started_mesh();
    let payload = long_payload(150);
    let parts = [&payload[..60], &payload[60..120], &payload[120..]];
    let mut nwk = 0;
    let mut send = |engine: &mut Engine, counter: u8, number: u8, blocks: u8, part: &[u8], at| {
        nwk += 1;
        engine.handle(
            at,
            Input::Received {
                psdu: &block_from_r1(counter, number, blocks, part, nwk),
                lqi: 200,
                rssi: None,
            },
        );
        drain(engine)
    };
    let indications = |outputs: &[Output]| -> Vec<Vec<u8>> {
        outputs
            .iter()
            .filter_map(|o| match o {
                Output::Indication(i) if i.cluster == 0x0702 => Some(i.payload.clone()),
                _ => None,
            })
            .collect()
    };
    // Blocks arrive out of order; each is acknowledged; the whole payload is delivered once.
    let outputs = send(&mut engine, 40, 0, 3, parts[0], 2_000);
    assert_eq!(acknowledged_blocks(&outputs), [0]);
    assert!(indications(&outputs).is_empty());
    let outputs = send(&mut engine, 40, 2, 3, parts[2], 2_010);
    assert_eq!(acknowledged_blocks(&outputs), [2]);
    assert!(indications(&outputs).is_empty());
    let outputs = send(&mut engine, 40, 1, 3, parts[1], 2_020);
    assert_eq!(acknowledged_blocks(&outputs), [1]);
    assert_eq!(indications(&outputs), std::slice::from_ref(&payload));
    // A block repeated after its transfer completed is acknowledged, not delivered again.
    let outputs = send(&mut engine, 40, 2, 3, parts[2], 2_030);
    assert_eq!(acknowledged_blocks(&outputs), [2]);
    assert!(indications(&outputs).is_empty());
    // A later block without its first block, or beyond the transfer's blocks, is dropped
    // unacknowledged.
    let dropped = engine.dropped;
    let outputs = send(&mut engine, 41, 1, 3, parts[1], 2_040);
    assert!(acknowledged_blocks(&outputs).is_empty());
    send(&mut engine, 42, 0, 2, parts[0], 2_050);
    let outputs = send(&mut engine, 42, 5, 2, parts[1], 2_060);
    assert!(acknowledged_blocks(&outputs).is_empty());
    assert_eq!(engine.dropped, dropped + 2);
    // A transfer beyond the coordinator's largest one is abandoned, not truncated.
    let chunk = [0x55; 60];
    let mut acknowledged = 0;
    for number in 0..20 {
        let outputs = send(
            &mut engine,
            43,
            number,
            20,
            &chunk,
            2_100 + u64::from(number),
        );
        acknowledged += acknowledged_blocks(&outputs).len();
        assert!(indications(&outputs).is_empty());
    }
    assert_eq!(acknowledged, crate::engine::MAX_TRANSFER / 60);
    // At most eight transfers are reassembled at once; an incomplete one expires.
    for counter in 50..57 {
        send(&mut engine, counter, 0, 2, parts[0], 2_200);
    }
    let outputs = send(&mut engine, 57, 0, 2, parts[0], 2_200);
    assert!(
        acknowledged_blocks(&outputs).is_empty(),
        "contexts are full"
    );
    run_until(&mut engine, 12_300);
    let outputs = send(&mut engine, 58, 0, 2, parts[0], 12_300);
    assert_eq!(
        acknowledged_blocks(&outputs),
        [0],
        "expired contexts were freed"
    );
}

// ----- network key updates -----

/// A frame from DEVICE secured with `key` under key sequence number `sequence`.
fn under_key(short: u16, key: &security::Key, sequence: u8, counter: u32, aps: Vec<u8>) -> Vec<u8> {
    let header = nwk::Header {
        command: false,
        discover_route: 1,
        secure: true,
        destination: 0,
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
            key_sequence: sequence,
        }),
        key,
        &aps,
    );
    mac_from_device(
        mac::Address::Short(short),
        mac::Address::Short(0),
        mac::Kind::Data,
        nwk,
    )
}
fn report(counter: u8) -> Vec<u8> {
    aps::Frame {
        kind: aps::Kind::Data,
        delivery: aps::DELIVERY_UNICAST,
        ack_request: false,
        destination_endpoint: Some(1),
        group: None,
        cluster: 6,
        profile: 0x0104,
        source_endpoint: 1,
        counter,
        payload: vec![0x18, counter, 0x0a, 0, 0, 0x10, 1],
    }
    .encode()
}
fn reports(outputs: &[Output]) -> usize {
    outputs
        .iter()
        .filter(|o| matches!(o, Output::Indication(i) if i.cluster == 6))
        .count()
}
/// APS commands the coordinator sent, opened with `nwk_key` and, when secured, with
/// `link` and the key the command's key identifier names.
fn aps_commands(outputs: &[Output], nwk_key: &security::Key, link: &security::Key) -> Vec<Vec<u8>> {
    transmits(outputs)
        .iter()
        .filter_map(|(_, f)| nwk::decode_with(&f.payload, &[(nwk_key, 0), (nwk_key, 1)]).ok())
        .filter_map(|d| aps::parse(&d.payload))
        .filter(|p| p.frame.kind == aps::Kind::Command)
        .map(|p| match p.security.as_ref().map(|s| s.key_id) {
            Some(security::KEY_ID_TRANSPORT) => {
                p.open(&security::key_transport_key(link), COORDINATOR)
                    .unwrap()
                    .0
                    .payload
            }
            Some(_) => p.open(link, COORDINATOR).unwrap().0.payload,
            None => p.frame.payload,
        })
        .collect()
}

/// Distinct Switch-Key broadcasts (by NWK sequence number) under `key`, sequence 0.
fn switch_announcements(outputs: &[Output], key: &security::Key) -> usize {
    transmits(outputs)
        .iter()
        .filter(|(_, f)| f.destination == mac::Address::Short(0xffff))
        .filter_map(|(_, f)| nwk::decode(&f.payload, key, 0).ok())
        .filter(|d| {
            aps::parse(&d.payload).is_some_and(|p| {
                p.frame.kind == aps::Kind::Command && p.frame.payload == aps::switch_key(1)
            })
        })
        .map(|d| d.header.sequence)
        .collect::<std::collections::BTreeSet<_>>()
        .len()
}

#[test]
fn a_network_key_update_is_recorded_distributed_switched_and_completed() {
    let mut engine = started();
    let (short, old) = join(&mut engine, ROUTER_CAPABILITY);
    engine.handle(
        3_000,
        Input::Received {
            psdu: &under_key(short, &old, 0, 100, report(1)),
            lqi: 200,
            rssi: None,
        },
    );
    drain(&mut engine);
    // Refused while nothing changes: the same key.
    engine.handle(
        3_050,
        Input::Request(Request::RotateKey {
            key: old,
            broadcast: false,
            handle: 1,
        }),
    );
    assert_eq!(
        confirms(&drain(&mut engine)),
        [(
            1,
            Outcome::Rejected("the new network key must differ from the current one")
        )]
    );
    let new = [0x77; 16];
    engine.handle(
        3_100,
        Input::Request(Request::RotateKey {
            key: new,
            broadcast: false,
            handle: 4,
        }),
    );
    let outputs = drain(&mut engine);
    let intent = outputs
        .iter()
        .position(|o| matches!(o, Output::Persist(s)
            if s.key_update.as_ref().is_some_and(|u| u.key == new && u.sequence == 1 && !u.switching)
                && s.network.network_key == old))
        .expect("durable update");
    let first = outputs
        .iter()
        .position(|o| matches!(o, Output::Transmit { .. }))
        .expect("the key leaves");
    assert!(intent < first);
    // The device gets the new key under its key-transport key, inside the old network key.
    let mut transport = vec![aps::CMD_TRANSPORT_KEY, aps::KEY_TYPE_NETWORK];
    transport.extend(new);
    transport.push(1);
    transport.extend(DEVICE.to_le_bytes());
    transport.extend(COORDINATOR.to_le_bytes());
    assert_eq!(
        aps_commands(&outputs, &old, &DEFAULT_TC_LINK_KEY),
        [transport]
    );
    // Other changes wait.
    assert_eq!(
        change_channel(&mut engine, 3_200, 20, 5),
        [Output::Confirm {
            handle: 5,
            outcome: Outcome::Rejected("a network key update is in progress")
        }]
    );
    // Ten seconds later the switch is recorded, then announced three times a second apart
    // under the old key, then made.
    let outputs = run_until(&mut engine, 3_100 + 10_000 + 3_000);
    let recorded = outputs
        .iter()
        .position(|o| {
            matches!(o, Output::Persist(s)
            if s.key_update.as_ref().is_some_and(|u| u.switching))
        })
        .expect("switch recorded");
    let commands = aps_commands(&outputs, &old, &DEFAULT_TC_LINK_KEY);
    assert!(commands.iter().all(|c| *c == aps::switch_key(1)));
    // Three announcements, each repeated while the router did not repeat it.
    assert_eq!(switch_announcements(&outputs, &old), 3);
    let announced = outputs
        .iter()
        .position(|o| matches!(o, Output::Transmit { .. }))
        .unwrap();
    assert!(recorded < announced);
    let switched = outputs
        .iter()
        .position(|o| {
            matches!(o, Output::Persist(s)
            if s.network.network_key == new && s.network.key_sequence == 1
                && s.key_update.is_none()
                && s.previous_key.as_ref().is_some_and(|p| p.key == old && p.sequence == 0))
        })
        .expect("switched durably");
    let active = outputs
        .iter()
        .position(|o| *o == Output::NetworkKey { sequence: 1 })
        .unwrap();
    assert!(switched < active);
    assert!(outputs.contains(&Output::Confirm {
        handle: 4,
        outcome: Outcome::Delivered
    }));
    // Counters under the new key start afresh; those under the previous one are kept with it.
    assert_eq!(engine.state().incoming.get(&DEVICE), None);
    assert_eq!(
        engine
            .state()
            .previous_key
            .as_ref()
            .unwrap()
            .incoming
            .get(&DEVICE),
        Some(&100)
    );
    // The coordinator now sends under the new key.
    engine.handle(
        16_150,
        Input::Request(Request::Data(DataRequest {
            handle: 6,
            destination: Destination::Device(short),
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
    let sent = transmits(&drain(&mut engine));
    assert!(nwk::decode(&sent[0].1.payload, &new, 1).is_ok());
    assert!(nwk::decode(&sent[0].1.payload, &old, 0).is_err());
    // Under the previous key the device's frames are still accepted once each.
    engine.handle(
        16_160,
        Input::Received {
            psdu: &under_key(short, &old, 0, 101, report(3)),
            lqi: 200,
            rssi: None,
        },
    );
    let outputs = drain(&mut engine);
    assert_eq!(reports(&outputs), 1);
    // A device still using the previous key is sent the new key and the switch again,
    // under the previous key.
    let reminded = aps_commands(&outputs, &old, &DEFAULT_TC_LINK_KEY);
    assert_eq!(reminded.len(), 2, "{outputs:?}");
    assert_eq!(
        &reminded[0][..2],
        &[aps::CMD_TRANSPORT_KEY, aps::KEY_TYPE_NETWORK]
    );
    assert_eq!(&reminded[0][2..18], &new);
    assert_eq!(reminded[1], aps::switch_key(1));
    engine.handle(
        16_200,
        Input::Received {
            psdu: &under_key(short, &old, 0, 101, report(3)),
            lqi: 200,
            rssi: None,
        },
    );
    assert_eq!(
        reports(&drain(&mut engine)),
        0,
        "a replay under the old key"
    );
    // The device switched and counts from zero under the new key; once every device was
    // heard under it, the previous key is no longer kept.
    engine.handle(
        16_300,
        Input::Received {
            psdu: &under_key(short, &new, 1, 0, report(4)),
            lqi: 200,
            rssi: None,
        },
    );
    let outputs = drain(&mut engine);
    assert_eq!(reports(&outputs), 1);
    assert!(
        outputs
            .iter()
            .any(|o| matches!(o, Output::Persist(s) if s.previous_key.is_none()))
    );
    engine.handle(
        16_400,
        Input::Received {
            psdu: &under_key(short, &old, 0, 102, report(5)),
            lqi: 200,
            rssi: None,
        },
    );
    assert_eq!(reports(&drain(&mut engine)), 0);
}

#[test]
fn a_network_key_update_interrupted_by_a_restart_completes() {
    let mut engine = mesh();
    engine.handle(1_001, Input::Tick);
    drain(&mut engine);
    let new = [0x33; 16];
    engine.handle(
        2_000,
        Input::Request(Request::RotateKey {
            key: new,
            broadcast: false,
            handle: 1,
        }),
    );
    let intent = drain(&mut engine)
        .into_iter()
        .find_map(|o| match o {
            Output::Persist(s) if s.key_update.is_some() => Some(s),
            _ => None,
        })
        .unwrap();
    assert!(intent.running);
    // The process stopped after writing the update; a new engine distributes the key again
    // to every device and switches.
    let mut restarted = Engine::new(State::clone(&intent), Limits::default(), 90_000, 13);
    assert!(restarted.restarted_abruptly());
    drain(&mut restarted);
    restarted.handle(90_000, Input::Persisted);
    let outputs = run_until(&mut restarted, 90_000 + 30_000);
    let distributed = aps_commands(&outputs, &[0x5a; 16], &DEFAULT_TC_LINK_KEY)
        .into_iter()
        .filter(|c| c.first() == Some(&aps::CMD_TRANSPORT_KEY))
        .count();
    // R1 directly; R2 and FAR wait for route discoveries nobody answers here, and SLEEPY's
    // copy waits for a poll that never comes, which the switch waits for until it expired.
    assert_eq!(distributed, 1);
    let discovered: Vec<u16> = route_requests(&outputs)
        .iter()
        .filter(|r| r.options & (3 << 3) == 0)
        .map(|r| r.destination)
        .collect();
    assert!(discovered.contains(&R2.0) && discovered.contains(&FAR.0));
    assert!(outputs.contains(&Output::NetworkKey { sequence: 1 }));
    assert!(!outputs.iter().any(|o| matches!(o, Output::Confirm { .. })));
    assert_eq!(restarted.state().network.network_key, new);
    assert!(restarted.state().key_update.is_none());
    // An update recorded as switching only announces the switch again.
    let mut switching = intent;
    if let Some(update) = &mut switching.key_update {
        update.switching = true;
    }
    let mut again = Engine::new(*switching, Limits::default(), 200_000, 17);
    drain(&mut again);
    again.handle(200_000, Input::Persisted);
    let outputs = run_until(&mut again, 230_000);
    let commands = aps_commands(&outputs, &[0x5a; 16], &DEFAULT_TC_LINK_KEY);
    assert!(
        !commands
            .iter()
            .any(|c| c.first() == Some(&aps::CMD_TRANSPORT_KEY))
    );
    assert_eq!(
        commands
            .iter()
            .filter(|c| **c == aps::switch_key(1))
            .count(),
        3
    );
    assert_eq!(again.state().network.network_key, new);
}

#[test]
fn a_broadcast_key_distribution_reaches_every_device_in_one_frame() {
    let mut engine = started_mesh();
    let new = [0x44; 16];
    engine.handle(
        2_000,
        Input::Request(Request::RotateKey {
            key: new,
            broadcast: true,
            handle: 2,
        }),
    );
    let outputs = drain(&mut engine);
    let commands = aps_commands(&outputs, &[0x5a; 16], &DEFAULT_TC_LINK_KEY);
    let mut transport = vec![aps::CMD_TRANSPORT_KEY, aps::KEY_TYPE_NETWORK];
    transport.extend(new);
    transport.push(1);
    transport.extend(0u64.to_le_bytes());
    transport.extend(COORDINATOR.to_le_bytes());
    assert_eq!(commands, [transport]);
    let sent = transmits(&outputs);
    assert_eq!(sent[0].1.destination, mac::Address::Short(0xffff));
    // The sleeping child gets its copy at its poll.
    assert!(outputs.contains(&Output::SourceMatch(SourceMatch::AddShort(SLEEPY.0))));
    // A device that switched early is heard under the new key before the coordinator
    // switched, from a counter of its own; under an unknown key sequence it is not.
    let early = |sequence: u8, key: &security::Key| {
        let header = data_header(R1, 0, 30);
        let nwk = nwk::encode(
            &header,
            Some(nwk::Auxiliary {
                counter: 0,
                source: R1.1,
                key_sequence: sequence,
            }),
            key,
            &report(9),
        );
        mac_from_device(
            mac::Address::Short(R1.0),
            mac::Address::Short(0),
            mac::Kind::Data,
            nwk,
        )
    };
    engine.handle(
        2_050,
        Input::Received {
            psdu: &early(2, &new),
            lqi: 200,
            rssi: None,
        },
    );
    assert_eq!(reports(&drain(&mut engine)), 0);
    engine.handle(
        2_060,
        Input::Received {
            psdu: &early(1, &new),
            lqi: 200,
            rssi: None,
        },
    );
    assert_eq!(reports(&drain(&mut engine)), 1);
    assert_eq!(
        engine
            .state()
            .key_update
            .as_ref()
            .unwrap()
            .incoming
            .get(&R1.1),
        Some(&0)
    );
    // A second update waits for the first.
    engine.handle(
        2_100,
        Input::Request(Request::RotateKey {
            key: [0x45; 16],
            broadcast: false,
            handle: 3,
        }),
    );
    assert_eq!(
        confirms(&drain(&mut engine)),
        [(3, Outcome::Rejected("a network key update is in progress"))]
    );
}

// ----- restarts and radio priorities -----

#[test]
fn a_start_after_an_abrupt_stop_is_known_and_answers_to_polls_are_urgent() {
    let mut engine = started();
    let persisted = engine.state().clone();
    assert!(persisted.running);
    assert!(Engine::new(persisted, Limits::default(), 5_000, 1).restarted_abruptly());
    let stopped = engine.stopped().clone();
    assert!(!stopped.running);
    let resumed = Engine::new(stopped, Limits::default(), 5_000, 1);
    assert!(!resumed.restarted_abruptly());

    let mut engine = started_mesh();
    let outputs = data_to(&mut engine, 2_000, R1.0, 1);
    let direct = transmits(&outputs)[0].0;
    assert!(!engine.urgent(direct));
    data_to(&mut engine, 2_100, SLEEPY.0, 2);
    engine.handle(
        2_200,
        Input::Received {
            psdu: &poll_from(SLEEPY.0),
            lqi: 200,
            rssi: None,
        },
    );
    let answer = transmits(&drain(&mut engine))[0].0;
    assert!(engine.urgent(answer));
}
