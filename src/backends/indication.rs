//! Native command responses: the observer hands each event to the bounded actor queue, and
//! the reply it asks for leaves through the session's bounded reply queue (`replies`).
use super::zcl;
use crate::radio::{Event, events::Sender};
use anyhow::{Context, Result};
use tokio::{sync::oneshot, time::Instant};
use uuid::Uuid;

pub struct Indication {
    /// None for requests the gateway answers by itself (Time and Keep Alive reads, Poll
    /// Control check-ins).
    event: Option<Event>,
    reply: Option<Reply>,
    /// A prepared answer: (frame control, command, body).
    answer: Option<(u8, u8, Vec<u8>)>,
    /// The Time attributes a gateway-answered read asked for.
    time: Option<Vec<u16>>,
    protection: Protection,
    /// Whether the request arrived with APS (link-key) security, where the radio reports it.
    request_secured: Option<bool>,
    /// Seconds since 1970 a Tuya time synchronization answer counts from.
    tuya_epoch: i64,
    /// A Poll Control check-in: its answer asks for fast polling while the network's firmware
    /// update waits for this device or transfers (`crate::ota::FastPoll`).
    check_in: bool,
    /// Evidence for traffic statistics, sent without waiting: a Time read the driver answers.
    noted: Option<Event>,
}

/// How a reply is secured. Keep Alive answers always use APS (link-key) security, as BDB 3.1
/// requires; check-in answers follow the check-in; every other reply uses NWK security only.
#[derive(Clone, Copy)]
enum Protection {
    Network,
    Link,
    AsRequest,
}

