//! Energy scans across the sixteen 2.4 GHz Zigbee channels and the shared channel advice.
//! Drivers return raw readings; every connector receives the same normalized result.
use serde_json::{Value, json};

pub const ACTION: &str = "network.channel.scan";
/// IEEE 802.15.4 scan-duration exponent: each channel is sampled for (2^n + 1) base
/// superframes of 15.36 ms, so 3 takes about 2.2 s for all sixteen channels.
pub const DEFAULT_DURATION: u8 = 3;
pub const MAX_DURATION: u8 = 5;
const PREFERRED: [u8; 3] = [15, 20, 25];
/// Keep the current channel unless another one is clearly quieter.
const KEEP_MARGIN: u16 = 12;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reading {
    /// Strongest received signal during the sample, in dBm.
    Rssi(i8),
    /// 802.15.4 energy-detect value, 0–255.
    Energy(u8),
}
/// Where a driver can scan: with its network running, with it stopped, or not at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Support {
    pub running: bool,
    pub stopped: bool,
}
/// Channels between the usual Wi-Fi channels 1, 6 and 11, in the order a new network takes
/// them.
const NEW_NETWORK: [u8; 4] = [20, 15, 25, 26];

/// The channel a new network starts with: the one farthest from the channels the gateway's other
/// networks use (`taken`; three channels apart counts as far, since neighbouring Zigbee channels
/// do not overlap), then one between the Wi-Fi channels, then the lowest.
pub fn free_channel(taken: &[u8]) -> u8 {
    let distance = |channel: u8| apart(taken, channel);
    let rank = |channel: u8| {
        NEW_NETWORK
            .iter()
            .position(|c| *c == channel)
            .unwrap_or(NEW_NETWORK.len() + usize::from(channel))
    };
    let mut best = NEW_NETWORK[0];
    for channel in 11..=26 {
        if distance(channel) > distance(best)
            || (distance(channel) == distance(best) && rank(channel) < rank(best))
        {
            best = channel;
        }
    }
    best
}

/// How far `channel` is from the nearest of `taken`, up to three channels: three apart counts
/// as far, since neighbouring Zigbee channels do not overlap.
fn apart(taken: &[u8], channel: u8) -> u8 {
    taken
        .iter()
        .map(|other| channel.abs_diff(*other))
        .fold(3, u8::min)
}

/// The channel a new network starts with after its radio's scan (a [`report`]): of the
/// channels as far from the gateway's other networks (`taken`) as [`free_channel`] keeps them,
/// the one the scan ranks best, which is the scan's recommendation where no other network is
/// near it. None for a scan without readings.
pub fn new_network_channel(scan: &Value, taken: &[u8]) -> Option<u8> {
    let energies: Vec<(u8, u8)> = scan["channels"]
        .as_array()?
        .iter()
        .filter_map(|c| {
            Some((
                u8::try_from(c["channel"].as_u64()?).ok()?,
                u8::try_from(c["energy"].as_u64()?).ok()?,
            ))
        })
        .filter(|(channel, _)| (11..=26).contains(channel))
        .collect();
    energies
        .iter()
        .map(|(channel, energy)| {
            (
                std::cmp::Reverse(apart(taken, *channel)),
                score(&energies, *channel, *energy),
                *channel,
            )
        })
        .min()
        .map(|(_, _, channel)| channel)
}

