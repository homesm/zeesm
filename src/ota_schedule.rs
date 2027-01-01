//! Scheduled firmware updates: an administrator picks a time window for the update a firmware
//! check found, and the gateway starts the ordinary `device.ota.update` when the window opens.
//! One schedule per device, kept in the inventory so it survives restarts; nothing is
//! downloaded or offered before the window, and a window that passes without the update
//! starting is recorded as a missed update.
use crate::ota_index::Entry;
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

/// A window is at least this long, so a device has time to ask for the image.
pub const WINDOW_MIN_MINUTES: i64 = 5;
/// And at most as long as one update operation may run.
pub const WINDOW_MAX_MS: u64 = crate::ota::TIMEOUT_MAX_MS;
/// How far ahead a window may open.
pub const AHEAD_DAYS: i64 = 30;
/// A window that opens this little before the request still counts as "now" (a form that picks
/// minutes, and the time it takes to send it).
const PAST_SECONDS: i64 = 120;
/// While a window is open but the network is stopped or busy, look again this often.
pub const RETRY: std::time::Duration = std::time::Duration::from_secs(30);

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, crate::held_bytes::Held)]
#[serde(deny_unknown_fields)]
pub struct Schedule {
    pub resource: Uuid,
    pub network: Uuid,
    /// The window, RFC 3339 UTC: the update starts once it opens and must end before it closes.
    pub start: String,
    pub end: String,
    /// The checked image the update installs and the version the device ran when checked.
    pub image: Entry,
    pub from_file_version: u32,
    pub check_id: Uuid,
    /// Who scheduled it; the update runs under this principal's grants at the time.
    pub principal: String,
    pub created_at: String,
}
impl Schedule {
    pub fn window(&self) -> Option<(DateTime<Utc>, DateTime<Utc>)> {
        Some((parse(&self.start)?, parse(&self.end)?))
    }
    /// The public form: no principal, the image by version, size and source.
    pub fn view(&self) -> Value {
        let mut image = json!({"file_version":self.image.file_version,"size":self.image.size,
            "url":self.image.url,"index_url":self.image.index_url});
        if let Some(vendor) = crate::ota_sources::policy(&self.image.index_url).vendor {
            image["vendor"] = json!(vendor);
        }
        // A local image's directory, as a path.
        if let Some(directory) = reqwest::Url::parse(&self.image.index_url)
            .ok()
            .filter(|url| url.scheme() == "file")
            .and_then(|url| url.to_file_path().ok())
        {
            let directory = directory.display().to_string();
            image["directory"] = json!(directory.trim_end_matches(['/', '\\']));
        }
        json!({"resource_id":self.resource,"network_id":self.network,"start":self.start,"end":self.end,
            "from_file_version":self.from_file_version,"image":image,"check_id":self.check_id,
            "created_at":self.created_at})
    }
    pub fn cost(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.start.capacity()
            + self.end.capacity()
            + self.image.url.capacity()
            + self.image.index_url.capacity()
            + self.image.digest.hex().len()
            + self
                .image
                .digest_source
                .as_ref()
                .map_or(0, String::capacity)
            + self
                .image
                .release_notes_url
                .as_ref()
                .map_or(0, String::capacity)
            + self.principal.capacity()
            + self.created_at.capacity()
    }
}
fn parse(value: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|t| t.with_timezone(&Utc))
}
pub fn format(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}
/// Check a requested window against `now`; returns it in canonical UTC form.
pub fn window(start: &Value, end: &Value, now: DateTime<Utc>) -> Result<(String, String), String> {
    let read = |value: &Value, name: &str| {
        value
            .as_str()
            .filter(|v| v.len() <= 64)
            .and_then(parse)
            .ok_or_else(|| format!("{name} must be an RFC 3339 date and time"))
    };
    let (start, end) = (read(start, "start")?, read(end, "end")?);
    if start < now - Duration::seconds(PAST_SECONDS) {
        return Err("The window must not start in the past.".into());
    }
    if start > now + Duration::days(AHEAD_DAYS) {
        return Err(format!("The window must start within {AHEAD_DAYS} days."));
    }
    let length = end - start;
    if length < Duration::minutes(WINDOW_MIN_MINUTES)
        || length > Duration::milliseconds(WINDOW_MAX_MS as i64)
    {
        return Err(format!(
            "The window must last between {WINDOW_MIN_MINUTES} minutes and {} hours.",
            WINDOW_MAX_MS / 3_600_000
        ));
    }
    Ok((format(start), format(end)))
}
/// What a schedule needs at `now`.
#[derive(Debug, PartialEq, Eq)]
pub enum Due {
    /// Not yet; look again at this time.
    Later(DateTime<Utc>),
    /// The window is open; the update may start and must end at the window's close.
    Open(DateTime<Utc>),
    /// The window closed before the update started.
    Missed,
}
pub fn due(schedule: &Schedule, now: DateTime<Utc>) -> Due {
    match schedule.window() {
        Some((_, end)) if now >= end => Due::Missed,
        Some((start, end)) if now >= start => Due::Open(end),
        Some((start, _)) => Due::Later(start),
        // Stored windows were checked when they were made; an unreadable one cannot run.
        None => Due::Missed,
    }
}
/// Plain reasons a scheduled update did not start.
pub fn missed_reason(code: &str) -> &'static str {
    match code {
        "network_not_ready" => "The network was not running during the scheduled window.",
        "ota_busy" => "Another firmware update kept the network busy during the whole window.",
        "source_removed" => "The update source of the scheduled firmware is no longer configured.",
        "image_not_allowed" => "The scheduled firmware's server is no longer allowed.",
        "permission_denied" => {
            "The person who scheduled the update no longer has permission to update firmware."
        }
        "device_unavailable" => "The device was removed or can no longer be updated.",
        _ => "The scheduled update did not start before its window closed.",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> DateTime<Utc> {
        parse(text).unwrap()
    }

    #[test]
    fn windows_open_soon_last_minutes_to_hours_and_come_back_in_utc() {
        let now = at("2026-10-13T01:00:00Z");
        let ok = window(
            &json!("2026-10-13T04:00:00+02:00"),
            &json!("2026-10-13T05:30:00+02:00"),
            now,
        )
        .unwrap();
        assert_eq!(
            ok,
            (
                "2026-10-13T02:00:00.000Z".to_owned(),
                "2026-10-13T03:30:00.000Z".to_owned()
            )
        );
        // "Now" a few seconds late is accepted; an hour ago is not.
        assert!(
            window(
                &json!("2026-10-13T00:59:30Z"),
                &json!("2026-10-13T02:00:00Z"),
                now
            )
            .is_ok()
        );
        assert!(
            window(
                &json!("2026-10-13T00:00:00Z"),
                &json!("2026-10-13T02:00:00Z"),
                now
            )
            .is_err()
        );
        // Too short, too long, reversed, too far ahead, unreadable.
        assert!(
            window(
                &json!("2026-10-13T02:00:00Z"),
                &json!("2026-10-13T02:04:00Z"),
                now
            )
            .is_err()
        );
        assert!(
            window(
                &json!("2026-10-13T02:00:00Z"),
                &json!("2026-10-13T06:00:01Z"),
                now
            )
            .is_err()
        );
        assert!(
            window(
                &json!("2026-10-13T02:00:00Z"),
                &json!("2026-10-13T06:00:00Z"),
                now
            )
            .is_ok()
        );
        assert!(
            window(
                &json!("2026-10-13T03:00:00Z"),
                &json!("2026-10-13T02:00:00Z"),
                now
            )
            .is_err()
        );
        assert!(
            window(
                &json!("2026-11-13T02:00:00Z"),
                &json!("2026-11-13T03:00:00Z"),
                now
            )
            .is_err()
        );
        assert!(window(&json!("tonight"), &json!("2026-10-13T03:00:00Z"), now).is_err());
        assert!(window(&json!(5), &json!("2026-10-13T03:00:00Z"), now).is_err());
    }

    #[test]
    fn a_schedule_waits_opens_and_is_missed_once_its_window_closes() {
        let schedule = Schedule {
            resource: Uuid::nil(),
            network: Uuid::nil(),
            start: "2026-10-13T02:00:00.000Z".into(),
            end: "2026-10-13T03:00:00.000Z".into(),
            image: Entry {
                file_version: 2,
                size: Some(10),
                url: "https://example.org/a.ota".into(),
                digest: crate::ota_sources::Digest::sha512(&"ab".repeat(64)).unwrap(),
                index_url: crate::ota_index::DEFAULT_SOURCE.into(),
                digest_source: None,
                release_notes_url: None,
            },
            from_file_version: 1,
            check_id: Uuid::nil(),
            principal: "admin".into(),
            created_at: "2026-10-13T01:00:00.000Z".into(),
        };
        assert_eq!(
            due(&schedule, at("2026-10-13T01:59:59Z")),
            Due::Later(at("2026-10-13T02:00:00Z"))
        );
        assert_eq!(
            due(&schedule, at("2026-10-13T02:00:00Z")),
            Due::Open(at("2026-10-13T03:00:00Z"))
        );
        assert_eq!(due(&schedule, at("2026-10-13T03:00:00Z")), Due::Missed);
        let view = schedule.view();
        assert!(view.get("principal").is_none());
        assert_eq!(view["image"]["file_version"], 2);
        let mut broken = schedule;
        broken.end = "later".into();
        assert_eq!(due(&broken, at("2026-10-13T02:30:00Z")), Due::Missed);
    }
}
