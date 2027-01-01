//! Firmware updates of the module's devices, on zeesm's OTA (`docs/homesm-module.md`,
//! "Firmware updates"): what each device's `firmware` says, read from zeesm's checks
//! (`device.ota.check`, `network.ota.check`) and updates (`device.ota.update`, started by
//! `device.ota.schedule`), and how an update's record reads as HomeSM's operation. zeesm
//! downloads, checks and sends the image; the module only names the check that found it.

use homesm_protocol::{
    Firmware, FirmwareUpdate, FirmwareUpdating, MAX_FIRMWARE_DURATION_S, MAX_FIRMWARE_NOTES_URL,
    OpState, Operation,
};
use serde_json::Value;
use uuid::Uuid;

/// The folder in the module's data folder whose OTA files a check offers, beside zeesm's
/// configured update sources.
pub const FOLDER: &str = "firmware";

/// An update a check found.
#[derive(Clone, Debug, PartialEq)]
pub struct Offer {
    pub version: u32,
    pub size: Option<u64>,
    /// The maker's page about it, an `https://` address.
    pub notes_url: Option<String>,
    /// The single-device check that found it, which an install names. An offer a network
    /// check found has none: its device is looked up again before it is installed.
    pub check: Option<Uuid>,
}

/// What the module knows of a device's firmware.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Known {
    /// The image file version the device runs, from a check or an update.
    pub installed: Option<u32>,
    pub offer: Option<Offer>,
    /// When a check last looked the device up, milliseconds since 1970.
    pub checked_at: Option<i64>,
    /// The update that runs: HomeSM's operation and the version it installs.
    pub updating: Option<(String, u32)>,
}

/// A version as zeesm's OTA identity holds it, as HomeSM names it: `0x` and eight hex digits.
pub fn version(v: u32) -> String {
    format!("0x{v:08x}")
}

/// A version in that form (either case).
pub fn parse(text: &str) -> Option<u32> {
    let hex = text
        .strip_prefix("0x")
        .or_else(|| text.strip_prefix("0X"))?;
    if hex.len() != 8 {
        return None;
    }
    u32::from_str_radix(hex, 16).ok()
}

/// The `firmware` of a device that takes updates: `sleepy` for an end device that sleeps, which
/// fetches an update when it wakes; `mains` for one on mains power, which must stay powered.
/// An offer the device runs already, or an older one, is left out.
pub fn report(known: Option<&Known>, sleepy: bool, mains: bool) -> Firmware {
    let Some(known) = known else {
        return Firmware::new();
    };
    let update = known
        .offer
        .as_ref()
        .filter(|o| known.installed.is_none_or(|i| o.version > i))
        .map(|o| {
            FirmwareUpdate::new(version(o.version))
                .size(o.size)
                .notes_url(o.notes_url.clone())
                .duration_s(o.size.map(duration))
                .sleepy(sleepy)
                .keep_powered(mains)
        });
    Firmware::new()
        .installed(known.installed.map(version))
        .update(update)
        .checked_at(known.checked_at)
        .updating(
            known
                .updating
                .as_ref()
                .map(|(op, v)| FirmwareUpdating::new(op, version(*v))),
        )
}

/// About how long an update of `size` bytes takes: its transfer at zeesm's block rate.
fn duration(size: u64) -> u32 {
    let seconds = crate::ota::transfer_seconds(size).min(u64::from(MAX_FIRMWARE_DURATION_S));
    u32::try_from(seconds).unwrap_or(MAX_FIRMWARE_DURATION_S)
}

/// What a check found for one device.
#[derive(Clone, Debug, PartialEq)]
pub enum Found {
    Update(Offer),
    /// It runs the newest version listed, or a newer one.
    Current,
    /// The check could not tell (no source lists it, it did not answer).
    Unknown,
}

