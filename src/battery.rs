//! Battery planner: one battery sample per device and UTC day, taken from the battery
//! readings devices report on their own, and on-request estimates of how long each
//! battery lasts. This module is pure logic; the bounded history lives in SQLite
//! (`storage_battery.rs`) and the planner listing in `app_battery.rs`.
use crate::model::{Component, Observation, Resource};
use serde::Serialize;
use serde_json::Value;
use std::sync::atomic::{AtomicBool, Ordering};
use uuid::Uuid;

/// Daily samples kept per device; writing a newer one prunes the oldest.
pub const HISTORY: usize = 90;
/// Without a trend, a battery at or below this percentage is flagged for replacement.
pub const LOW_PERCENT: f64 = 20.0;
/// The level the estimate counts down to.
pub const EMPTY_PERCENT: f64 = 10.0;
/// An estimate needs at least this many daily samples since the last battery change...
pub const MIN_SAMPLES: usize = 7;
/// ...spanning at least this many days.
pub const MIN_DAYS: i32 = 14;
/// A rise of this many half-percent units (20 percentage points) above the highest of the
/// preceding samples marks a battery change and restarts the trend.
pub const CHANGE_RISE: u8 = 40;
/// Preceding samples compared with each new one when looking for a battery change; one
/// low outlier cannot fake a change.
const CHANGE_WINDOW: usize = 3;
/// The fitted line must fall by at least this many percentage points over the trend;
/// a smaller fall is indistinguishable from a flat battery.
const MIN_DROP: f64 = 1.0;
/// Longer estimates are reported as this many days.
pub const MAX_DAYS: u32 = 3650;
/// Bytes one device estimate occupies while it is passed to the application actor.
pub const ESTIMATE_BYTES: usize = std::mem::size_of::<(Uuid, Estimate)>();

/// One stored daily sample: UTC day number and level in half-percent units (0..=200).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sample {
    pub day: i32,
    pub level: u8,
}
/// A sample waiting for the next storage checkpoint.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pending {
    pub resource: Uuid,
    pub day: i32,
    pub level: u8,
}
/// The result of one device's history: samples in the current trend and, when the trend
/// supports it, the estimated days until the battery reaches `EMPTY_PERCENT`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Estimate {
    pub samples: u16,
    pub days_left: Option<u32>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    ReplaceSoon,
    Estimate,
    NotEnoughHistory,
    Unknown,
}
/// One battery planner entry; device labels are untrusted device data.
#[derive(Clone, Debug, Serialize)]
pub struct Item {
    pub resource_id: Uuid,
    pub network_id: Uuid,
    pub name: String,
    pub battery: Option<f64>,
    pub reported_at: Option<String>,
    pub stale: bool,
    pub status: Status,
    pub days_left: Option<u32>,
    pub samples: u16,
}

/// UTC day number (days since 1970-01-01) of an RFC 3339 timestamp.
pub fn day(timestamp: &str) -> Option<i32> {
    let time = chrono::DateTime::parse_from_rfc3339(timestamp).ok()?;
    let days = time.timestamp().div_euclid(86_400);
    i32::try_from(days).ok()
}
/// Today's UTC day number.
pub fn today() -> i32 {
    let days = chrono::Utc::now().timestamp().div_euclid(86_400);
    i32::try_from(days).unwrap_or(i32::MAX)
}
/// A percentage in half-percent units, the resolution of the Zigbee battery attribute.
pub fn level(percent: f64) -> Option<u8> {
    if (0.0..=100.0).contains(&percent) {
        Some((percent * 2.0).round() as u8)
    } else {
        None
    }
}
/// Whether a capability definition carries a battery percentage.
pub fn percentage(capability: &Value) -> bool {
    capability["properties"]["battery"]["unit"] == "%"
}
/// Whether a capability says its device runs on batteries: a battery percentage, or zeesm's
/// battery capability that vendor data carries.
pub fn powering(capability: &Value) -> bool {
    percentage(capability) || capability["id"] == "zeesm.battery"
}
/// Whether a component reports a battery percentage.
pub fn carries(component: &Component) -> bool {
    component.capabilities.iter().any(|v| percentage(v))
}
/// The component carrying a device's battery percentage, if the device has one.
pub fn component(resource: &Resource) -> Option<Uuid> {
    let mut components = resource.components.iter();
    components.find(|c| carries(c)).map(|c| c.id)
}
/// The level to record when `value` is the device's first battery reading of `today`.
/// A reading is the first of the day unless the previous one, with a value, is from today.
pub fn due(previous: Option<&Observation>, value: &Value, today: i32) -> Option<u8> {
    let level = level(value.as_f64()?)?;
    let reported_today = previous.is_some_and(|p| {
        p.value.is_number() && p.observed_at.and_then(crate::model::Stamp::day) == Some(today)
    });
    (!reported_today).then_some(level)
}

