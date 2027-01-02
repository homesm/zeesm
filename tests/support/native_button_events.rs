use super::*;
#[path = "button_stream.rs"]
pub(crate) mod stream;

#[tokio::test]
async fn native_button_default_responses_obey_wire_status_direction_and_delivery_mode() {
    for (delivery, requested) in [
        ("unicast", false),
        ("unicast", true),
        ("broadcast", true),
        ("group", true),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let audit = directory.path().join("responses.jsonl");
        let mut extra = vec![
            "--button-events",
            "--button-response-audit",
            audit.to_str().unwrap(),
            "--button-delivery",
            delivery,
        ];
        if requested {
            extra.push("--button-default-responses");
        }
        let w = World::start_extra(false, &extra).await;
        // The interview's reads send rounds of their own, whose Default Responses may still be
        // leaving; those heard before the device was known all report an unsupported command.
        let before = audit_records(&audit).0.len();
        let resource = w.get("/api/v1/resources").await["items"][0].clone();
        let component = resource["components"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| {
                c["endpoint"] == 1
                    && c["capabilities"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|cap| cap["id"] == "zeesm.switch")
            })
            .unwrap()["id"]
            .as_str()
            .unwrap();
        let mut socket = stream::connect(&w.url, &w.token).await;
        stream::subscribe(
            &mut socket,
            json!({"filter":{"kinds":["event"],"resources":[resource["id"]]}}),
        )
        .await;
        assert_eq!(
            w.execute("component", component, "device.read", json!({}))
                .await["status"],
            "succeeded"
        );
        let events = stream::events(&mut socket, 5).await;
        assert!(events.iter().all(|e| e["data"]["event"] == "action"));
        let sequence = round(&audit, before);
        let expected: Vec<Value> = if delivery != "unicast" {
            vec![]
        } else {
            [(6,1,vec![0x18,sequence,0x0b,1,0]), (6,1,vec![0x18,sequence,0x0b,1,0]),
                (8,1,vec![0x18,sequence,0x0b,1,0]), (8,1,vec![0x18,sequence,0x0b,3,0]),
                (6,1,vec![0x18,sequence,0x0b,1,0x80]), (6,1,vec![0x10,sequence,0x0b,1,0x81]),
                (6,1,vec![0x1c,0x7c,0x11,sequence,0x0b,1,0x83]), (6,240,vec![0x18,sequence,0x0b,1,0x81]),
                (8,1,vec![0x18,sequence,0x0b,1,0x85]), (8,1,vec![0x18,sequence,0x0b,2,0])]
                .into_iter().filter(|(_,_,bytes)| requested || bytes.last() != Some(&0))
                .map(|(cluster,endpoint,bytes)| json!({"cluster":cluster,"endpoint":endpoint,"bytes":bytes})).collect()
        };
        answered(&audit, sequence, expected.len()).await;
        // Includes the trailing global Default Response and checks no reply loop.
        tokio::time::sleep(Wait::from_millis(150)).await;
        assert_eq!(
            audit_records(&audit).0.len(),
            before + 1,
            "the read sends one fixture round"
        );
        assert_eq!(
            replies(&audit, sequence),
            expected,
            "delivery={delivery}, requested={requested}"
        );
    }
}