/// A `device.ota.check` result (`check` its operation): the version the device runs, and what
/// was found.
pub fn device_check(result: &Value, check: Uuid) -> (Option<u32>, Found) {
    let installed = file_version(&result["current"]["file_version"]);
    let image = &result["image"];
    let found = match result["status"].as_str() {
        Some("update_available") => match file_version(&image["file_version"]) {
            Some(version) => Found::Update(Offer {
                version,
                size: image["size"].as_u64(),
                notes_url: notes(&image["release_notes_url"]),
                check: Some(check),
            }),
            None => Found::Unknown,
        },
        Some("up_to_date") => Found::Current,
        _ => Found::Unknown,
    };
    (installed, found)
}

/// What a `network.ota.check` found: each device it found an update for, with the version it
/// runs; how many devices it looked up and found updates for; whether it could tell for every
/// device (none `unknown`), so that a device it does not list runs the newest version.
#[derive(Debug, Default, PartialEq)]
pub struct NetworkFound {
    pub updates: Vec<(Uuid, Option<u32>, Offer)>,
    pub checked: u64,
    pub found: u64,
    pub complete: bool,
}

pub fn network_check(result: &Value) -> NetworkFound {
    let updates = result["updates"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|u| {
            let resource = u["resource_id"].as_str()?.parse::<Uuid>().ok()?;
            let offer = Offer {
                version: file_version(&u["to"])?,
                size: u["size"].as_u64(),
                notes_url: None,
                check: None,
            };
            Some((resource, file_version(&u["from"]), offer))
        })
        .collect();
    NetworkFound {
        updates,
        checked: result["checked"].as_u64().unwrap_or(0),
        found: result["update_available"].as_u64().unwrap_or(0),
        complete: result["unknown"].as_u64() == Some(0) && result["updates_truncated"] != true,
    }
}

/// Why a check found nothing it could rely on: no update source could be read. A check that
/// read at least one source has none.
pub fn sources_failed(result: &Value) -> Option<String> {
    let sources = result["sources"].as_array()?;
    if sources.iter().any(|s| s["status"] == "checked") {
        return None;
    }
    Some(
        sources
            .iter()
            .find_map(|s| s["reason"]["message"].as_str())
            .unwrap_or("No update source could be read.")
            .to_owned(),
    )
}

fn file_version(v: &Value) -> Option<u32> {
    v.as_u64().and_then(|v| u32::try_from(v).ok())
}

fn notes(v: &Value) -> Option<String> {
    v.as_str()
        .filter(|u| u.starts_with("https://") && u.chars().count() <= MAX_FIRMWARE_NOTES_URL)
        .map(str::to_owned)
}

/// How an update that has not ended reads from zeesm's record of it: `queued` while a device
/// that sleeps has not asked for the image yet, `running` with the transfer's per cent, and 100
/// while the device installs it and restarts. The per cent is whole.
pub fn running(op: &str, record: &Value, sleepy: bool) -> Operation {
    let progress = &record["progress"];
    match progress["stage"].as_str() {
        Some("transferring") => {
            let total = progress["total"]
                .as_f64()
                .filter(|t| *t > 0.0)
                .unwrap_or(1000.0);
            let done = progress["completed"].as_f64().unwrap_or(0.0);
            Operation::new(op, OpState::Running).progress((done / total * 100.0).floor().min(99.0))
        }
        Some("confirming_version") => Operation::new(op, OpState::Running)
            .progress(100.0)
            .evidence("The device installs the update and restarts."),
        _ if sleepy => Operation::new(op, OpState::Queued)
            .evidence("Waiting for the device to wake up; it fetches the update then."),
        _ => Operation::new(op, OpState::Running).progress(0.0),
    }
}

/// Whether the device installs the update already: it can no longer be stopped.
pub fn installing(record: &Value) -> bool {
    record["progress"]["stage"] == "confirming_version"
}

/// How an update that ended reads, from zeesm's final record of it.
pub fn ended(op: &str, record: &Value) -> Operation {
    let error = || {
        record["error"]["message"]
            .as_str()
            .unwrap_or("The device did not take the update.")
            .to_owned()
    };
    match record["status"].as_str() {
        Some("succeeded") => {
            let now = file_version(&record["result"]["file_version"]).map(version);
            Operation::new(op, OpState::Done)
                .progress(100.0)
                .evidence(match now {
                    Some(v) => format!("The device runs firmware {v} now."),
                    None => "The device runs the new firmware now.".to_owned(),
                })
        }
        Some("cancelled") => Operation::new(op, OpState::Cancelled),
        // zeesm cannot tell how far the device got (the deadline came mid-transfer).
        Some("unknown") => Operation::new(op, OpState::Unknown).error(error()),
        _ => Operation::new(op, OpState::Failed).error(error()),
    }
}

