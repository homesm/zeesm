/// A new emulator audit of Basic reads and its path argument.
fn read_audit() -> (tempfile::NamedTempFile, String) {
    let audit = tempfile::NamedTempFile::new().unwrap();
    let path = audit.path().to_str().unwrap().to_owned();
    (audit, path)
}
/// The Basic reads the emulated device received: attribute identifiers (hex) and whether it
/// answered.
fn basic_reads(audit: &tempfile::NamedTempFile) -> Vec<String> {
    std::fs::read_to_string(audit.path())
        .unwrap()
        .lines()
        .map(String::from)
        .collect()
}
async fn interview_descriptor(w: &World, id: &str) -> Value {
    w.get(&format!("/api/v1/resources/{id}/interview")).await["descriptor"].clone()
}

#[tokio::test]
async fn a_device_that_does_not_fragment_is_identified_by_reads_that_fit_one_frame() {
    // KAJPLATS-like strings: the five identity attributes in one answer take 85 bytes, over the
    // 82 an EmberZNet device sends in one network-secured frame, and the device then sends
    // nothing. The two reads take 54 and 34 bytes.
    let (audit, path) = read_audit();
    let w = World::start_with(
        false,
        &["--identity", "long", "--frame-room", "82", "--read-audit", &path],
        false,
    )
    .await;
    let joined = first_resource(&w, "complete").await;
    let id = joined["id"].as_str().unwrap().to_owned();
    assert_eq!(joined["manufacturer"], "zeesm lighting");
    assert_eq!(joined["model"], "ZNP E27 globe light 470lm A");
    let descriptor = interview_descriptor(&w, &id).await;
    assert_eq!(descriptor["firmware"], "1.0.0021");
    assert_eq!(descriptor["identity_bytes"]["6"], json!(b"20230504".to_vec()));
    assert_eq!(
        descriptor["interview_attributes"],
        json!([{"endpoint":1,"cluster":0,"attribute":1,"data_type":0x20,"value":0x21}])
    );
    // The pairing interview: both reads answered, nothing read twice.
    let groups = ["0004 0005 answered", "4000 0001 0006 answered"];
    assert_eq!(basic_reads(&audit), groups);
    // An explicit interview reads the same two groups.
    let current = w.get(&format!("/api/v1/resources/{id}")).await;
    let done = reinterview(&w, &current).await;
    assert_eq!(done["status"], "succeeded", "{done}");
    assert_eq!(done["result"]["descriptor"]["model"], "ZNP E27 globe light 470lm A");
    assert_eq!(done["result"]["descriptor"]["firmware"], "1.0.0021");
    assert_eq!(basic_reads(&audit), [groups, groups].concat());
    let after = w.get(&format!("/api/v1/resources/{id}")).await;
    assert_eq!(after["interview"], "complete");
    assert_eq!(after["manufacturer"], "zeesm lighting");
}

#[tokio::test]
async fn a_read_whose_answer_exceeds_the_device_frame_is_repeated_one_attribute_at_a_time() {
    // Manufacturer and model at their 32-character maximum answer in 77 bytes, over the 74 a
    // device sends in one frame whose network header also carries its IEEE address.
    let (audit, path) = read_audit();
    let w = World::start_with(
        false,
        &["--identity", "maximum", "--frame-room", "74", "--read-audit", &path],
        false,
    )
    .await;
    let joined = first_resource(&w, "complete").await;
    let id = joined["id"].as_str().unwrap().to_owned();
    assert_eq!(joined["manufacturer"], "zeesm emulated manufacturer name");
    assert_eq!(joined["model"], "ZNP model identifier of 32 chars");
    let descriptor = interview_descriptor(&w, &id).await;
    assert_eq!(descriptor["firmware"], "1.2.3-build.4567");
    assert_eq!(
        descriptor["identity_bytes"]["6"],
        json!(b"20261001-0042-AB".to_vec())
    );
    assert_eq!(
        basic_reads(&audit),
        [
            "0004 0005 unanswered",
            "0004 answered",
            "0005 answered",
            "4000 0001 0006 answered"
        ]
    );
}

#[tokio::test]
async fn versions_a_device_leaves_unanswered_stay_unknown() {
    let (audit, path) = read_audit();
    let w = World::start_with(false, &["--drop-version-reads", "--read-audit", &path], false).await;
    let joined = first_resource(&w, "complete").await;
    let id = joined["id"].as_str().unwrap().to_owned();
    assert_eq!(joined["manufacturer"], "zeesm protocol fixture");
    assert_eq!(joined["model"], "ZNP two-channel relay");
    let descriptor = interview_descriptor(&w, &id).await;
    assert!(descriptor["firmware"].is_null(), "{descriptor}");
    let kept: Vec<&String> = descriptor["identity_bytes"]
        .as_object()
        .unwrap()
        .keys()
        .collect();
    assert_eq!(kept, ["4", "5"]);
    assert_eq!(descriptor["interview_attributes"], json!([]));
    // The versions read, then its first attribute alone: a device that leaves a one-attribute
    // read unanswered is not asked for the others.
    assert_eq!(
        basic_reads(&audit),
        [
            "0004 0005 answered",
            "4000 0001 0006 unanswered",
            "4000 unanswered"
        ]
    );
}