/// Index of the first sample of the current trend: after the latest battery change.
fn trend_start(samples: &[Sample]) -> usize {
    let mut start = 0;
    for (index, sample) in samples.iter().enumerate().skip(1) {
        let recent = &samples[start.max(index.saturating_sub(CHANGE_WINDOW))..index];
        if let Some(peak) = recent.iter().map(|s| s.level).max()
            && sample.level >= peak.saturating_add(CHANGE_RISE)
        {
            start = index;
        }
    }
    start
}
fn median(values: &mut [f64]) -> f64 {
    let even = values.len().is_multiple_of(2);
    let middle = values.len() / 2;
    let (lower, upper, _) = values.select_nth_unstable_by(middle, f64::total_cmp);
    let upper = *upper;
    if even {
        let lower = lower.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        (lower + upper) / 2.0
    } else {
        upper
    }
}
/// Fit a Theil–Sen line (median of pairwise slopes, median intercept) to the daily samples
/// since the latest battery change, ordered by day, and count down from the fitted level
/// today to `EMPTY_PERCENT`. The median ignores a minority of noisy or outlying samples.
/// At most `HISTORY` samples give at most 4,005 pairwise slopes.
pub fn estimate(samples: &[Sample], today: i32) -> Estimate {
    let trend = &samples[trend_start(samples)..];
    let result = Estimate {
        samples: u16::try_from(trend.len()).unwrap_or(u16::MAX),
        days_left: None,
    };
    let (Some(first), Some(last)) = (trend.first(), trend.last()) else {
        return result;
    };
    if trend.len() < MIN_SAMPLES || last.day - first.day < MIN_DAYS {
        return result;
    }
    let x = |s: &Sample| f64::from(s.day - first.day);
    let y = |s: &Sample| f64::from(s.level) / 2.0;
    let mut values = Vec::with_capacity(trend.len() * (trend.len() - 1) / 2);
    for (index, a) in trend.iter().enumerate() {
        for b in &trend[index + 1..] {
            if b.day > a.day {
                values.push((y(b) - y(a)) / (x(b) - x(a)));
            }
        }
    }
    if values.is_empty() {
        return result;
    }
    let slope = median(&mut values);
    if slope >= 0.0 || -slope * x(last) < MIN_DROP {
        return result;
    }
    values.clear();
    let offsets = trend.iter().map(|s| y(s) - slope * x(s));
    values.extend(offsets);
    let intercept = median(&mut values);
    let now = f64::from(today.max(last.day) - first.day);
    let fitted = intercept + slope * now;
    let days = ((fitted - EMPTY_PERCENT) / -slope).round();
    Estimate {
        days_left: Some(days.clamp(0.0, f64::from(MAX_DAYS)) as u32),
        ..result
    }
}
/// Low batteries are flagged regardless of their trend; an unknown reading has no status.
/// How soon a battery needs replacing. Its own trend decides when there is one, since a slow
/// device at 20 % may last a year and a fast one weeks; at the empty level it is due whatever
/// the trend says, as cells often drop steeply at the end. Without a trend, a low reading is
/// the only evidence.
pub fn status(battery: Option<f64>, estimate: &Estimate) -> Status {
    match battery {
        None => Status::Unknown,
        Some(value) if value <= EMPTY_PERCENT => Status::ReplaceSoon,
        Some(_) if estimate.days_left.is_some() => Status::Estimate,
        Some(value) if value <= LOW_PERCENT => Status::ReplaceSoon,
        Some(_) => Status::NotEnoughHistory,
    }
}
/// Soonest replacement first: due batteries by level, then estimates by days left, then
/// devices without enough history by level, then devices without a reading.
pub fn sort(items: &mut [Item]) {
    fn rank(item: &Item) -> (u8, f64) {
        match item.status {
            Status::ReplaceSoon => (0, item.battery.unwrap_or(0.0)),
            Status::Estimate => (1, f64::from(item.days_left.unwrap_or(MAX_DAYS))),
            Status::NotEnoughHistory => (2, item.battery.unwrap_or(100.0)),
            Status::Unknown => (3, 0.0),
        }
    }
    items.sort_by(|a, b| {
        let (left, right) = (rank(a), rank(b));
        let order = left.0.cmp(&right.0).then(left.1.total_cmp(&right.1));
        order
            .then_with(|| a.name.cmp(&b.name))
            .then(a.resource_id.cmp(&b.resource_id))
    });
}