/// The Time cluster the gateway serves to devices that read the coordinator's clock.
pub const TIME: u16 = 0x000a;
/// The Keep Alive cluster a Zigbee 4.0 (BDB 3.1) trust center serves on its endpoint.
pub const KEEP_ALIVE: u16 = 0x0025;
/// Poll Control: the trust center is the client that answers check-ins (BDB 3.1).
pub const POLL_CONTROL: u16 = 0x0020;
/// TC Keep-Alive Base: minutes between a device's keep-alive reads (the cluster default).
pub const KEEP_ALIVE_BASE_MINUTES: u8 = 10;
/// TC Keep-Alive Jitter: random seconds a device adds to each interval (the cluster default).
pub const KEEP_ALIVE_JITTER_SECONDS: u16 = 300;
/// Read Attributes Response records for the Keep Alive cluster; other attributes are
/// unsupported (0x86).
pub fn keep_alive_records(attributes: &[u16]) -> Vec<u8> {
    let mut out = vec![];
    for &id in attributes.iter().take(16) {
        out.extend(id.to_le_bytes());
        match id {
            0x0000 => out.extend([0, 0x20, KEEP_ALIVE_BASE_MINUTES]),
            0x0001 => {
                out.extend([0, 0x21]);
                out.extend(KEEP_ALIVE_JITTER_SECONDS.to_le_bytes());
            }
            _ => out.push(0x86),
        }
    }
    out
}
/// Seconds between the Unix epoch and the Zigbee epoch (2000-01-01 00:00:00 UTC).
const ZIGBEE_EPOCH: i64 = 946_684_800;
/// Read Attributes Response records for Time cluster attributes: the time and local time
/// from the gateway clock and its current UTC offset; daylight saving times are not known
/// and read as "not used"; unknown attributes are unsupported (0x86). With `local_epoch`, Time
/// itself is local seconds since 2000, as some firmware expects.
pub fn time_records(attributes: &[u16], unix: i64, offset: i64, local_epoch: bool) -> Vec<u8> {
    let now = (unix - ZIGBEE_EPOCH).clamp(0, 0xffff_fffe) as u32;
    let local = (unix + offset - ZIGBEE_EPOCH).clamp(0, 0xffff_fffe) as u32;
    let mut out = vec![];
    for &id in attributes.iter().take(16) {
        out.extend(id.to_le_bytes());
        let (kind, value): (u8, Vec<u8>) = match id {
            0x0000 if local_epoch => (0xe2, local.to_le_bytes().to_vec()),
            0x0000 | 0x0008 => (0xe2, now.to_le_bytes().to_vec()),
            // Master clock, master for time zone and daylight saving, superseding.
            0x0001 => (0x18, vec![0b1101]),
            0x0002 => (0x2b, (offset as i32).to_le_bytes().to_vec()),
            0x0003 | 0x0004 => (0xe2, u32::MAX.to_le_bytes().to_vec()),
            0x0005 => (0x2b, 0i32.to_le_bytes().to_vec()),
            0x0006 | 0x0007 => (0x23, local.to_le_bytes().to_vec()),
            0x0009 => (0xe2, now.saturating_add(86_400).to_le_bytes().to_vec()),
            _ => {
                out.push(0x86);
                continue;
            }
        };
        out.push(0);
        out.push(kind);
        out.extend(value);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The observer's dispatch followed by the reply sender's resolution.
    trait Deliver {
        async fn deliver(self, events: &Sender, expires: Instant) -> Result<Option<Response>>;
    }
    impl Deliver for Indication {
        async fn deliver(self, events: &Sender, expires: Instant) -> Result<Option<Response>> {
            match self.dispatch(events, expires).await? {
                Some(outgoing) => outgoing.resolve().await,
                None => Ok(None),
            }
        }
    }

    fn command() -> Indication {
        Indication::new(
            Uuid::nil(),
            "0x00124b0000000001".into(),
            0x1234,
            1,
            6,
            zcl::parse(&[1, 42, 1]).unwrap(),
            true,
        )
        .unwrap()
        .unwrap()
    }

    #[test]
    fn heard_attaches_the_frame_reception_to_reports_and_commands() {
        let link = crate::radio::Link {
            lqi: Some(180),
            rssi: Some(-61),
        };
        let Some(Event::ClusterCommand { link: got, .. }) = command().heard(link).event else {
            panic!("command indication");
        };
        assert_eq!(got, link);
        // Report Attributes, server to client: On/Off on.
        let report = Indication::new(
            Uuid::nil(),
            "0x00124b0000000001".into(),
            0x1234,
            1,
            6,
            zcl::parse(&[0x18, 3, 0x0a, 0, 0, 0x10, 1]).unwrap(),
            true,
        )
        .unwrap()
        .unwrap();
        let Some(Event::Reports { link: got, .. }) = report.heard(link).event else {
            panic!("report indication");
        };
        assert_eq!(got, link);
    }

    #[tokio::test]
    async fn time_cluster_reads_are_answered_from_the_gateway_clock() {
        // 2026-01-01 00:00:00 UTC, one hour ahead: time, status, zone, local time, unknown.
        let unix = 1_767_225_600;
        let records = time_records(&[0x0000, 0x0001, 0x0002, 0x0007, 0x00ff], unix, 3600, false);
        let since_2000 = (unix - 946_684_800) as u32;
        let mut expected = vec![0, 0, 0, 0xe2];
        expected.extend(since_2000.to_le_bytes());
        expected.extend([1, 0, 0, 0x18, 0b1101, 2, 0, 0, 0x2b]);
        expected.extend(3600i32.to_le_bytes());
        expected.extend([7, 0, 0, 0x23]);
        expected.extend((since_2000 + 3600).to_le_bytes());
        expected.extend([0xff, 0, 0x86]);
        assert_eq!(records, expected);
        // Local-epoch firmware reads Time itself as local seconds since 2000.
        let local = time_records(&[0x0000], unix, 3600, true);
        assert_eq!(&local[4..], &(since_2000 + 3600).to_le_bytes());
        // A read request (client to server, sequence 9) of Time 0x0000 gets a global Read
        // Attributes Response without involving the actor.
        let read = Indication::new(
            Uuid::nil(),
            "0x00124b0000000001".into(),
            0x1234,
            1,
            TIME,
            zcl::parse(&[0x00, 9, 0x00, 0x00, 0x00]).unwrap(),
            true,
        )
        .unwrap()
        .unwrap();
        let (hub, mut incoming) = crate::radio::events::channel();
        let response = read
            .deliver(
                &hub.network(),
                Instant::now() + std::time::Duration::from_secs(1),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&response.payload[..6], &[0x18, 9, 0x01, 0, 0, 0]);
        assert_eq!(response.payload[6], 0xe2);
        assert!(!response.aps_security);
        // The gateway learns of the request for traffic statistics, without being asked.
        match incoming.try_recv().unwrap().event {
            Event::TimeRequested { network, ieee } => {
                assert_eq!(
                    (network, ieee.as_str()),
                    (Uuid::nil(), "0x00124b0000000001")
                );
            }
            _ => panic!("expected a time request"),
        }
        assert!(incoming.try_recv().is_err());
    }

    async fn answer(cluster: u16, frame: &[u8], secured: Option<bool>) -> Option<Response> {
        let (hub, _incoming) = crate::radio::events::channel();
        Indication::new(
            Uuid::nil(),
            "0x00124b0000000001".into(),
            0x1234,
            1,
            cluster,
            zcl::parse(frame).unwrap(),
            true,
        )
        .unwrap()
        .unwrap()
        .secured(secured)
        .deliver(
            &hub.network(),
            Instant::now() + std::time::Duration::from_secs(1),
        )
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn keep_alive_reads_are_answered_under_aps_security() {
        // A Keep Alive read is no time request: nothing reaches the gateway.
        let (hub, mut incoming) = crate::radio::events::channel();
        Indication::new(
            Uuid::nil(),
            "0x00124b0000000001".into(),
            0x1234,
            1,
            KEEP_ALIVE,
            zcl::parse(&[0x00, 3, 0x00, 0, 0]).unwrap(),
            true,
        )
        .unwrap()
        .unwrap()
        .deliver(
            &hub.network(),
            Instant::now() + std::time::Duration::from_secs(1),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(incoming.try_recv().is_err());
        // Base, Jitter and an unknown attribute, read with sequence 4.
        let response = answer(KEEP_ALIVE, &[0x00, 4, 0x00, 0, 0, 1, 0, 9, 0], Some(true))
            .await
            .unwrap();
        assert_eq!(
            response.payload,
            [
                0x18, 4, 0x01, 0, 0, 0, 0x20, 10, 1, 0, 0, 0x21, 0x2c, 0x01, 9, 0, 0x86
            ]
        );
        assert!(response.aps_security);
        // BDB 3.1 requires the APS-secured answer whatever the request carried.
        assert!(
            answer(KEEP_ALIVE, &[0x00, 5, 0x00, 0, 0], None)
                .await
                .unwrap()
                .aps_security
        );
    }

    #[tokio::test]
    async fn check_ins_are_answered_without_fast_polling_and_with_the_request_security() {
        // Check-in: cluster-specific, server to client, sequence 7.
        let check_in = [0x09, 7, 0x00];
        let response = answer(POLL_CONTROL, &check_in, Some(true)).await.unwrap();
        assert_eq!(response.payload, [0x11, 7, 0x00, 0, 0, 0]);
        assert!(response.aps_security);
        for secured in [Some(false), None] {
            let response = answer(POLL_CONTROL, &check_in, secured).await.unwrap();
            assert!(!response.aps_security);
        }
        // A client-to-server Poll Control command is not a check-in: it gets no prepared
        // answer and waits for the gateway instead.
        assert!(
            Indication::new(
                Uuid::nil(),
                "0x00124b0000000001".into(),
                0x1234,
                1,
                POLL_CONTROL,
                zcl::parse(&[0x01, 7, 0x00]).unwrap(),
                true,
            )
            .unwrap()
            .is_some_and(|i| i.answer.is_none())
        );
    }

    #[tokio::test]
    async fn a_firmware_update_asks_its_device_alone_to_poll_fast_at_check_in() {
        let (hub, _incoming) = crate::radio::events::channel();
        let events = hub.network();
        let check_in = |ieee: &str| {
            Indication::new(
                Uuid::nil(),
                ieee.into(),
                0x1234,
                1,
                POLL_CONTROL,
                zcl::parse(&[0x09, 7, 0x00]).unwrap(),
                true,
            )
            .unwrap()
            .unwrap()
        };
        let answer = |indication: Indication| {
            let events = events.clone();
            async move {
                indication
                    .deliver(&events, Instant::now() + std::time::Duration::from_secs(1))
                    .await
                    .unwrap()
                    .unwrap()
                    .payload
            }
        };
        // An hour of update left: 30 s of fast polling (120 quarter-seconds), for the update's
        // device only, whatever the case of its address.
        events.fast_poll().set(Some((
            "0x00124B0000000001".into(),
            Instant::now() + std::time::Duration::from_secs(3600),
        )));
        assert_eq!(
            answer(check_in("0x00124b0000000001")).await,
            [0x11, 7, 0x00, 1, 120, 0]
        );
        assert_eq!(
            answer(check_in("0x00124b0000000002")).await,
            [0x11, 7, 0x00, 0, 0, 0]
        );
        // Ten seconds left: never longer than the update.
        events.fast_poll().set(Some((
            "0x00124b0000000001".into(),
            Instant::now() + std::time::Duration::from_secs(10),
        )));
        let payload = answer(check_in("0x00124b0000000001")).await;
        let quarters = u16::from_le_bytes([payload[4], payload[5]]);
        assert_eq!(payload[3], 1);
        assert!((36..=40).contains(&quarters), "{quarters}");
        // An update past its deadline, or none, starts nothing.
        events.fast_poll().set(Some((
            "0x00124b0000000001".into(),
            Instant::now() - std::time::Duration::from_secs(1),
        )));
        assert_eq!(
            answer(check_in("0x00124b0000000001")).await,
            [0x11, 7, 0x00, 0, 0, 0]
        );
        events.fast_poll().set(None);
        assert_eq!(
            answer(check_in("0x00124b0000000001")).await,
            [0x11, 7, 0x00, 0, 0, 0]
        );
    }

    #[tokio::test]
    async fn check_ins_reach_the_gateway_as_cluster_commands() {
        let (hub, mut incoming) = crate::radio::events::channel();
        let response = Indication::new(
            Uuid::nil(),
            "0x00124b0000000001".into(),
            0x1234,
            1,
            POLL_CONTROL,
            zcl::parse(&[0x09, 7, 0x00]).unwrap(),
            true,
        )
        .unwrap()
        .unwrap()
        .deliver(
            &hub.network(),
            Instant::now() + std::time::Duration::from_secs(1),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(response.payload, [0x11, 7, 0x00, 0, 0, 0]);
        let Event::ClusterCommand {
            command, response, ..
        } = incoming.recv().await.unwrap().event
        else {
            panic!("check-in command");
        };
        assert_eq!((command.cluster, command.command), (POLL_CONTROL, 0));
        assert!(response.is_none());
    }

    #[tokio::test]
    async fn missing_actor_receipt_never_fabricates_success_or_waits_without_a_deadline() {
        let (hub, mut incoming) = crate::radio::events::channel();
        let sender = hub.network();
        let (result, ()) = tokio::join!(
            command().deliver(&sender, Instant::now() + std::time::Duration::from_secs(1)),
            async {
                drop(incoming.recv().await.unwrap());
            }
        );
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("receipt unavailable")
        );

        let result = command()
            .deliver(
                &sender,
                Instant::now() + std::time::Duration::from_millis(5),
            )
            .await;
        assert!(result.unwrap_err().to_string().contains("deadline elapsed"));
        if let Event::ClusterCommand {
            response: Some(response),
            ..
        } = incoming.recv().await.unwrap().event
        {
            assert!(
                response
                    .send(crate::device_events::CommandReply::Status(0))
                    .is_err(),
                "an expired receipt cannot authorize a later transmission"
            );
        } else {
            panic!("missing response owner");
        }
    }

    #[tokio::test]
    async fn ias_zone_frames_become_observations_and_are_answered_by_the_gateway() {
        let (hub, mut incoming) = crate::radio::events::channel();
        let sender = hub.network();
        let indication = |frame: &[u8]| {
            Indication::new(
                Uuid::nil(),
                "0x00124b0000000001".into(),
                0x1234,
                1,
                crate::device_events::IAS_ZONE,
                zcl::parse(frame).unwrap(),
                true,
            )
            .unwrap()
            .unwrap()
        };
        // Zone Enroll Request: contact sensor (0x0015), manufacturer 0x1234.
        let (response, event) = tokio::join!(
            indication(&[0x09, 5, 1, 0x15, 0, 0x34, 0x12])
                .deliver(&sender, Instant::now() + std::time::Duration::from_secs(1)),
            incoming.recv()
        );
        assert_eq!(response.unwrap().unwrap().payload, [0x11, 5, 0, 0, 23]);
        let Event::Reports { reports, .. } = event.unwrap().event else {
            panic!("enroll request is an observation");
        };
        assert_eq!(
            (reports[0].attribute, &reports[0].value),
            (1, &serde_json::json!(0x15))
        );
        // Zone Status Change Notification: alarm 1 and battery low.
        let (response, event) = tokio::join!(
            indication(&[0x09, 6, 0, 0x09, 0, 0, 1, 0, 0])
                .deliver(&sender, Instant::now() + std::time::Duration::from_secs(1)),
            incoming.recv()
        );
        assert_eq!(response.unwrap().unwrap().payload, [0x10, 6, 0x0b, 0, 0]);
        let Event::Reports { reports, .. } = event.unwrap().event else {
            panic!("notification is an observation");
        };
        assert_eq!(
            (reports[0].attribute, &reports[0].value),
            (2, &serde_json::json!(9))
        );
    }

    #[tokio::test]
    async fn tuya_reports_become_observations_and_time_requests_are_answered() {
        let (hub, mut incoming) = crate::radio::events::channel();
        let sender = hub.network();
        let indication = |frame: &[u8]| {
            Indication::new(
                Uuid::nil(),
                "0x00124b0000000001".into(),
                0x1234,
                1,
                crate::tuya::CLUSTER,
                zcl::parse(frame).unwrap(),
                true,
            )
            .unwrap()
            .unwrap()
        };
        // Data report, default response disabled: dp 2 value 215.
        let (response, event) = tokio::join!(
            indication(&[0x19, 4, 0x02, 0, 9, 2, 2, 0, 4, 0, 0, 0, 215])
                .deliver(&sender, Instant::now() + std::time::Duration::from_secs(1)),
            incoming.recv()
        );
        assert!(response.unwrap().is_none());
        let Event::Reports { reports, .. } = event.unwrap().event else {
            panic!("report is an observation");
        };
        assert_eq!(
            (reports[0].cluster, reports[0].attribute, &reports[0].value),
            (0xef00, 2, &serde_json::json!(215))
        );
        // Time synchronization request: answered with UTC and local time.
        let (response, _) = tokio::join!(
            indication(&[0x09, 5, 0x24, 0, 0])
                .deliver(&sender, Instant::now() + std::time::Duration::from_secs(1)),
            incoming.recv()
        );
        let payload = response.unwrap().unwrap().payload;
        assert_eq!(payload[..5], [0x11, 5, 0x24, 8, 0]);
        assert_eq!(payload.len(), 13);
        let utc = |p: &[u8]| i64::from(u32::from_be_bytes(p[5..9].try_into().unwrap()));
        let now = chrono::Utc::now().timestamp();
        assert!((utc(&payload) - now).abs() < 60);
        // A definition with timeStart "2000" counts from 2000-01-01.
        let f = crate::tuya::fingerprints()
            .iter()
            .find(|f| {
                crate::tuya::device(f.manufacturer.get(), f.model.get())
                    .is_some_and(|d| d.time_start == crate::tuya::TimeStart::Y2000)
            })
            .unwrap();
        let (response, _) = tokio::join!(
            indication(&[0x09, 6, 0x24, 0, 0])
                .tuya_device(f.manufacturer.get(), f.model.get())
                .deliver(&sender, Instant::now() + std::time::Duration::from_secs(1)),
            incoming.recv()
        );
        let payload = response.unwrap().unwrap().payload;
        assert!((utc(&payload) - (now - 946_684_800)).abs() < 60);
        // Gateway status request (0x25): answered at once with status 1 (connected),
        // payload size 1 as a little-endian u16 first; nothing reaches the gateway.
        let response = indication(&[0x09, 7, 0x25, 0, 7])
            .deliver(&sender, Instant::now() + std::time::Duration::from_secs(1))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(response.payload, [0x11, 7, 0x25, 1, 0, 1]);
        assert_eq!(response.cluster, crate::tuya::CLUSTER);
        assert!(!response.aps_security);
        assert!(incoming.try_recv().is_err());
    }

    #[tokio::test]
    async fn ota_requests_receive_cluster_specific_frames_with_the_device_sequence() {
        let (hub, mut incoming) = crate::radio::events::channel();
        let sender = hub.network();
        // Query Next Image, client to server, sequence 9.
        let query = Indication::new(
            Uuid::nil(),
            "0x00124b0000000001".into(),
            0x1234,
            1,
            crate::ota::CLUSTER,
            zcl::parse(&[1, 9, 1, 0, 0x34, 0x12, 0x78, 0x56, 0, 0, 0, 1]).unwrap(),
            true,
        )
        .unwrap()
        .unwrap();
        let (result, ()) = tokio::join!(
            query.deliver(&sender, Instant::now() + std::time::Duration::from_secs(1)),
            async {
                if let Event::ClusterCommand {
                    response: Some(response),
                    ..
                } = incoming.recv().await.unwrap().event
                {
                    response.send(crate::ota::query_response(None)).unwrap();
                }
            }
        );
        let response = result.unwrap().unwrap();
        // Cluster-specific, server to client, default response disabled; NO_IMAGE_AVAILABLE.
        assert_eq!(response.payload, [0x19, 9, 0x02, 0x98]);
        // Server-originated OTA frames are never answered by this owner.
        let notify = Indication::new(
            Uuid::nil(),
            "0x00124b0000000001".into(),
            0x1234,
            1,
            crate::ota::CLUSTER,
            zcl::parse(&[0x19, 3, 0, 0, 100]).unwrap(),
            true,
        )
        .unwrap();
        assert!(notify.is_none_or(|n| n.reply.is_none()));
    }
}
struct Reply {
    address: u16,
    ieee: String,
    endpoint: u8,
    cluster: u16,
    manufacturer: Option<u16>,
    sequence: u8,
    command: u8,
    server_to_client: bool,
    disabled: bool,
}
/// Build the reply frame: reversed direction, default response disabled, the device's
/// sequence. A successful Default Response is omitted when the device disabled it.
fn frame(reply: &Reply, answer: crate::device_events::CommandReply) -> Option<Vec<u8>> {
    use crate::device_events::CommandReply;
    let (frame_type, command, body) = match answer {
        CommandReply::Status(0) if reply.disabled => return None,
        CommandReply::Status(status) => (0, 0x0b, vec![reply.command, status]),
        CommandReply::Frame { command, payload } => (1, command, payload),
    };
    let mut payload = vec![
        frame_type
            | 0x10
            | if reply.server_to_client { 0 } else { 8 }
            | if reply.manufacturer.is_some() { 4 } else { 0 },
    ];
    if let Some(manufacturer) = reply.manufacturer {
        payload.extend(manufacturer.to_le_bytes());
    }
    payload.extend([reply.sequence, command]);
    payload.extend(body);
    Some(payload)
}
#[derive(Debug)]
pub struct Response {
    pub address: u16,
    pub ieee: String,
    pub endpoint: u8,
    pub cluster: u16,
    pub payload: Vec<u8>,
    /// Send with APS (link-key) security in addition to NWK security.
    pub aps_security: bool,
}
impl Indication {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        network: Uuid,
        ieee: String,
        address: u16,
        endpoint: u8,
        cluster: u16,
        packet: zcl::Packet,
        unicast: bool,
    ) -> Result<Option<Self>> {
        // Other cluster-specific replies may already belong to a live exchange.
        // Only the implemented remote command families and OTA Upgrade client
        // requests (Query Next Image, Image Block/Page, Upgrade End) use this owner.
        let ota = cluster == crate::ota::CLUSTER
            && !packet.server_to_client
            && matches!(packet.command, 0x01 | 0x03 | 0x04 | 0x06);
        let ias = cluster == crate::device_events::IAS_ZONE
            && packet.server_to_client
            && matches!(packet.command, 0 | 1);
        let tuya = cluster == crate::tuya::CLUSTER
            && packet.server_to_client
            && matches!(packet.command, 0x01 | 0x02 | 0x05 | 0x06 | 0x24);
        // A Tuya MCU asking whether the gateway is connected (0x25) is told it is, as
        // zigbee-herdsman-converters and ZHA answer; the request is not an observation.
        if cluster == crate::tuya::CLUSTER
            && unicast
            && packet.frame_type == 1
            && packet.server_to_client
            && packet.command == 0x25
        {
            return Ok(Some(Self {
                event: None,
                reply: Some(Reply {
                    address,
                    ieee,
                    endpoint,
                    cluster,
                    manufacturer: None,
                    sequence: packet.sequence,
                    command: 0x25,
                    server_to_client: true,
                    disabled: true,
                }),
                // Cluster-specific, client to server, default response disabled.
                answer: Some((0x11, 0x25, crate::tuya::gateway_status_response())),
                time: None,
                protection: Protection::Network,
                request_secured: None,
                tuya_epoch: 0,
                check_in: false,
                noted: None,
            }));
        }
        // A device reading the coordinator's Time cluster gets the gateway clock at once, and
        // a Zigbee 4.0 device checking that its trust center is alive gets the Keep Alive
        // timing under APS security.
        if matches!(cluster, TIME | KEEP_ALIVE)
            && unicast
            && packet.frame_type == 0
            && packet.command == 0x00
            && !packet.server_to_client
            && packet.manufacturer.is_none()
            && packet.payload.len().is_multiple_of(2)
        {
            let ids = packet
                .payload
                .chunks(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect::<Vec<_>>();
            let (body, protection) = if cluster == TIME {
                let body = time_records(
                    &ids,
                    chrono::Utc::now().timestamp(),
                    chrono::Local::now().offset().local_minus_utc().into(),
                    false,
                );
                (body, Protection::Network)
            } else {
                (keep_alive_records(&ids), Protection::Link)
            };
            let noted = (cluster == TIME).then(|| Event::TimeRequested {
                network,
                ieee: ieee.clone(),
            });
            return Ok(Some(Self {
                event: None,
                reply: Some(Reply {
                    address,
                    ieee,
                    endpoint,
                    cluster,
                    manufacturer: None,
                    sequence: packet.sequence,
                    command: packet.command,
                    server_to_client: false,
                    disabled: true,
                }),
                answer: Some((0x18, 0x01, body)),
                time: (cluster == TIME).then_some(ids),
                protection,
                request_secured: None,
                tuya_epoch: 0,
                check_in: false,
                noted,
            }));
        }
        // A Poll Control check-in gets a Check-in Response at once: fast polling only for the
        // device a firmware update waits for; the gateway still receives the check-in as a
        // cluster command.
        if cluster == POLL_CONTROL
            && unicast
            && packet.frame_type == 1
            && packet.command == 0x00
            && packet.server_to_client
            && packet.manufacturer.is_none()
        {
            let sequence = packet.sequence;
            let event =
                crate::device_events::indication(network, ieee.clone(), endpoint, cluster, packet)?;
            return Ok(Some(Self {
                event,
                reply: Some(Reply {
                    address,
                    ieee,
                    endpoint,
                    cluster,
                    manufacturer: None,
                    sequence,
                    command: 0x00,
                    server_to_client: true,
                    disabled: true,
                }),
                // Cluster-specific, client to server, default response disabled; start fast
                // polling false, fast poll timeout 0, unless the network's firmware update
                // waits for this device (decided when the answer is prepared).
                answer: Some((0x11, 0x00, vec![0, 0, 0])),
                time: None,
                protection: Protection::AsRequest,
                request_secured: None,
                tuya_epoch: 0,
                check_in: true,
                noted: None,
            }));
        }
        let reply = (unicast
            && packet.frame_type == 1
            && (matches!(cluster, 6 | 8 | 0x0300) || ota || ias || tuya))
            .then(|| Reply {
                address,
                ieee: ieee.clone(),
                endpoint,
                cluster,
                manufacturer: packet.manufacturer,
                sequence: packet.sequence,
                command: packet.command,
                server_to_client: packet.server_to_client,
                disabled: packet.disable_default_response,
            });
        Ok(
            crate::device_events::indication(network, ieee, endpoint, cluster, packet)?.map(
                |event| Self {
                    event: Some(event),
                    reply,
                    answer: None,
                    time: None,
                    protection: Protection::Network,
                    request_secured: None,
                    tuya_epoch: 0,
                    check_in: false,
                    noted: None,
                },
            ),
        )
    }
    /// Answer a Time read with local seconds since 2000 for firmware that reads Time that way
    /// (Aqara plugs and thermostats; zigbee-herdsman-converters `customTimeResponse("2000_LOCAL")`).
    pub fn local_epoch(mut self, local: bool) -> Self {
        if local && let (Some(ids), Some((_, _, body))) = (&self.time, &mut self.answer) {
            *body = time_records(
                ids,
                chrono::Utc::now().timestamp(),
                chrono::Local::now().offset().local_minus_utc().into(),
                true,
            );
        }
        self
    }
    /// Answer a Tuya time synchronization request with the epoch of the device's imported
    /// definition (`crate::tuya::time_epoch`); without it the answer counts from 1970.
    pub fn tuya_device(mut self, manufacturer: &str, model: &str) -> Self {
        if self
            .reply
            .as_ref()
            .is_some_and(|r| r.cluster == crate::tuya::CLUSTER && r.command == 0x24)
        {
            self.tuya_epoch = crate::tuya::time_epoch(crate::tuya::device(manufacturer, model));
        }
        self
    }
    /// Record whether the request arrived with APS (link-key) security; `None` where the
    /// radio does not report it.
    pub fn secured(mut self, secured: Option<bool>) -> Self {
        self.request_secured = secured;
        self
    }
    /// Whether the reply goes out with APS (link-key) security.
    fn aps_security(&self) -> bool {
        match self.protection {
            Protection::Network => false,
            Protection::Link => true,
            Protection::AsRequest => self.request_secured == Some(true),
        }
    }
    /// Attach the last-hop reception of the frame this indication was decoded from.
    pub fn heard(mut self, link: crate::radio::Link) -> Self {
        if let Some(Event::Reports { link: value, .. }) = &mut self.event {
            *value = link;
        }
        if let Some(Event::ClusterCommand { link: value, .. }) = &mut self.event {
            *value = link;
        }
        self
    }
    /// Hand the indication's event to the gateway and return the reply it asks for, without
    /// waiting for anything but the event queue: a reply that depends on the gateway's
    /// interpretation carries its receipt, which the reply sender awaits. Queueing, the
    /// receipt and transmission share `expires`.
    pub async fn dispatch(self, events: &Sender, expires: Instant) -> Result<Option<Outgoing>> {
        let aps_security = self.aps_security();
        if let Some(event) = self.noted
            && let Err(error) = events.try_send(event)
        {
            tracing::debug!(%error, "time request left uncounted");
        }
        let tuya_epoch = self.tuya_epoch;
        if let Some((control, command, mut body)) = self.answer {
            // A check-in of the device a firmware update waits for asks it to poll fast, so it
            // collects the Image Notify that follows; any other check-in does not.
            if self.check_in
                && let Some(reply) = &self.reply
            {
                body = events.check_in_response(&reply.ieee).to_vec();
            }
            // A prepared answer does not wait for the gateway. A check-in still reaches it,
            // as evidence that the device is awake.
            if let Some(event) = self.event {
                tokio::time::timeout_at(expires, events.send(event))
                    .await
                    .context("command interpretation deadline elapsed")??;
            }
            return Ok(self.reply.map(|reply| {
                let mut payload = vec![control, reply.sequence, command];
                payload.extend(body);
                Outgoing {
                    reply,
                    aps_security,
                    expires,
                    answer: Answer::Frame(payload),
                }
            }));
        }
        let Some(mut event) = self.event else {
            return Ok(None);
        };
        let Some(reply) = self.reply else {
            events.send(event).await?;
            return Ok(None);
        };
        // IAS Zone frames become observations; the gateway answers them itself: an enroll
        // response for an enroll request, a Default Response for a status notification.
        if !matches!(event, Event::ClusterCommand { .. }) {
            tokio::time::timeout_at(expires, events.send(event))
                .await
                .context("command interpretation deadline elapsed")??;
            let answer = match (reply.cluster, reply.command) {
                (crate::device_events::IAS_ZONE, 1) => crate::device_events::CommandReply::Frame {
                    command: 0,
                    payload: vec![0, crate::device_events::IAS_ZONE_ID],
                },
                (crate::tuya::CLUSTER, 0x24) => crate::device_events::CommandReply::Frame {
                    command: 0x24,
                    payload: crate::tuya::time_response(
                        chrono::Utc::now().timestamp(),
                        chrono::Local::now().offset().local_minus_utc().into(),
                        tuya_epoch,
                    ),
                },
                _ => crate::device_events::CommandReply::Status(0),
            };
            return Ok(frame(&reply, answer).map(|payload| Outgoing {
                reply,
                aps_security,
                expires,
                answer: Answer::Frame(payload),
            }));
        }
        let (tx, rx) = oneshot::channel();
        if let Event::ClusterCommand { response, .. } = &mut event {
            *response = Some(tx);
        }
        tokio::time::timeout_at(expires, events.send(event))
            .await
            .context("command interpretation deadline elapsed")??;
        Ok(Some(Outgoing {
            reply,
            aps_security,
            expires,
            answer: Answer::Receipt(rx),
        }))
    }
}
/// What a reply carries: a frame decided without the gateway, or the gateway's
/// interpretation receipt that decides it.
enum Answer {
    Frame(Vec<u8>),
    Receipt(oneshot::Receiver<crate::device_events::CommandReply>),
}
/// A reply an indication asks for, queued for the reply sender.
pub struct Outgoing {
    reply: Reply,
    aps_security: bool,
    expires: Instant,
    answer: Answer,
}
impl Outgoing {
    /// The device the reply goes to.
    pub fn ieee(&self) -> &str {
        &self.reply.ieee
    }
    /// When the reply stops being worth sending: the indication's deadline.
    pub fn expires(&self) -> Instant {
        self.expires
    }
    /// The reply frame, once the gateway's receipt (if any) arrived; `None` when no reply is
    /// sent (a successful Default Response the device disabled).
    pub async fn resolve(self) -> Result<Option<Response>> {
        let Self {
            reply,
            aps_security,
            expires,
            answer,
        } = self;
        let payload = match answer {
            Answer::Frame(payload) => Some(payload),
            Answer::Receipt(receipt) => {
                let answer = tokio::time::timeout_at(expires, receipt)
                    .await
                    .context("command interpretation deadline elapsed")?
                    .context("command interpretation receipt unavailable")?;
                frame(&reply, answer)
            }
        };
        Ok(payload.map(|payload| Response {
            address: reply.address,
            ieee: reply.ieee,
            endpoint: reply.endpoint,
            cluster: reply.cluster,
            payload,
            aps_security,
        }))
    }
}
