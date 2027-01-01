// A known device coming back on the air after the gateway restarted: its announcement at the
// address it had, or the trust center's report of a secured or Trust Center rejoin, marks it
// online and is recorded with its kind; no interview operation is started for it.
use super::*;

async fn last_rejoin(w: &World, id: &str) -> Value {
    for _ in 0..100 {
        let signal = w.get(&format!("/api/v1/resources/{id}/signal")).await;
        if !signal["last_rejoin"].is_null() {
            return signal;
        }
        tokio::time::sleep(Wait::from_millis(100)).await;
    }
    panic!("no rejoin was recorded for {id}");
}

#[tokio::test]
async fn native_ezsp_records_how_a_known_device_came_back() {
    for (emulated, kind) in [
        ("announce", "announce"),
        ("secured", "secured_rejoin"),
        ("trust-center", "trust_center_rejoin"),
    ] {
        let mut w = World::start_extra(false, &["--rejoin", emulated]).await;
        let resources = w.get("/api/v1/resources").await;
        let id = resources["items"][0]["id"].as_str().unwrap().to_owned();
        // The first announcement was the device's join: no rejoin yet.
        let joined = w.get(&format!("/api/v1/resources/{id}/signal")).await;
        assert_eq!(joined["last_rejoin"], Value::Null, "{joined}");
        let started = chrono::Utc::now();
        w.restart().await;
        let signal = last_rejoin(&w, &id).await;
        assert_eq!(signal["last_rejoin"]["kind"], kind, "{emulated}: {signal}");
        let at =
            chrono::DateTime::parse_from_rfc3339(signal["last_rejoin"]["at"].as_str().unwrap())
                .unwrap();
        assert!(at >= started - chrono::Duration::seconds(1), "{signal}");
        // The device follows the gateway's rule for a mains device.
        assert_eq!(
            signal["availability"],
            json!({"tracked":true,"timeout_seconds":600,"ping":true,"battery":false,"own_settings":false}),
            "{signal}"
        );
        let device = w.get(&format!("/api/v1/resources/{id}")).await;
        assert_eq!(device["availability"], "online", "{device}");
        assert_eq!(device["left_at"], Value::Null, "{device}");
        // A device that kept its address is not interviewed again as a join, and its values
        // are not read by themselves.
        let operations = w.get("/api/v1/operations?limit=250").await;
        assert!(
            !operations["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|o| o["action"] == "device.interview" || o["action"] == "device.refresh"),
            "{emulated}: {operations}"
        );
        // Asked, its values are read again: every interviewed cluster with values, once.
        let refreshed = w
            .execute("resource", &id, "device.refresh", json!({}))
            .await;
        assert_eq!(refreshed["status"], "succeeded", "{emulated}: {refreshed}");
        let (reads, answered) = (
            refreshed["result"]["reads"].as_u64().unwrap_or(0),
            refreshed["result"]["answered"].as_u64().unwrap_or(0),
        );
        assert!(reads >= 1 && answered >= 1, "{emulated}: {refreshed}");
        // The answers reach the device's values as reports.
        let asked = chrono::DateTime::parse_from_rfc3339(refreshed["created_at"].as_str().unwrap())
            .unwrap();
        let fresh = |state: &Value| {
            state["items"].as_array().into_iter().flatten().any(|item| {
                item["observation"]["observed_at"]
                    .as_str()
                    .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
                    .is_some_and(|at| at >= asked)
            })
        };
        let mut state = w.get(&format!("/api/v1/resources/{id}/state")).await;
        for _ in 0..50 {
            if fresh(&state) {
                break;
            }
            tokio::time::sleep(Wait::from_millis(100)).await;
            state = w.get(&format!("/api/v1/resources/{id}/state")).await;
        }
        assert!(fresh(&state), "{emulated}: {state}");
    }
}

/// Yandex switches are interviewed again at every announcement, although they kept their
/// address (yandex.ts `reinterview`); the protocol fixture's own device is not.
#[tokio::test]
async fn native_ezsp_yandex_switch_is_interviewed_again_when_it_announces() {
    let mut w = World::prepared(
        false,
        &[
            "--rejoin",
            "announce",
            "--device-identity",
            "Yandex:YNDX-00531",
        ],
        "ezsp",
    )
    .await;
    w.restart_interviewed().await;
    let id = w.get("/api/v1/resources").await["items"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let device = w.get(&format!("/api/v1/resources/{id}")).await;
    assert_eq!(device["model"], "YNDX-00531", "{device}");
    w.restart_interviewed().await;
    let signal = last_rejoin(&w, &id).await;
    assert_eq!(signal["last_rejoin"]["kind"], "announce", "{signal}");
    let mut interviews = vec![];
    for _ in 0..100 {
        let operations = w.get("/api/v1/operations?limit=250").await;
        interviews = operations["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|o| o["action"] == "device.interview" && o["target"]["id"] == id.as_str())
            .cloned()
            .collect::<Vec<_>>();
        if interviews.iter().any(|o| o["status"] == "succeeded") {
            break;
        }
        tokio::time::sleep(Wait::from_millis(100)).await;
    }
    assert_eq!(interviews.len(), 1, "{interviews:?}");
    assert_eq!(interviews[0]["status"], "succeeded", "{interviews:?}");
}

/// A device that reset itself when it left is reconciled after its return interview: its
/// group membership, binding and stored scene are read, found missing and put back on the
/// EmberZNet wire, each confirmed by readback.
#[tokio::test]
async fn native_ezsp_device_that_returns_after_a_reset_gets_its_records_back() {
    let w = World::start_extra(
        false,
        &[
            "--return-after-leave",
            "--reset-on-leave",
            "--standard-capabilities",
        ],
    )
    .await;
    let r = w.get("/api/v1/resources").await["items"][0].clone();
    let id = r["id"].as_str().unwrap().to_owned();
    let output = component(&r, "output");
    let group = w
        .execute(
            "network",
            NETWORK,
            "group.create",
            json!({"name":"Returning","zigbee_group_id":121,"members":[output]}),
        )
        .await;
    assert_eq!(group["status"], "succeeded", "{group}");
    let group = group["result"]["group_id"].as_str().unwrap().to_owned();
    let binding = w
        .execute(
            "network",
            NETWORK,
            "binding.set",
            json!({"source":output,"cluster":6,"destination":{"kind":"network","id":NETWORK}}),
        )
        .await;
    assert_eq!(binding["status"], "succeeded", "{binding}");
    let binding = binding["result"]["binding_id"].as_str().unwrap().to_owned();
    let scene = w
        .execute(
            "network",
            NETWORK,
            "scene.store",
            json!({"name":"Back","execution":"device","group_id":group,"zigbee_scene_id":6,"values":[{"component_id":output,"values":{"on":true}}]}),
        )
        .await;
    assert_eq!(scene["status"], "succeeded", "{scene}");
    let scene = scene["result"]["scene_id"].as_str().unwrap().to_owned();
    // A reconciliation of a device that holds everything changes nothing.
    let checked = w
        .execute("resource", &id, "device.reconcile", json!({}))
        .await;
    assert_eq!(checked["status"], "succeeded", "{checked}");
    assert_eq!(checked["result"]["reapplied"], 0, "{checked}");
    let mut leave = request("resource", &id, "device.leave", json!({}));
    leave["expected_revision"] =
        w.get(&format!("/api/v1/resources/{id}")).await["revision"].clone();
    let accepted = w.submit(&leave).await;
    let left = w.complete(accepted["operation_id"].as_str().unwrap()).await;
    assert_eq!(left["status"], "succeeded", "{left}");
    let mut reconciled = Value::Null;
    for _ in 0..150 {
        let operations = w.get("/api/v1/operations?limit=250").await;
        let found = operations["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|o| o["action"] == "device.reconcile" && o["target"]["id"] == id.as_str())
            .find(|o| o["operation_id"] != checked["operation_id"])
            .cloned();
        if let Some(op) =
            found.filter(|o| !["queued", "running"].contains(&o["status"].as_str().unwrap()))
        {
            reconciled = op;
            break;
        }
        tokio::time::sleep(Wait::from_millis(100)).await;
    }
    assert_eq!(reconciled["status"], "succeeded", "{reconciled}");
    for (kind, record) in [("group", &group), ("binding", &binding), ("scene", &scene)] {
        let outcome = reconciled["outcomes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|o| o["kind"] == kind && o["id"] == record.as_str())
            .unwrap_or_else(|| panic!("no {kind} in {reconciled}"));
        assert_eq!(outcome["status"], "reapplied", "{kind}: {reconciled}");
    }
    // The device itself confirms the membership and the stored scene again.
    let read = w.execute("group", &group, "group.read", json!({})).await;
    assert_eq!(read["status"], "succeeded", "{read}");
    let read = w.execute("scene", &scene, "scene.read", json!({})).await;
    assert_eq!(read["status"], "succeeded", "{read}");
}

#[tokio::test]
async fn native_ezsp_device_that_left_and_announces_again_returns_through_its_join_interview() {
    // The NCP reports no leave, so the session still holds the device at its address when it
    // announces itself there again: the gateway asks for the join interview itself.
    let w = World::start_extra(false, &["--return-after-leave"]).await;
    let resources = w.get("/api/v1/resources").await;
    let device = &resources["items"][0];
    let id = device["id"].as_str().unwrap().to_owned();
    let name = device["name"].clone();
    let mut leave = request("resource", &id, "device.leave", json!({}));
    leave["expected_revision"] = device["revision"].clone();
    let accepted = w.submit(&leave).await;
    let left = w.complete(accepted["operation_id"].as_str().unwrap()).await;
    assert_eq!(left["status"], "succeeded", "{left}");
    let mut returned = Value::Null;
    for _ in 0..100 {
        let current = w.get(&format!("/api/v1/resources/{id}")).await;
        let interviewed = w.get("/api/v1/operations?limit=250").await["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|o| o["action"] == "device.interview" && o["target"]["id"] == id.as_str())
            .cloned();
        if current["left_at"].is_null()
            && current["availability"] == "online"
            && interviewed
                .as_ref()
                .is_some_and(|o| o["status"] == "succeeded")
        {
            returned = json!({"device":current,"interview":interviewed});
            break;
        }
        tokio::time::sleep(Wait::from_millis(100)).await;
    }
    assert!(!returned.is_null(), "the device did not return");
    // Back with its record: same ID and name, interviewed at the gateway's own request, the
    // only interview of the device.
    assert_eq!(returned["device"]["name"], name, "{returned}");
    let interviews = w.get("/api/v1/operations?limit=250").await["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|o| o["action"] == "device.interview")
        .count();
    assert_eq!(interviews, 1, "{returned}");
    let signal = last_rejoin(&w, &id).await;
    assert_eq!(signal["last_rejoin"]["kind"], "announce", "{signal}");
}

/// The device's record once it is recorded as left at another time than `after`.
async fn left_after(w: &World, id: &str, after: Value) -> Value {
    for _ in 0..100 {
        let current = w.get(&format!("/api/v1/resources/{id}")).await;
        if current["left_at"].is_string() && current["left_at"] != after {
            return current;
        }
        tokio::time::sleep(Wait::from_millis(50)).await;
    }
    panic!("the device was not recorded as left again");
}

async fn permit_join(w: &World) {
    let opened = w
        .execute(
            "network",
            NETWORK,
            "network.permit_join",
            json!({"seconds": 60}),
        )
        .await;
    assert_eq!(opened["status"], "succeeded", "{opened}");
}

/// A device that leaves while it is interviewed has not returned when that interview ends,
/// whether it succeeds or fails: only an interview that begins after it left brings it back.
/// Here the device left, announced itself while the network permitted joining, and left again
/// while its join interview waited for its answer; that interview then fails, and the device
/// is back only through the join interview of its next announcement.
#[tokio::test]
async fn native_ezsp_device_that_leaves_during_its_interview_is_back_only_once_it_joins_again() {
    let files = tempfile::tempdir().unwrap();
    let (leave, hold) = (files.path().join("leave"), files.path().join("hold"));
    let w = World::start_extra(
        false,
        &[
            "--leave-file",
            leave.to_str().unwrap(),
            "--return-when-permitted",
            "--hold-interview",
            hold.to_str().unwrap(),
        ],
    )
    .await;
    let resources = w.get("/api/v1/resources").await;
    let id = resources["items"][0]["id"].as_str().unwrap().to_owned();
    // It leaves.
    std::fs::write(&leave, b"").unwrap();
    let first = left_after(&w, &id, Value::Null).await;
    // It announces itself while the network permits joining; its join interview begins and
    // waits for the answer to its endpoint request.
    std::fs::write(&hold, b"").unwrap();
    permit_join(&w).await;
    for _ in 0..100 {
        if std::fs::read(&hold).unwrap_or_default() == b"held" {
            break;
        }
        tokio::time::sleep(Wait::from_millis(50)).await;
    }
    assert_eq!(std::fs::read(&hold).unwrap(), b"held");
    // It leaves again meanwhile: the time of that leave is kept.
    std::fs::write(&leave, b"").unwrap();
    let second = left_after(&w, &id, first["left_at"].clone()).await;
    // The interview goes on and fails, since the radio no longer knows the device's address:
    // it began before the device left, which stays away.
    std::fs::remove_file(&hold).unwrap();
    for _ in 0..20 {
        let current = w.get(&format!("/api/v1/resources/{id}")).await;
        assert_eq!(current["left_at"], second["left_at"], "{current}");
        assert_eq!(current["availability"], "unavailable", "{current}");
        tokio::time::sleep(Wait::from_millis(50)).await;
    }
    // Its next announcement brings it back, through the join interview that follows.
    let asked = chrono::Utc::now();
    permit_join(&w).await;
    let mut back = Value::Null;
    for _ in 0..200 {
        back = w.get(&format!("/api/v1/resources/{id}")).await;
        if back["left_at"].is_null() && back["availability"] == "online" {
            break;
        }
        tokio::time::sleep(Wait::from_millis(50)).await;
    }
    assert!(back["left_at"].is_null(), "{back}");
    assert_eq!(back["availability"], "online", "{back}");
    let joined = chrono::DateTime::parse_from_rfc3339(back["joined_at"].as_str().unwrap()).unwrap();
    assert!(joined > asked, "{second} {back}");
}
