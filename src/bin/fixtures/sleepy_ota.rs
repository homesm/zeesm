//! The behaviour of a sleepy OTA Upgrade client shared by the coordinator fixtures: the device
//! is asleep when the update starts and misses the first Image Notify; from then on it wakes
//! every period, sends a temperature report or a Poll Control check-in, and polls its parent
//! for [`LISTEN_MS`] after each transmission. A check-in answer that starts fast polling keeps
//! it polling for the answer's timeout, until Fast Poll Stop. Its OTA client asks for an image
//! only after it collected an Image Notify. One line per event is appended to a log file the
//! tests read. No production encoder or parser is used.
use anyhow::{Context, Result};
use std::{io::Write, path::Path};

/// After each transmission the device polls its parent for this long.
pub const LISTEN_MS: u64 = 1_500;
/// The Poll Control Fast Poll Timeout attribute's default, 40 quarter-seconds, which a
/// check-in answer with timeout zero asks for.
const DEFAULT_FAST_POLL_MS: u64 = 10_000;
pub const POLL_CONTROL: u16 = 0x0020;
pub const TEMPERATURE: u16 = 0x0402;

/// What the device sends when it wakes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Wake {
    Report,
    CheckIn,
}
impl Wake {
    pub fn parse(value: &str) -> Result<Self, String> {
        match value {
            "report" => Ok(Self::Report),
            "check-in" => Ok(Self::CheckIn),
            _ => Err("expected report or check-in".into()),
        }
    }
    /// The frame the device wakes with, to the coordinator's endpoint 1: a Report Attributes of
    /// MeasuredValue (int16, 0.01 °C) or a Check-in (cluster-specific, server to client,
    /// default response disabled). Logged.
    pub fn frame(self, log: &Path, sequence: u8, temperature: i16) -> Result<(u16, Vec<u8>)> {
        Ok(match self {
            Self::Report => {
                note(log, "wake report")?;
                let mut zcl = vec![0x18, sequence, 0x0a, 0x00, 0x00, 0x29];
                zcl.extend(temperature.to_le_bytes());
                (TEMPERATURE, zcl)
            }
            Self::CheckIn => {
                note(log, "wake check-in")?;
                (POLL_CONTROL, vec![0x19, sequence, 0x00])
            }
        })
    }
}

/// Append one event to the log.
pub fn note(log: &Path, line: &str) -> Result<()> {
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log)
        .context("sleepy OTA log")?;
    writeln!(file, "{line}")?;
    Ok(())
}

/// Whether an OTA Upgrade frame from the coordinator is Image Notify.
pub fn image_notify(zcl: &[u8]) -> bool {
    zcl.len() >= 3 && zcl[0] & 0x0b == 0x09 && zcl[2] == 0x00
}

/// What a Poll Control frame from the coordinator asks of the device, logged: `Some(ms)` to
/// poll fast for that long from now, `Some(0)` to stop fast polling, `None` for nothing.
/// `polling` says whether the device polls fast now.
pub fn poll_control(log: &Path, zcl: &[u8], polling: bool) -> Result<Option<u64>> {
    if zcl.len() < 3 || zcl[0] & 0x0b != 0x01 {
        return Ok(None);
    }
    match zcl[2] {
        // Check-in Response: start fast polling and the fast poll timeout in quarter-seconds.
        0x00 if zcl.len() == 6 => {
            let quarters = u16::from_le_bytes([zcl[4], zcl[5]]);
            note(
                log,
                &format!("check-in response start={} timeout={quarters}", zcl[3]),
            )?;
            Ok((zcl[3] == 1).then_some(if quarters == 0 {
                DEFAULT_FAST_POLL_MS
            } else {
                u64::from(quarters) * 250
            }))
        }
        0x01 => {
            note(log, &format!("fast poll stop polling={polling}"))?;
            Ok(Some(0))
        }
        _ => Ok(None),
    }
}
