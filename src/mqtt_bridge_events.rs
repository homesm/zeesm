//! Zigbee2MQTT-style `bridge/event` announcements and firmware versions derived from the
//! shared change stream: inventory changes and operation outcomes, never extra radio work.
use super::*;

/// Interview operations whose start is announced at once; more start without an
/// announcement until one finishes.
const INTERVIEWS: usize = 64;

fn device(resource: &Value) -> Value {
    let ieee = &resource["external_ids"]["ieee"];
    json!({"friendly_name":ieee,"ieee_address":ieee})
}
fn interview(resource: &Value, status: &str) -> Value {
    let mut data = device(resource);
    data["status"] = json!(status);
    if status == "successful" {
        data["supported"] = json!(
            resource["components"]
                .as_array()
                .is_some_and(|c| !c.is_empty())
        );
        let reduced = payload::resource(resource.clone());
        data["definition"] = json!({"model":resource["model"],"vendor":resource["manufacturer"],
            "description":resource["name"],"exposes":crate::mqtt_model::exposes(&reduced, &Value::Null)});
    }
    json!({"type":"device_interview","data":data})
}
/// Announcements of one inventory change: a new device joined and was interviewed, a device
/// left, or a device that had left announced itself again. A new record joined when the gateway
/// recorded its join (`joined_at`); one it only learned of (restored, loaded, imported or read
/// from the radio) did not.
pub(super) fn resource(previous: Option<&Value>, next: &Value) -> Vec<Value> {
    if next["external_ids"]["ieee"].as_str().is_none() {
        return vec![];
    }
    match previous {
        None if next["left_at"].is_null() && next["joined_at"].is_string() => {
            let mut out = vec![json!({"type":"device_joined","data":device(next)})];
            out.push(interview(
                next,
                if next["interview"] == "failed" {
                    "failed"
                } else {
                    "successful"
                },
            ));
            out
        }
        None => vec![],
        Some(previous) if previous["left_at"].is_null() && !next["left_at"].is_null() => {
            vec![json!({"type":"device_leave","data":device(next)})]
        }
        Some(previous) if !previous["left_at"].is_null() && next["left_at"].is_null() => {
            vec![json!({"type":"device_announce","data":device(next)})]
        }
        Some(_) => vec![],
    }
}
/// A known device that came back on the air: an announcement, with or without a new address,
/// is Zigbee2MQTT's `device_announce`; the trust center giving it the network key again is
/// its `device_joined`. A secured rejoin has no Zigbee2MQTT event.
pub(super) fn rejoined(resource: &Value, kind: &Value) -> Option<Value> {
    let kind = match kind.as_str()? {
        "announce" | "new_address" => "device_announce",
        "trust_center_rejoin" => "device_joined",
        _ => return None,
    };
    Some(json!({"type":kind,"data":device(resource)}))
}
/// A device removed from the gateway's records.
pub(super) fn removed(resource: &Value) -> Value {
    json!({"type":"device_leave","data":device(resource)})
}
/// Explicit interviews: started when the operation is admitted, then its outcome.
pub(super) fn interview_operation(cache: &mut Cache, op: &Value) -> Vec<Value> {
    if op["action"] != "device.interview" {
        return vec![];
    }
    let Some(id) = op["operation_id"]
        .as_str()
        .and_then(|id| id.parse::<Uuid>().ok())
    else {
        return vec![];
    };
    let Some(resource) = cache
        .resources
        .iter()
        .find(|r| r["id"] == op["target"]["id"])
    else {
        return vec![];
    };
    match op["status"].as_str() {
        Some("queued" | "running") => {
            if cache.interviews.len() >= INTERVIEWS || cache.interviews.contains_key(&id) {
                return vec![];
            }
            let device = resource["id"].as_str().unwrap_or("").to_owned();
            cache.interviews.insert(id, device);
            vec![interview(resource, "started")]
        }
        Some(status) => {
            cache.interviews.remove(&id);
            vec![interview(
                resource,
                if status == "succeeded" {
                    "successful"
                } else {
                    "failed"
                },
            )]
        }
        None => vec![],
    }
}
fn index_of(cache: &Cache, resource: &Value) -> Option<usize> {
    cache.resources.iter().position(|r| r["id"] == *resource)
}
/// Firmware versions from OTA operations: a check's running and offered versions, an
/// update's progress and result. Returns the devices whose state changed.
pub(super) fn firmware(cache: &mut Cache, op: &Value) -> Vec<usize> {
    let status = op["status"].as_str().unwrap_or("");
    let result = &op["result"];
    let mut changed = vec![];
    let mut set = |cache: &mut Cache, resource: &Value, update: Value| {
        let Some(id) = resource.as_str() else {
            return;
        };
        let Some(index) = index_of(cache, resource) else {
            return;
        };
        let entry = cache.ota.entry(id.to_owned()).or_insert_with(|| json!({}));
        if let (Value::Object(entry), Value::Object(update)) = (entry, update) {
            entry.extend(update);
        }
        changed.push(index);
    };
    match (op["action"].as_str(), status) {
        (Some("device.ota.check"), "succeeded") => {
            let installed = &result["current"]["file_version"];
            let update = match result["status"].as_str() {
                Some("update_available") => json!({"installed":installed,
                    "latest":result["image"]["file_version"],"state":"available"}),
                Some("up_to_date") => {
                    json!({"installed":installed,"latest":installed,"state":"idle"})
                }
                _ => return changed,
            };
            set(cache, &result["resource_id"], update);
        }
        (Some("network.ota.check"), "succeeded") => {
            for update in result["updates"].as_array().into_iter().flatten() {
                set(
                    cache,
                    &update["resource_id"],
                    json!({"installed":update["from"],"latest":update["to"],"state":"available"}),
                );
            }
        }
        (Some("device.ota.schedule"), "succeeded") => {
            let schedule = &result["schedule"];
            set(
                cache,
                &schedule["resource_id"],
                json!({"installed":schedule["from_file_version"],
                    "latest":schedule["image"]["file_version"],"state":"scheduled"}),
            );
        }
        (Some("device.ota.unschedule"), "succeeded") if result["removed"] == true => {
            let id = result["resource_id"].as_str().unwrap_or("");
            let state = match cache.ota.get(id) {
                Some(e) if !e["latest"].is_null() && e["latest"] != e["installed"] => "available",
                _ => "idle",
            };
            set(cache, &result["resource_id"], json!({"state":state}));
        }
        (Some("device.ota.update"), "queued" | "running") => {
            set(cache, &op["target"]["id"], json!({"state":"updating"}));
        }
        (Some("device.ota.update"), "succeeded") if result["file_version"].is_u64() => {
            let version = &result["file_version"];
            set(
                cache,
                &op["target"]["id"],
                json!({"installed":version,"latest":version,"state":"idle"}),
            );
        }
        (Some("device.ota.update"), _) => {
            let id = op["target"]["id"].as_str().unwrap_or("");
            let state = match cache.ota.get(id) {
                Some(e) if !e["latest"].is_null() && e["latest"] != e["installed"] => "available",
                _ => "idle",
            };
            set(cache, &op["target"]["id"], json!({"state":state}));
        }
        _ => {}
    }
    changed
}
/// The `update` state field of a device with an OTA client whose versions are known.
pub(super) fn update_state(entry: &Value) -> Value {
    json!({"state":entry["state"].as_str().unwrap_or("idle"),
        "installed_version":entry["installed"],"latest_version":entry["latest"]})
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resource(left: Value, interview: &str) -> Value {
        json!({"id":"r1","network_id":"n","name":"Lamp","model":"L1","manufacturer":"Acme","interview":interview,
            "left_at":left,"joined_at":"2026-10-11T00:00:00Z","external_ids":{"ieee":"0x00124b0000000001"},
            "components":[{"id":"c1","endpoint":1,"capabilities":[{"id":"zeesm.switch"}]}]})
    }

    #[test]
    fn inventory_changes_announce_joins_leaves_and_returns() {
        let joined = resource(Value::Null, "complete");
        let events = super::resource(None, &joined);
        assert_eq!(
            events[0],
            json!({"type":"device_joined","data":{"friendly_name":"0x00124b0000000001","ieee_address":"0x00124b0000000001"}})
        );
        assert_eq!(events[1]["data"]["status"], "successful");
        assert_eq!(events[1]["data"]["supported"], true);
        assert_eq!(events[1]["data"]["definition"]["model"], "L1");
        let failed = super::resource(None, &resource(Value::Null, "failed"));
        assert_eq!(failed[1]["data"]["status"], "failed");
        assert!(failed[1]["data"].get("definition").is_none());
        // A record the gateway learned of without its join (from the radio's own table at
        // start, an import) did not join.
        let mut learned = joined.clone();
        learned.as_object_mut().unwrap().remove("joined_at");
        assert!(super::resource(None, &learned).is_empty());
        let left = resource(json!("2026-10-12T00:00:00Z"), "complete");
        assert_eq!(
            super::resource(Some(&joined), &left)[0]["type"],
            "device_leave"
        );
        assert_eq!(
            super::resource(Some(&left), &joined)[0]["type"],
            "device_announce"
        );
        // A rename or any other change announces nothing.
        assert!(super::resource(Some(&joined), &joined).is_empty());
    }

    #[test]
    fn rejoins_of_present_devices_follow_zigbee2mqtt_event_names() {
        let device = resource(Value::Null, "complete");
        let data =
            json!({"friendly_name":"0x00124b0000000001","ieee_address":"0x00124b0000000001"});
        for (kind, event) in [
            ("announce", Some("device_announce")),
            ("new_address", Some("device_announce")),
            ("trust_center_rejoin", Some("device_joined")),
            ("secured_rejoin", None),
        ] {
            assert_eq!(
                rejoined(&device, &json!(kind)),
                event.map(|event| json!({"type":event,"data":data})),
                "{kind}"
            );
        }
        assert_eq!(rejoined(&device, &json!("unknown")), None);
        assert_eq!(rejoined(&device, &Value::Null), None);
    }
    #[test]
    fn firmware_versions_follow_checks_and_updates() {
        let mut cache = Cache::new(Uuid::nil());
        cache.resources = vec![json!({"id":"r1"})];
        let check = json!({"action":"device.ota.check","status":"succeeded","result":{"resource_id":"r1",
            "current":{"file_version":16777216u32},"status":"update_available","image":{"file_version":16777217u32}}});
        assert_eq!(firmware(&mut cache, &check), vec![0]);
        assert_eq!(
            update_state(&cache.ota["r1"]),
            json!({"state":"available","installed_version":16777216u32,"latest_version":16777217u32})
        );
        let running = json!({"action":"device.ota.update","status":"running","target":{"id":"r1"}});
        firmware(&mut cache, &running);
        assert_eq!(update_state(&cache.ota["r1"])["state"], "updating");
        // A failed update returns to the offered version.
        let failed = json!({"action":"device.ota.update","status":"failed","target":{"id":"r1"},"result":null});
        firmware(&mut cache, &failed);
        assert_eq!(update_state(&cache.ota["r1"])["state"], "available");
        let done = json!({"action":"device.ota.update","status":"succeeded","target":{"id":"r1"},
            "result":{"file_version":16777217u32}});
        firmware(&mut cache, &done);
        assert_eq!(
            update_state(&cache.ota["r1"]),
            json!({"state":"idle","installed_version":16777217u32,"latest_version":16777217u32})
        );
        // Unknown devices and unrelated operations change nothing.
        let other = json!({"action":"device.ota.check","status":"succeeded","result":{"resource_id":"r9","status":"up_to_date"}});
        assert!(firmware(&mut cache, &other).is_empty());
    }
}