/// The version a finished update put on the device.
pub fn updated_to(record: &Value) -> Option<u32> {
    (record["status"] == "succeeded")
        .then(|| file_version(&record["result"]["file_version"]))
        .flatten()
}

/// The re-interview zeesm starts after a finished update, which reads the device's new
/// software build.
pub fn reinterview(record: &Value) -> Option<Uuid> {
    record["result"]["reinterview"]["operation_id"]
        .as_str()?
        .parse()
        .ok()
}

/// The check a scheduled update installs, as zeesm's record of the update names it.
pub fn scheduled_check(record: &Value) -> Option<Uuid> {
    record["result"]["scheduled"]["check_id"]
        .as_str()?
        .parse()
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const CHECK: Uuid = Uuid::from_u128(7);
    const LAMP: &str = "6f4f4d43-0a4c-4d37-9d61-2f2d3e5c8a01";

    #[test]
    fn versions_read_and_write_as_eight_hex_digits() {
        assert_eq!(version(0x0100_0005), "0x01000005");
        assert_eq!(parse("0x01000005"), Some(0x0100_0005));
        assert_eq!(parse("0X2308763A"), Some(0x2308_763a));
        assert_eq!(parse("0x1000005"), None);
        assert_eq!(parse("01000005"), None);
        assert_eq!(parse("0x0100000g"), None);
    }

    #[test]
    fn a_device_check_gives_the_installed_version_and_the_offer_it_found() {
        let result = json!({"resource_id":LAMP,"status":"update_available",
            "current":{"manufacturer_code":4660,"image_type":22136,"file_version":0x0100_0000},
            "image":{"file_version":0x0100_0005,"size":556,"url":"file:///x/a.ota",
                "release_notes_url":"https://example.com/notes"}});
        assert_eq!(
            device_check(&result, CHECK),
            (
                Some(0x0100_0000),
                Found::Update(Offer {
                    version: 0x0100_0005,
                    size: Some(556),
                    notes_url: Some("https://example.com/notes".into()),
                    check: Some(CHECK),
                })
            )
        );
        // Release notes that are no https address are left out.
        let plain = json!({"status":"update_available",
            "image":{"file_version":9,"release_notes_url":"http://example.com"}});
        assert!(matches!(
            device_check(&plain, CHECK).1,
            Found::Update(Offer {
                notes_url: None,
                size: None,
                ..
            })
        ));
        assert_eq!(
            device_check(
                &json!({"status":"up_to_date","current":{"file_version":3}}),
                CHECK
            ),
            (Some(3), Found::Current)
        );
        assert_eq!(
            device_check(
                &json!({"status":"unknown","reason":{"code":"not_listed"}}),
                CHECK
            ),
            (None, Found::Unknown)
        );
    }

    #[test]
    fn a_network_check_lists_its_offers_and_whether_it_could_tell_for_every_device() {
        let result = json!({"checked":3,"up_to_date":2,"update_available":1,"unknown":0,
            "unknown_reasons":{},"updates_truncated":false,
            "updates":[{"resource_id":LAMP,"name":"Lamp","from":16,"to":32,"size":null}],
            "sources":[{"url":"file:///d/firmware/","status":"checked"}]});
        let found = network_check(&result);
        assert_eq!(
            found,
            NetworkFound {
                updates: vec![(
                    LAMP.parse().unwrap(),
                    Some(16),
                    Offer {
                        version: 32,
                        size: None,
                        notes_url: None,
                        check: None
                    }
                )],
                checked: 3,
                found: 1,
                complete: true,
            }
        );
        assert_eq!(sources_failed(&result), None);
        let unclear = json!({"checked":2,"unknown":1,"update_available":0,"updates":[],
            "sources":[{"url":"https://a","status":"failed","reason":{"code":"source_unreachable",
                "message":"The update source could not be reached."}}]});
        assert!(!network_check(&unclear).complete);
        assert_eq!(
            sources_failed(&unclear).as_deref(),
            Some("The update source could not be reached.")
        );
    }

    #[test]
    fn the_report_carries_what_is_installed_the_offer_and_the_update_that_runs() {
        let known = Known {
            installed: Some(0x0100_0000),
            offer: Some(Offer {
                version: 0x0100_0005,
                size: Some(240_000),
                notes_url: None,
                check: Some(CHECK),
            }),
            checked_at: Some(1_762_000_000_000),
            updating: Some(("op_fw_1".into(), 0x0100_0005)),
        };
        let v = serde_json::to_value(report(Some(&known), true, false)).unwrap();
        assert_eq!(
            v,
            json!({"installed":"0x01000000","checked_at":1_762_000_000_000i64,
                "update":{"version":"0x01000005","size":240_000,"duration_s":1000,"sleepy":true},
                "updating":{"op":"op_fw_1","version":"0x01000005"}})
        );
        let mains = serde_json::to_value(report(Some(&known), false, true)).unwrap();
        assert_eq!(mains["update"]["keep_powered"], true, "{mains}");
        assert!(mains["update"].get("sleepy").is_none(), "{mains}");
        // Once the device runs it, the offer is gone.
        let done = Known {
            installed: Some(0x0100_0005),
            updating: None,
            ..known
        };
        let v = serde_json::to_value(report(Some(&done), false, true)).unwrap();
        assert_eq!(
            v,
            json!({"installed":"0x01000005","checked_at":1_762_000_000_000i64})
        );
        // A device that takes updates and was never looked up.
        assert_eq!(
            serde_json::to_value(report(None, false, true)).unwrap(),
            json!({})
        );
    }

    #[test]
    fn an_update_reads_as_queued_running_and_its_end() {
        let at = |stage: &str, completed: u16| json!({"status":"running","progress":{"stage":stage,"completed":completed,"total":1000}});
        let state = |o: Operation| serde_json::to_value(o).unwrap();
        let waiting = state(running("op", &at("waiting_for_device", 0), true));
        assert_eq!(waiting["state"], "queued", "{waiting}");
        let awake = state(running("op", &at("waiting_for_device", 0), false));
        assert_eq!(
            (&awake["state"], &awake["progress"]),
            (&json!("running"), &json!(0.0))
        );
        let half = state(running("op", &at("transferring", 437), true));
        assert_eq!(
            (&half["state"], &half["progress"]),
            (&json!("running"), &json!(43.0))
        );
        let all = state(running("op", &at("transferring", 1000), false));
        assert_eq!(all["progress"], 99.0, "{all}");
        let installing_now = at("confirming_version", 0);
        assert!(installing(&installing_now));
        assert_eq!(
            state(running("op", &installing_now, false))["progress"],
            100.0
        );

        let finished = json!({"status":"succeeded","result":{"file_version":0x0100_0005,
            "reinterview":{"operation_id":"2b1c4b9e-6c2e-4d0f-9f53-7a6c1e0d2a11"}}});
        let done = state(ended("op", &finished));
        assert_eq!(
            (&done["state"], &done["evidence"]),
            (
                &json!("done"),
                &json!("The device runs firmware 0x01000005 now.")
            ),
            "{done}"
        );
        assert_eq!(updated_to(&finished), Some(0x0100_0005));
        assert!(reinterview(&finished).is_some());
        let refused = json!({"status":"failed","error":{"code":"device_rejected","message":"The device refused the image."}});
        let failed = state(ended("op", &refused));
        assert_eq!(
            (&failed["state"], &failed["error"]),
            (&json!("failed"), &json!("The device refused the image."))
        );
        assert_eq!(updated_to(&refused), None);
        let cut = json!({"status":"unknown","error":{"message":"The deadline came with 300 of 556 bytes sent."}});
        assert_eq!(state(ended("op", &cut))["state"], "unknown");
        let scheduled = json!({"result":{"scheduled":{"check_id":CHECK.to_string()}}});
        assert_eq!(scheduled_check(&scheduled), Some(CHECK));
    }
}