static PREPARING: AtomicBool = AtomicBool::new(false);
/// One planner estimate is prepared at a time; dropping the guard releases the slot,
/// including when the request is cancelled.
pub(crate) struct Preparing(());
impl Preparing {
    pub(crate) fn start() -> Option<Self> {
        PREPARING
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
            .then_some(Self(()))
    }
}
impl Drop for Preparing {
    fn drop(&mut self) {
        PREPARING.store(false, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Daily samples from percentages, starting at `first`.
    fn days(first: i32, percents: &[f64]) -> Vec<Sample> {
        let sample = |(index, percent): (usize, &f64)| Sample {
            day: first + index as i32,
            level: level(*percent).unwrap(),
        };
        percents.iter().enumerate().map(sample).collect()
    }
    /// `count` daily percentages falling by `step` a day from `start`.
    fn falling(start: f64, step: f64, count: usize) -> Vec<f64> {
        (0..count).map(|i| start - step * i as f64).collect()
    }
    fn item(name: &str, battery: Option<f64>, days_left: Option<u32>) -> Item {
        let estimate = Estimate {
            samples: 1,
            days_left,
        };
        Item {
            resource_id: Uuid::new_v5(&Uuid::nil(), name.as_bytes()),
            network_id: Uuid::nil(),
            name: name.into(),
            battery,
            reported_at: None,
            stale: false,
            status: status(battery, &estimate),
            days_left,
            samples: 1,
        }
    }

    #[test]
    fn a_steady_drain_counts_down_from_the_fitted_level_today() {
        // One percentage point a day from 100 % over 30 days.
        let samples = days(20_000, &falling(100.0, 1.0, 30));
        let last = samples.last().unwrap().day;
        let expected = Estimate {
            samples: 30,
            days_left: Some(61),
        };
        assert_eq!(estimate(&samples, last), expected);
        // Two days without a report still count from today.
        assert_eq!(estimate(&samples, last + 2).days_left, Some(59));
        // A gap in reporting does not change the slope.
        let mut gaps = samples.clone();
        gaps.retain(|s| s.day % 3 != 0);
        assert_eq!(estimate(&gaps, last).days_left, Some(61));
    }

    #[test]
    fn a_flat_or_rising_battery_has_no_estimate() {
        let flat = estimate(&days(20_000, &[100.0; 40]), 20_039);
        assert_eq!((flat.samples, flat.days_left), (40, None));
        let rising = days(20_000, &falling(60.0, -0.5, 20));
        assert_eq!(estimate(&rising, 20_019).days_left, None);
        // Half a point over two months is within reading noise.
        let mut slight = days(20_000, &[90.0; 60]);
        slight.last_mut().unwrap().level -= 1;
        assert_eq!(estimate(&slight, 20_059).days_left, None);
    }

    #[test]
    fn noisy_readings_and_one_outlier_keep_the_trend() {
        let noise = [3.0, -2.0, 1.0, -3.0, 2.0];
        let mut percents = falling(90.0, 0.5, 40);
        for (index, percent) in percents.iter_mut().enumerate() {
            *percent += noise[index % noise.len()];
        }
        // A cold morning reports far too low; the next reading is normal again.
        percents[20] = 20.0;
        let result = estimate(&days(20_000, &percents), 20_039);
        assert_eq!(result.samples, 40, "the outlier is not a battery change");
        let days_left = result.days_left.unwrap();
        assert!((110..=135).contains(&days_left), "{days_left}");
    }

    #[test]
    fn a_battery_change_restarts_the_trend() {
        // Twenty days falling from 60 % to 41 %, then a fresh battery losing half a point a day.
        let fresh = falling(100.0, 0.5, 20);
        let mut percents = falling(60.0, 1.0, 20);
        percents.extend_from_slice(&fresh[..5]);
        let early = estimate(&days(20_000, &percents), 20_024);
        assert_eq!((early.samples, early.days_left), (5, None));
        percents.extend_from_slice(&fresh[5..]);
        let late = estimate(&days(20_000, &percents), 20_039);
        assert_eq!((late.samples, late.days_left), (20, Some(161)));
        // A rise smaller than 20 points is reading noise, not a change.
        let mut small = days(20_000, &falling(80.0, 1.0, 20));
        small[10].level += 30;
        assert_eq!(estimate(&small, 20_019).samples, 20);
    }

    #[test]
    fn too_little_history_has_no_estimate() {
        assert_eq!(estimate(&[], 20_000), Estimate::default());
        // Six samples over a month.
        let mut sparse = days(20_000, &falling(90.0, 5.0, 6));
        for (index, sample) in sparse.iter_mut().enumerate() {
            sample.day = 20_000 + 6 * index as i32;
        }
        assert_eq!(estimate(&sparse, 20_030).days_left, None);
        // Ten daily samples cover only nine days.
        let short = estimate(&days(20_000, &falling(90.0, 1.0, 10)), 20_009);
        assert_eq!((short.samples, short.days_left), (10, None));
    }

    #[test]
    fn an_empty_battery_reports_zero_days_and_long_estimates_are_capped() {
        let empty = days(20_000, &falling(30.0, 1.0, 20));
        assert_eq!(estimate(&empty, 20_040).days_left, Some(0));
        // 100 % for 45 days, then 98.5 %: a fall of about 0.02 points a day.
        let mut slow = days(20_000, &[100.0; 90]);
        for sample in &mut slow[45..] {
            sample.level = 197;
        }
        assert_eq!(estimate(&slow, 20_089).days_left, Some(MAX_DAYS));
    }

    #[test]
    fn empty_batteries_are_flagged_regardless_of_the_estimate() {
        let estimate = Estimate {
            samples: 30,
            days_left: Some(200),
        };
        let none = Estimate::default();
        // At or below 10 % the battery is due whatever its trend; above that, a trend's
        // estimate wins, and 20 % or less is due only without one.
        assert_eq!(status(Some(10.0), &estimate), Status::ReplaceSoon);
        assert_eq!(status(Some(12.0), &estimate), Status::Estimate);
        assert_eq!(status(Some(20.0), &none), Status::ReplaceSoon);
        assert_eq!(status(Some(50.0), &estimate), Status::Estimate);
        assert_eq!(status(Some(50.0), &none), Status::NotEnoughHistory);
        assert_eq!(status(None, &estimate), Status::Unknown);
    }

    #[test]
    fn only_the_first_reading_of_a_day_is_sampled() {
        let today = day("2026-10-06T08:00:00.000Z").unwrap();
        assert_eq!(today, 20_732);
        assert_eq!(day("2026-10-05T23:59:59.999Z"), Some(today - 1));
        assert_eq!(day("not a time"), None);
        let previous = |value: Value, at: &str| Observation {
            value,
            quality: "known".into(),
            observed_at: Some(crate::model::Stamp::parse(at).unwrap()),
            source: "zigbee.report".into(),
            revision: 3,
            stale: true,
        };
        let reading = json!(55.0);
        assert_eq!(due(None, &reading, today), Some(110));
        let yesterday = previous(json!(60.0), "2026-10-05T21:00:00.000Z");
        assert_eq!(due(Some(&yesterday), &reading, today), Some(110));
        let earlier = previous(json!(56.0), "2026-10-06T01:00:00.000Z");
        assert_eq!(due(Some(&earlier), &reading, today), None);
        // A reading without a value does not use up the sample of the day.
        let unknown = previous(Value::Null, "2026-10-06T01:00:00.000Z");
        assert_eq!(due(Some(&unknown), &reading, today), Some(110));
        assert_eq!(due(None, &Value::Null, today), None);
        assert_eq!(due(None, &json!(150.0), today), None);
        assert_eq!(level(12.25), Some(25));
        assert_eq!(level(-0.5), None);
        assert_eq!(level(f64::NAN), None);
    }

    #[test]
    fn battery_components_are_found_by_their_percentage_property() {
        let battery = json!({"properties":{"battery":{"unit":"%"}}});
        let vendor = json!({"properties":{"battery":{"unit":"%"},"voltage":{"unit":"mV"}}});
        let other = json!({"properties":{"battery_voltage":{"unit":"V"}}});
        assert!(percentage(&battery) && percentage(&vendor));
        assert!(!percentage(&other));
    }

    #[test]
    fn the_planner_lists_the_soonest_replacement_first() {
        let mut items = vec![
            item("unknown", None, None),
            item("months", Some(80.0), Some(120)),
            item("history", Some(95.0), None),
            item("weeks", Some(40.0), Some(21)),
            item("low", Some(12.0), Some(30)),
            item("lower", Some(5.0), None),
            item("history low", Some(60.0), None),
        ];
        sort(&mut items);
        let names: Vec<_> = items.iter().map(|i| i.name.as_str()).collect();
        // A trend decides over the level: 12 % lasting 30 days comes after 40 % lasting 21.
        let expected = [
            "lower",
            "weeks",
            "low",
            "months",
            "history low",
            "history",
            "unknown",
        ];
        assert_eq!(names, expected);
        let encoded = serde_json::to_value(&items[0]).unwrap();
        assert_eq!(encoded["status"], "replace_soon");
        assert_eq!(encoded["battery"], 5.0);
        assert!(encoded["days_left"].is_null());
        let guard = Preparing::start().unwrap();
        assert!(Preparing::start().is_none());
        drop(guard);
        assert!(Preparing::start().is_some());
    }
}