pub fn support(backend: &str) -> Support {
    let (running, stopped) = match backend {
        "ezsp" | "ember" => (cfg!(feature = "radio-ezsp"), cfg!(feature = "radio-ezsp")),
        "xbee" => (cfg!(feature = "radio-xbee"), cfg!(feature = "radio-xbee")),
        // Z-Stack answers Mgmt_NWK_Update_req only while its network runs.
        "znp" => (cfg!(feature = "radio-znp"), false),
        // The radio co-processor measures one channel per request, running or stopped.
        "zhs" => (cfg!(feature = "radio-zhs"), cfg!(feature = "radio-zhs")),
        "emulator" => (true, false),
        _ => (false, false),
    };
    Support { running, stopped }
}
/// Optional `duration` exponent; anything else is refused.
pub fn duration(arguments: &Value) -> Result<u8, &'static str> {
    let object = arguments
        .as_object()
        .ok_or("scan arguments must be an object")?;
    if object.keys().any(|k| k != "duration") {
        return Err("scan accepts only duration");
    }
    match object.get("duration") {
        None => Ok(DEFAULT_DURATION),
        Some(v) => v
            .as_u64()
            .filter(|d| (1..=MAX_DURATION as u64).contains(d))
            .map(|d| d as u8)
            .ok_or("duration must be 1..5"),
    }
}
/// Channel mask bits 11–26 as used by Zigbee scan requests.
pub const MASK: u32 = 0x07ff_f800;
/// Approximate per-scan time for deadlines and UI progress.
pub fn expected_ms(duration: u8) -> u64 {
    16 * ((1u64 << duration) + 1) * 15_360 / 1000
}
/// Energy 0–255 from a signal strength: -90 dBm or quieter is 0, -30 dBm or louder is 255.
pub fn energy(rssi: i8) -> u8 {
    ((i32::from(rssi) + 90).clamp(0, 60) * 255 / 60) as u8
}
fn level(energy: u8) -> &'static str {
    match energy {
        0..=63 => "quiet",
        64..=127 => "moderate",
        _ => "busy",
    }
}
/// Lower is better: own energy, a little of the neighbours' and a gentle channel preference.
/// 15, 20 and 25 sit between the common Wi-Fi channels 1, 6 and 11; 26 runs at reduced power
/// on many devices and is missing on some older ones, and 11 shares Wi-Fi channel 1.
fn score(energies: &[(u8, u8)], channel: u8, value: u8) -> u16 {
    let neighbour = |c: u8| {
        energies
            .iter()
            .find(|(n, _)| *n == c)
            .map_or(0, |(_, e)| u16::from(*e))
    };
    let base = u16::from(value) * 8 + neighbour(channel.wrapping_sub(1)) + neighbour(channel + 1);
    match channel {
        c if PREFERRED.contains(&c) => base.saturating_sub(80),
        11 => base + 64,
        26 => base + 160,
        _ => base,
    }
}
/// The normalized scan result shared by the API, MQTT and MCP.
pub fn report(
    source: &str,
    readings: &[(u8, Reading)],
    current: Option<u8>,
    duration: u8,
) -> Value {
    let mut channels: Vec<(u8, u8, Option<i8>)> = vec![];
    for (channel, reading) in readings {
        if !(11..=26).contains(channel) {
            continue;
        }
        let (value, rssi) = match *reading {
            Reading::Rssi(r) => (energy(r), Some(r)),
            Reading::Energy(e) => (e, None),
        };
        // Repeated readings keep the loudest, as interference is what matters.
        match channels.iter_mut().find(|(c, _, _)| c == channel) {
            Some(entry) if entry.1 < value => *entry = (*channel, value, rssi),
            Some(_) => {}
            None => channels.push((*channel, value, rssi)),
        }
    }
    channels.sort_unstable_by_key(|(c, _, _)| *c);
    let energies: Vec<(u8, u8)> = channels.iter().map(|(c, e, _)| (*c, *e)).collect();
    let mut ranked: Vec<(u16, u8)> = energies
        .iter()
        .map(|(c, e)| (score(&energies, *c, *e), *c))
        .collect();
    ranked.sort_unstable();
    let quietest = energies
        .iter()
        .min_by_key(|(c, e)| (*e, *c))
        .map(|(c, _)| *c);
    let mut recommended = ranked.first().map(|(_, c)| *c);
    let mut reason = match (recommended, quietest) {
        (Some(r), Some(q)) if r != q && PREFERRED.contains(&r) => "preferred",
        (Some(_), Some(_)) => "quietest",
        _ => "no_readings",
    };
    if let (Some(current), Some((best, _))) = (current, ranked.first())
        && let Some((score, _)) = ranked.iter().find(|(_, c)| *c == current)
        && *score <= best + KEEP_MARGIN * 8
    {
        recommended = Some(current);
        reason = "current_good";
    }
    let energy_of = |c: Option<u8>| {
        c.and_then(|c| energies.iter().find(|(n, _)| *n == c))
            .map(|(_, e)| *e)
    };
    json!({
        "source": source,
        "duration": duration,
        "scanned_at": crate::model::now(),
        "current_channel": current,
        "channels": channels.iter().map(|(c, e, r)| json!({"channel": c, "energy": e, "rssi_dbm": r, "level": level(*e)})).collect::<Vec<_>>(),
        "recommended_channel": recommended,
        "reason": reason,
        "recommended_level": energy_of(recommended).map(level),
        "alternatives": ranked.iter().map(|(_, c)| *c).filter(|c| Some(*c) != recommended).take(2).collect::<Vec<_>>(),
    })
}

