#![allow(dead_code)] // Each emulator uses the parts of its radio path.
//! An independently written Touchlink (ZLL) target for the coordinator emulators: a colour
//! light that answers Touchlink scan requests on its channel, identifies, resets to factory
//! new on a request carrying the transaction of a scan it answered, and resets on a Signify
//! (Philips Hue) reset request naming its serial number. It hears only frames sent on its
//! channel. Everything it receives is appended to an audit file, one line per frame, so
//! tests can check what the coordinator sent and on which channel.
use anyhow::{Result, bail};
use std::{io::Write, path::PathBuf};

/// The light's IEEE address, Signify serial number, PAN and network address.
pub const IEEE: u64 = 0x0017_8801_00ab_cdef;
pub const SERIAL: u32 = 0x00a1_b2c3;
const PAN: u16 = 0x5a5a;
const EXTENDED_PAN: u64 = 0x00ab_cdef_0011_2233;
const ADDRESS: u16 = 0x4b1d;
const TOUCHLINK_PROFILE: u16 = 0xc05e;
const TOUCHLINK_CLUSTER: u16 = 0x1000;

/// Where a frame was addressed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum To {
    Broadcast,
    Ieee(u64),
}
pub struct Target {
    pub channel: u8,
    pub factory_new: bool,
    /// Never answers scans, like a light out of range.
    pub silent: bool,
    /// The transaction of the last scan request it answered.
    transaction: Option<u32>,
    audit: Option<PathBuf>,
}
impl Target {
    pub fn new(channel: u8, silent: bool, audit: Option<PathBuf>) -> Self {
        Self {
            channel,
            factory_new: false,
            silent,
            transaction: None,
            audit,
        }
    }
    /// Record one line in the audit file.
    pub fn record(&self, line: &str) -> Result<()> {
        if let Some(path) = &self.audit {
            writeln!(
                std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(path)?,
                "{line}"
            )?;
        }
        Ok(())
    }
    /// One Touchlink-cluster ZCL frame the coordinator sent on `channel`; the scan response
    /// to send back, if any. Frames the light cannot hear or that are not for it are
    /// recorded and otherwise ignored.
    pub fn receive(&mut self, channel: u8, to: To, zcl: &[u8]) -> Result<Option<Vec<u8>>> {
        if zcl.len() < 3 {
            bail!("short Touchlink frame");
        }
        let control = zcl[0];
        let manufacturer = control & 0x04 != 0;
        let (sequence, command, payload) = if manufacturer {
            if zcl.len() < 5 {
                bail!("short manufacturer-specific Touchlink frame");
            }
            (zcl[3], zcl[4], &zcl[5..])
        } else {
            (zcl[1], zcl[2], &zcl[3..])
        };
        if control & 0x03 != 1 || control & 0x08 != 0 {
            bail!("the coordinator sent a Touchlink frame that is not a client command");
        }
        let addressed = match to {
            To::Broadcast => true,
            To::Ieee(ieee) => ieee == IEEE,
        };
        let heard = channel == self.channel && addressed;
        if manufacturer {
            if u16::from_le_bytes([zcl[1], zcl[2]]) != 0x100b || command != 0 || to != To::Broadcast
            {
                bail!("unexpected manufacturer-specific Touchlink frame");
            }
            if payload.len() < 9 || payload.len() != 9 + 4 * payload[8] as usize {
                bail!("malformed Hue reset request");
            }
            let extended = u64::from_le_bytes(payload[..8].try_into()?);
            let serials: Vec<String> = payload[9..]
                .chunks(4)
                .map(|s| format!("{:06x}", u32::from_le_bytes([s[0], s[1], s[2], s[3]])))
                .collect();
            self.record(&format!(
                "hue_reset channel={channel} extended_pan=0x{extended:016x} serials={} sequence={sequence}",
                serials.join(",")
            ))?;
            if heard && serials.contains(&format!("{SERIAL:06x}")) {
                self.factory_new = true;
                self.record("factory_new by hue_reset")?;
            }
            return Ok(None);
        }
        if payload.len() < 4 {
            bail!("Touchlink command without a transaction");
        }
        let transaction = u32::from_le_bytes(payload[..4].try_into()?);
        match command {
            0x00 => {
                if payload.len() != 6 || payload[4..] != [0x04, 0x12] {
                    bail!("unexpected scan request fields");
                }
                self.record(&format!("scan channel={channel} to={to:?}"))?;
                if !heard || self.silent {
                    return Ok(None);
                }
                self.transaction = Some(transaction);
                Ok(Some(self.scan_response(sequence, transaction)))
            }
            0x06 => {
                if payload.len() != 6 {
                    bail!("unexpected identify request length");
                }
                let seconds = u16::from_le_bytes([payload[4], payload[5]]);
                let valid = heard && self.transaction == Some(transaction);
                self.record(&format!(
                    "identify channel={channel} to={to:?} seconds={seconds} accepted={valid}"
                ))?;
                Ok(None)
            }
            0x07 => {
                if payload.len() != 4 {
                    bail!("unexpected reset request length");
                }
                let valid = heard && self.transaction == Some(transaction);
                self.record(&format!(
                    "reset channel={channel} to={to:?} accepted={valid}"
                ))?;
                if valid {
                    self.factory_new = true;
                }
                Ok(None)
            }
            other => bail!("unexpected Touchlink command {other:#x}"),
        }
    }
    /// Scan response: transaction, RSSI correction, Zigbee information (router, receiver on),
    /// Touchlink information (factory-new bit, address assignment), key bitmask, response ID,
    /// network identity, one sub-device (endpoint 11, extended colour light) and no groups.
    fn scan_response(&self, sequence: u8, transaction: u32) -> Vec<u8> {
        let mut f = vec![0x19, sequence, 0x01];
        f.extend(transaction.to_le_bytes());
        f.extend([0, 0x05, 0x02 | u8::from(self.factory_new)]);
        f.extend(0x0010u16.to_le_bytes());
        f.extend(0x1234_5678u32.to_le_bytes());
        let (pan, extended, address) = if self.factory_new {
            (0xffff, 0, 0xffff)
        } else {
            (PAN, EXTENDED_PAN, ADDRESS)
        };
        f.extend(extended.to_le_bytes());
        f.extend([0, self.channel]);
        f.extend(pan.to_le_bytes());
        f.extend(address.to_le_bytes());
        f.extend([1, 0, 11]);
        f.extend(TOUCHLINK_PROFILE.to_le_bytes());
        f.extend(0x0210u16.to_le_bytes());
        f.extend([2, 0]);
        f
    }
}
/// The light's answer as a complete Inter-PAN MAC data frame to the coordinator's IEEE
/// address `coordinator` (for radios that report raw MAC frames): frame control (data,
/// acknowledgement requested, both addresses long), sequence, destination PAN 0xFFFF and
/// address, source PAN and address, the stub NWK header, the unicast Inter-PAN APS header,
/// then the ZCL frame.
pub fn mac_reply(coordinator: u64, zcl: &[u8]) -> Vec<u8> {
    let mut f = vec![0x21, 0xcc, 0x42, 0xff, 0xff];
    f.extend(coordinator.to_le_bytes());
    f.extend(PAN.to_le_bytes());
    f.extend(IEEE.to_le_bytes());
    f.extend([0x0b, 0x00, 0x03]);
    f.extend(TOUCHLINK_CLUSTER.to_le_bytes());
    f.extend(TOUCHLINK_PROFILE.to_le_bytes());
    f.extend_from_slice(zcl);
    f
}
/// The ZCL frame and destination of a raw Inter-PAN MAC frame the coordinator sent from
/// `source` on PAN `pan`; anything else is refused.
pub fn mac_request(frame: &[u8], source: u64, pan: u16) -> Result<(To, Vec<u8>)> {
    if frame.len() < 3 {
        bail!("short raw frame");
    }
    let control = u16::from_le_bytes([frame[0], frame[1]]);
    let (to, mut rest) = match control {
        0xc801 if frame.len() >= 7 && frame[3..7] == [0xff; 4] => (To::Broadcast, &frame[7..]),
        0xcc21 if frame.len() >= 13 && frame[3..5] == [0xff, 0xff] => (
            To::Ieee(u64::from_le_bytes(frame[5..13].try_into()?)),
            &frame[13..],
        ),
        _ => bail!("raw frame is not an Inter-PAN data frame ({control:#06x})"),
    };
    if rest.len() < 17
        || u16::from_le_bytes([rest[0], rest[1]]) != pan
        || u64::from_le_bytes(rest[2..10].try_into()?) != source
        || rest[10..12] != [0x0b, 0x00]
    {
        bail!("raw frame source or NWK header is not the coordinator's Inter-PAN header");
    }
    let aps = rest[12];
    let expected = if to == To::Broadcast { 0x0b } else { 0x03 };
    if aps != expected
        || u16::from_le_bytes([rest[13], rest[14]]) != TOUCHLINK_CLUSTER
        || u16::from_le_bytes([rest[15], rest[16]]) != TOUCHLINK_PROFILE
    {
        bail!("raw frame APS header is not a Touchlink Inter-PAN header");
    }
    rest = &rest[17..];
    Ok((to, rest.to_vec()))
}
