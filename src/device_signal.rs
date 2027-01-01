//! Device reception and Identify. When a device was last heard and the last-hop reception
//! of its frames are runtime facts read on demand; one shared rating serves every
//! interface. Identify is a bounded standard command addressed to the device itself.
use crate::model::{ApiError, ApiResult};
use crate::radio::{Descriptor, Link};
use serde_json::{Value, json};
use uuid::Uuid;

/// Identify cluster; its Identify command (0x00) carries the identify time in seconds as
/// uint16, and 0 stops identifying.
pub const IDENTIFY: u16 = 0x0003;
/// Identify time when the caller gives none, in seconds.
pub const IDENTIFY_SECONDS: u64 = 10;
/// Longest identify time a caller may request, in seconds.
pub const IDENTIFY_SECONDS_MAX: u64 = 60;

/// Rating of the last hop: by LQI when the coordinator reports one, otherwise by RSSI.
/// LQI 199 and above is exceptional, 99 to 198 good, 10 to 98 fair and below 10 weak; RSSI
/// -65 dBm and above is good, -80 to -66 dBm fair and below -80 dBm weak.
pub fn quality(link: Link) -> &'static str {
    match (link.lqi, link.rssi) {
        (Some(lqi), _) if lqi >= 199 => "exceptional",
        (Some(lqi), _) if lqi >= 99 => "good",
        (Some(lqi), _) if lqi >= 10 => "fair",
        (Some(_), _) => "weak",
        (None, Some(rssi)) if rssi >= -65 => "good",
        (None, Some(rssi)) if rssi >= -80 => "fair",
        (None, Some(_)) => "weak",
        (None, None) => "unknown",
    }
}
/// Which values (LQI, RSSI) a coordinator backend can report with received frames at all.
/// deCONZ RSSI and ESPZB values also depend on the firmware version.
pub fn reported(backend: &str) -> (bool, bool) {
    match backend {
        "emulator" | "ezsp" | "ember" | "deconz" | "espzb" => (true, true),
        "znp" | "zhs" => (true, false),
        _ => (false, false),
    }
}
/// The on-demand signal record of `GET /api/v1/resources/{id}/signal`. `since` is the time
/// since the device was last heard; `link` the reception of the most recent frame that
/// carried one.
pub fn view(
    resource: Uuid,
    backend: &str,
    since: Option<std::time::Duration>,
    link: Link,
) -> Value {
    let last_heard_at = since.map(heard_at);
    let (lqi, rssi) = reported(backend);
    json!({"resource_id":resource,"last_heard_at":last_heard_at,"lqi":link.lqi,"rssi":link.rssi,
        "quality":quality(link),"path":"last_hop","reported_by_backend":{"lqi":lqi,"rssi":rssi}})
}
/// The wall-clock time a device was last heard, `elapsed` ago.
pub fn heard_at(elapsed: std::time::Duration) -> String {
    (chrono::Utc::now() - chrono::Duration::milliseconds(elapsed.as_millis() as i64))
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}
/// Whether a device sleeps (its receiver off when idle), so that it answers only when it wakes
/// and cannot be read or updated on request: a battery device that is an end device by its
/// node descriptor, or whose node descriptor was not read (`logical_type` 0 coordinator,
/// 1 router, 2 end device). A device on mains power is awake, also as an end device.
pub fn sleepy(logical_type: Option<u8>, battery: bool) -> bool {
    battery && logical_type.is_none_or(|t| t == 2)
}
/// First endpoint, in interview order, whose input (server) clusters include Identify.
pub fn identify_endpoint(descriptor: &Descriptor) -> Option<u8> {
    if descriptor.clusters.contains(&IDENTIFY) {
        return Some(descriptor.endpoint);
    }
    descriptor
        .additional_endpoints
        .iter()
        .find(|e| e.input_clusters.contains(&IDENTIFY))
        .map(|e| e.id)
}
/// Validate `device.identify` arguments and return the shared generic command wire fields.
pub fn identify_arguments(arguments: &Value) -> ApiResult<Value> {
    let object = arguments
        .as_object()
        .ok_or_else(|| ApiError::invalid("arguments must be an object"))?;
    if object.keys().any(|k| k != "identify_time") {
        return Err(ApiError::invalid(
            "device.identify takes only identify_time",
        ));
    }
    let seconds = match object.get("identify_time") {
        None => IDENTIFY_SECONDS,
        Some(value) => value
            .as_u64()
            .filter(|s| *s <= IDENTIFY_SECONDS_MAX)
            .ok_or_else(|| ApiError::invalid("identify_time must be 0 to 60 seconds"))?,
    };
    Ok(
        json!({"op":"zcl.command","cluster":IDENTIFY,"command":0,"name":"identify","payload_hex":hex::encode((seconds as u16).to_le_bytes())}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    fn link(lqi: Option<u8>, rssi: Option<i8>) -> Link {
        Link { lqi, rssi }
    }
    #[test]
    fn battery_end_devices_sleep_and_mains_devices_do_not() {
        assert!(sleepy(Some(2), true));
        assert!(sleepy(None, true));
        assert!(!sleepy(Some(1), true));
        assert!(!sleepy(Some(2), false));
        assert!(!sleepy(None, false));
    }
    #[test]
    fn ratings_prefer_lqi_and_fall_back_to_rssi() {
        for (lqi, rssi, expected) in [
            (Some(255), Some(-90), "exceptional"),
            (Some(199), None, "exceptional"),
            (Some(198), None, "good"),
            (Some(99), None, "good"),
            (Some(98), Some(-40), "fair"),
            (Some(10), None, "fair"),
            (Some(9), None, "weak"),
            (Some(0), None, "weak"),
            (None, Some(-65), "good"),
            (None, Some(-66), "fair"),
            (None, Some(-80), "fair"),
            (None, Some(-81), "weak"),
            (None, None, "unknown"),
        ] {
            assert_eq!(quality(link(lqi, rssi)), expected, "{lqi:?} {rssi:?}");
        }
    }
    #[test]
    fn signal_records_state_absence_explicitly() {
        let id = Uuid::nil();
        let unheard = view(id, "xbee", None, Link::default());
        assert_eq!(unheard["last_heard_at"], Value::Null);
        assert_eq!(unheard["lqi"], Value::Null);
        assert_eq!(unheard["quality"], "unknown");
        assert_eq!(
            unheard["reported_by_backend"],
            json!({"lqi":false,"rssi":false})
        );
        let heard = view(
            id,
            "znp",
            Some(std::time::Duration::from_secs(180)),
            link(Some(80), None),
        );
        let at = heard["last_heard_at"].as_str().unwrap();
        let age = chrono::Utc::now()
            .signed_duration_since(chrono::DateTime::parse_from_rfc3339(at).unwrap())
            .num_seconds();
        assert!((179..=181).contains(&age), "{age}");
        assert_eq!(heard["lqi"], 80);
        assert_eq!(heard["rssi"], Value::Null);
        assert_eq!(heard["quality"], "fair");
        assert_eq!(heard["path"], "last_hop");
        assert_eq!(
            heard["reported_by_backend"],
            json!({"lqi":true,"rssi":false})
        );
    }
    #[test]
    fn identify_uses_the_first_identify_endpoint_and_a_bounded_time() {
        let mut descriptor = Descriptor::from(crate::radio::Description {
            ieee: "0x00124b0000000001".into(),
            manufacturer: "m".into(),
            model: "m".into(),
            endpoint: 1,
            clusters: vec![0, 6],
            profile_id: Some(0x0104),
            device_id: None,
            device_version: None,
            output_clusters: vec![],
            firmware: None,
            identity_bytes: Default::default(),
            interview_attributes: vec![],
            additional_endpoints: vec![],
            node: None,
        });
        assert_eq!(identify_endpoint(&descriptor), None);
        descriptor
            .additional_endpoints
            .push(crate::radio::Endpoint {
                id: 2,
                profile_id: Some(0x0104),
                device_id: None,
                device_version: None,
                input_clusters: vec![IDENTIFY, 6],
                output_clusters: vec![],
            });
        assert_eq!(identify_endpoint(&descriptor), Some(2));
        descriptor.clusters.push(IDENTIFY);
        assert_eq!(identify_endpoint(&descriptor), Some(1));
        let wire = identify_arguments(&json!({})).unwrap();
        assert_eq!(wire["cluster"], 3);
        assert_eq!(wire["command"], 0);
        assert_eq!(wire["payload_hex"], "0a00");
        assert_eq!(
            identify_arguments(&json!({"identify_time":60})).unwrap()["payload_hex"],
            "3c00"
        );
        assert_eq!(
            identify_arguments(&json!({"identify_time":0})).unwrap()["payload_hex"],
            "0000"
        );
        for invalid in [
            json!({"identify_time":61}),
            json!({"identify_time":-1}),
            json!({"identify_time":"10"}),
            json!({"seconds":10}),
            json!([]),
        ] {
            assert!(identify_arguments(&invalid).is_err(), "{invalid}");
        }
    }
}