#[tokio::test]
async fn native_button_events_preserve_repeated_frames_and_reject_malformed_commands() {
    let w = World::start_extra(false, &["--button-events"]).await;
    let resource = w.get("/api/v1/resources").await["items"][0].clone();
    assert!(
        resource["components"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["endpoint"] == 2
                && c["capabilities"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|cap| cap["id"] == "zeesm.button")),
        "remote output clusters must match on secondary endpoints without a Basic server"
    );
    let component = resource["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| {
            c["endpoint"] == 1
                && c["capabilities"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|v| v["id"] == "zeesm.switch")
        })
        .unwrap()["id"]
        .as_str()
        .unwrap();
    let mut socket = stream::connect(&w.url, &w.token).await;
    let filter = json!({"kinds":["event"],"resources":[resource["id"]]});
    let at = stream::subscribe(&mut socket, json!({"filter":filter})).await;
    assert_eq!(
        w.execute("component", component, "device.read", json!({}))
            .await["status"],
        "succeeded"
    );
    let events = stream::events(&mut socket, 5).await;
    let actions: Vec<_> = events
        .iter()
        .map(|e| e["data"]["parameters"]["action"].as_str().unwrap())
        .collect();
    assert_eq!(
        actions,
        [
            "on",
            "on",
            "brightness_move_up",
            "brightness_stop",
            "brightness_step_down"
        ]
    );
    assert_ne!(events[0]["cursor"], events[1]["cursor"]);
    assert_eq!(
        events[0]["data"]["zcl_sequence"],
        events[1]["data"]["zcl_sequence"]
    );
    for event in &events {
        assert_eq!(event["data"]["resource_id"], resource["id"]);
        assert_eq!(event["data"]["endpoint"], 1);
    }
    assert_eq!(events[2]["data"]["parameters"]["rate"], 30);
    assert_eq!(events[4]["data"]["parameters"]["transition_ms"], 500);
    let mut replay = stream::connect(&w.url, &w.token).await;
    stream::subscribe(&mut replay, json!({"after":at,"filter":filter})).await;
    assert_eq!(stream::events(&mut replay, 5).await, events);
    // A second read must produce exactly another five, never the rejected five.
    assert_eq!(
        w.execute("component", component, "device.read", json!({}))
            .await["status"],
        "succeeded"
    );
    let next = stream::events(&mut socket, 5).await;
    assert_eq!(
        next.iter()
            .map(|e| e["data"]["parameters"]["action"].as_str().unwrap())
            .collect::<Vec<_>>(),
        actions
    );
    assert_ne!(next[0]["cursor"], events[0]["cursor"]);
}

/// The emulator's audit: the sequence number of each fixture round it sent and the Default
/// Responses it received, one JSON object per line. The emulator appends while the test reads, so
/// a last line without its newline is still being written and is not a record yet.
fn audit_records(audit: &std::path::Path) -> (Vec<u8>, Vec<Value>) {
    let text = std::fs::read_to_string(audit).unwrap_or_default();
    let complete = text.rfind('\n').map_or("", |end| &text[..end]);
    let (rounds, responses): (Vec<Value>, Vec<Value>) = complete
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .partition(|record| record["round"].is_u64());
    let rounds = rounds
        .iter()
        .map(|record| record["round"].as_u64().unwrap() as u8)
        .collect();
    (rounds, responses)
}

/// The sequence number of the round after the first `before`. A round is recorded before its
/// frames leave, so the round of a read that has been answered is there.
fn round(audit: &std::path::Path, before: usize) -> u8 {
    let (rounds, _) = audit_records(audit);
    *rounds.get(before).expect("the read sends a fixture round")
}

/// The Default Responses to one round's frames and to its trailing Default Response, which gets
/// none.
fn replies(audit: &std::path::Path, round: u8) -> Vec<Value> {
    let (_, mut responses) = audit_records(audit);
    responses.retain(|response| {
        let bytes = response["bytes"].as_array().unwrap();
        let manufacturer_specific = bytes[0].as_u64().unwrap() & 4 != 0;
        let sequence = bytes[if manufacturer_specific { 3 } else { 1 }].as_u64();
        sequence == Some(round.into()) || sequence == Some(u64::from(round) + 1)
    });
    responses
}

/// Waits until a round has its Default Responses, bounded by a reply's 5 s turn deadline.
async fn answered(audit: &std::path::Path, round: u8, count: usize) {
    for _ in 0..250 {
        if replies(audit, round).len() >= count {
            return;
        }
        tokio::time::sleep(Wait::from_millis(20)).await;
    }
    panic!(
        "{} of {count} Default Responses to the round {round}",
        replies(audit, round).len()
    );
}