/// Scan with the network stopped, on an exclusive connection to the coordinator.
pub async fn stopped(
    config: &crate::config::NetworkConfig,
    duration: u8,
    deadline: tokio::time::Instant,
) -> anyhow::Result<Value> {
    #[cfg(feature = "radio-ezsp")]
    if matches!(config.backend.as_str(), "ezsp" | "ember") {
        let readings = crate::backends::ezsp_scan::stopped(config, duration, deadline).await?;
        return Ok(report("ezsp", &readings, None, duration));
    }
    #[cfg(feature = "radio-xbee")]
    if config.backend == "xbee" {
        let duration = duration.min(crate::backends::xbee_formation::MAX_SCAN_DURATION);
        let readings =
            crate::backends::xbee_formation::energy_scan(config, duration, deadline).await?;
        return Ok(report("xbee", &readings, None, duration));
    }
    #[cfg(feature = "radio-zhs")]
    if config.backend == "zhs" {
        let readings = crate::backends::zhs_scan::stopped(config, duration, deadline).await?;
        return Ok(report("zhs", &readings, None, duration));
    }
    let _ = (duration, deadline);
    anyhow::bail!(
        "{} cannot scan while its network is stopped",
        config.backend
    )
}

/// Management steps for a scan while the network is stopped: the actor admits it and
/// later records the result; the radio work runs on the management executor.
pub struct Prepared {
    pub config: crate::config::NetworkConfig,
    pub deadline: tokio::time::Instant,
}
pub enum Control {
    Prepare {
        id: uuid::Uuid,
        expected: i64,
        reply: tokio::sync::oneshot::Sender<Prepared>,
    },
    Finish {
        id: uuid::Uuid,
        expected: i64,
        result: Box<Value>,
    },
}
impl Control {
    pub(crate) fn cost(&self) -> usize {
        match self {
            // Sixteen channel entries and the advice fields.
            Self::Finish { .. } => 4 * 1024,
            Self::Prepare { .. } => 0,
        }
    }
}
pub(crate) async fn execute(
    app: &crate::app::App,
    id: uuid::Uuid,
    expected: i64,
    duration: u8,
) -> crate::model::ApiResult<()> {
    use crate::{app::Action, configuration_apply::Command, model::ApiError};
    let (reply, receive) = tokio::sync::oneshot::channel();
    app.call(
        "admin",
        Action::ConfigurationControl(Command::ChannelScan(Control::Prepare {
            id,
            expected,
            reply,
        })),
    )
    .await?;
    let prepared = receive.await.map_err(|_| ApiError::unavailable())?;
    let result = stopped(&prepared.config, duration, prepared.deadline)
        .await
        .map_err(|error| {
            tracing::warn!(operation=%id, error=%format!("{error:#}"), "energy scan failed");
            ApiError::new(
                422,
                "channel_scan_failed",
                "The coordinator did not complete the energy scan. Nothing was changed.",
            )
        })?;
    app.call(
        "admin",
        Action::ConfigurationControl(Command::ChannelScan(Control::Finish {
            id,
            expected,
            result: Box::new(result),
        })),
    )
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn quiet_except(loud: &[(u8, u8)]) -> Vec<(u8, Reading)> {
        (11..=26)
            .map(|c| {
                let e = loud.iter().find(|(n, _)| *n == c).map_or(20, |(_, e)| *e);
                (c, Reading::Energy(e))
            })
            .collect()
    }
    #[test]
    fn energy_maps_dbm_onto_the_detect_scale() {
        assert_eq!(energy(-100), 0);
        assert_eq!(energy(-90), 0);
        assert_eq!(energy(-60), 127);
        assert_eq!(energy(-30), 255);
        assert_eq!(energy(10), 255);
    }
    #[test]
    fn duration_is_optional_and_bounded() {
        assert_eq!(duration(&json!({})), Ok(DEFAULT_DURATION));
        assert_eq!(duration(&json!({"duration":5})), Ok(5));
        assert!(duration(&json!({"duration":0})).is_err());
        assert!(duration(&json!({"duration":6})).is_err());
        assert!(duration(&json!({"channel":15})).is_err());
        assert!(expected_ms(3) > 2000 && expected_ms(3) < 2500);
    }
    #[test]
    fn a_preferred_channel_wins_a_near_tie_and_26_needs_a_clear_lead() {
        // Everything equally quiet: a preferred channel, not 11 or 26.
        let r = report("test", &quiet_except(&[]), None, 3);
        assert!(PREFERRED.contains(&(r["recommended_channel"].as_u64().unwrap() as u8)));
        // 13 slightly quieter than 15 still recommends a preferred channel.
        let mut readings = quiet_except(&[]);
        readings[2] = (13, Reading::Energy(12));
        let r = report("test", &readings, None, 3);
        assert_eq!(r["reason"], "preferred");
        // 26 is only advised when everything else is loud.
        let loud: Vec<(u8, u8)> = (11..=25).map(|c| (c, 200)).collect();
        let r = report("test", &quiet_except(&loud), None, 3);
        assert_eq!(r["recommended_channel"], 26);
        assert_eq!(r["reason"], "quietest");
    }
    #[test]
    fn a_much_quieter_channel_beats_preference_and_current_is_kept_when_close() {
        let r = report(
            "test",
            &quiet_except(&[(15, 150), (20, 160), (25, 170)]),
            None,
            3,
        );
        let chosen = r["recommended_channel"].as_u64().unwrap() as u8;
        assert!(!PREFERRED.contains(&chosen) && chosen != 26, "{r}");
        assert_eq!(r["recommended_level"], "quiet");
        let r = report("test", &quiet_except(&[]), Some(17), 3);
        assert_eq!(r["recommended_channel"], 17);
        assert_eq!(r["reason"], "current_good");
        let r = report("test", &quiet_except(&[(17, 220)]), Some(17), 3);
        assert_ne!(r["recommended_channel"], 17);
        assert_eq!(r["alternatives"].as_array().unwrap().len(), 2);
    }
    #[test]
    fn repeated_readings_keep_the_loudest_and_ignore_other_channels() {
        let r = report(
            "test",
            &[
                (15, Reading::Rssi(-80)),
                (15, Reading::Rssi(-50)),
                (9, Reading::Energy(1)),
            ],
            None,
            3,
        );
        assert_eq!(r["channels"].as_array().unwrap().len(), 1);
        assert_eq!(r["channels"][0]["rssi_dbm"], -50);
        assert_eq!(r["channels"][0]["level"], "busy");
        assert_eq!(report("test", &[], None, 3)["reason"], "no_readings");
    }

    #[test]
    fn a_new_network_takes_the_channel_farthest_from_the_others_between_the_wifi_channels() {
        assert_eq!(free_channel(&[]), 20);
        assert_eq!(free_channel(&[20]), 15);
        assert_eq!(free_channel(&[20, 15]), 25);
        // 25 and 26 are next to each other: neither is far from the other.
        assert_eq!(free_channel(&[20, 15, 25]), 11);
        assert_eq!(free_channel(&[11, 15, 20, 25]), 13);
    }

    #[test]
    fn a_new_network_after_a_scan_takes_its_recommendation_away_from_the_other_networks() {
        // Loud around the Wi-Fi channels, quiet at 15, 20, 25 and 26.
        let loud: Vec<(u8, u8)> = [11, 12, 13, 14, 16, 17, 18, 19, 21, 22, 23, 24]
            .iter()
            .map(|c| (*c, 160))
            .collect();
        let mut readings = quiet_except(&loud);
        readings[14] = (25, Reading::Energy(10));
        let scan = report("test", &readings, None, 3);
        assert_eq!(scan["recommended_channel"], 25);
        assert_eq!(new_network_channel(&scan, &[]), Some(25));
        // Another network on 25 (or next to it) leaves the best channel three apart.
        let away = new_network_channel(&scan, &[25]).unwrap();
        assert!(
            away.abs_diff(25) >= 3 && PREFERRED.contains(&away),
            "{away}"
        );
        assert_eq!(new_network_channel(&scan, &[24, 15]), Some(20));
        assert_eq!(
            new_network_channel(&report("test", &[], None, 3), &[]),
            None
        );
    }
}
