//! An independently written Green Power switch for the coordinator emulators: a SrcID GPD in
//! the EnOcean PTM 215Z range that commissions with its key protected by the default TC-LK
//! and then sends level 2 (MIC) presses, heard by the coordinator itself and through a proxy
//! at 0x1234, including duplicates, a wrong MIC and replays the sink must drop.
//!
//! Commissioning starts when the sink opens commissioning (GP Proxy Commissioning Mode,
//! enter). Once the sink's GP Pairing arrived, the first exit sends the first presses and
//! each later exit one more press and a replay of the previous one, so presses never race
//! the application's handling of the new device. Every GP frame the sink broadcasts is
//! recorded.
#![allow(dead_code)] // Each emulator uses the parts of its delivery path.
use aes::Aes128;
use anyhow::{Result, bail};
use ccm::{
    AeadInPlace, Ccm, KeyInit,
    consts::{U4, U13},
};
use serde_json::{Value, json};

type Cipher = Ccm<Aes128, U4, U13>;
pub const SOURCE: u32 = 0x0170_00a1;
/// A published test key (GP Basic A.1.5.4.1), not a secret.
pub const KEY: [u8; 16] = [
    0xc0, 0xc1, 0xc2, 0xc3, 0xc4, 0xc5, 0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xcb, 0xcc, 0xcd, 0xce, 0xcf,
];
pub const PROXY: u16 = 0x1234;
const COMMISSIONING_COUNTER: u32 = 100;

/// A GPDF as the coordinator's own radio would report it.
pub struct Direct {
    pub level: u8,
    pub key_type: u8,
    /// Security frame counter, or the MAC sequence at level 0.
    pub counter: u32,
    pub command: u8,
    pub payload: Vec<u8>,
    pub mic: u32,
}
pub enum Delivery {
    Direct(Direct),
    /// A ZCL frame a proxy sends to the coordinator's Green Power endpoint.
    Tunneled(Vec<u8>),
}
#[derive(Default)]
pub struct Fixture {
    paired: bool,
    /// The last press counter sent.
    counter: u32,
}

fn nonce(source: u32, counter: u32) -> [u8; 13] {
    let mut n = [0u8; 13];
    n[..4].copy_from_slice(&source.to_le_bytes());
    n[4..8].copy_from_slice(&source.to_le_bytes());
    n[8..12].copy_from_slice(&counter.to_le_bytes());
    n[12] = 5;
    n
}
/// The commissioning payload: on/off switch (DeviceID 2), incremental MAC sequence, fixed,
/// extended options: level 2, individual key (type 4) present and protected, outgoing
/// counter present.
fn commissioning() -> Vec<u8> {
    let cipher = Cipher::new(&LINK.into());
    let mut key = KEY;
    let mic = cipher
        .encrypt_in_place_detached(
            &nonce(SOURCE, SOURCE).into(),
            &SOURCE.to_le_bytes(),
            &mut key,
        )
        .unwrap();
    let mut p = vec![
        0x02,
        0x80 | 0x40 | 0x01,
        0x02 | (4 << 2) | 0x20 | 0x40 | 0x80,
    ];
    p.extend(key);
    p.extend(mic);
    p.extend(COMMISSIONING_COUNTER.to_le_bytes());
    p
}
const LINK: [u8; 16] = *b"ZigBeeAlliance09";
/// A level 2 data frame with its MIC over the header (individual key: SecurityKey 1).
fn press(counter: u32, command: u8) -> Direct {
    let mut aad = vec![0x8c, (2 << 3) | 0x20];
    aad.extend(SOURCE.to_le_bytes());
    aad.extend(counter.to_le_bytes());
    aad.push(command);
    let tag = Cipher::new(&KEY.into())
        .encrypt_in_place_detached(&nonce(SOURCE, counter).into(), &aad, &mut [])
        .unwrap();
    Direct {
        level: 2,
        key_type: 4,
        counter,
        command,
        payload: vec![],
        mic: u32::from_le_bytes(tag.into()),
    }
}
/// The frame as the switch sends it over the air (A.1.4.1): NWK frame control (protocol
/// version 3, extended control when protected), extended control (level, individual key),
/// SrcID, counter, command and payload, MIC.
pub fn gpdf(direct: &Direct) -> Vec<u8> {
    let mut out = if direct.level == 0 {
        vec![0x0c]
    } else {
        let key = if matches!(direct.key_type, 4 | 7) {
            0x20
        } else {
            0
        };
        vec![0x8c, (direct.level << 3) | key]
    };
    out.extend(SOURCE.to_le_bytes());
    if direct.level >= 2 {
        out.extend(direct.counter.to_le_bytes());
    }
    out.push(direct.command);
    out.extend(&direct.payload);
    if direct.level >= 2 {
        out.extend(direct.mic.to_le_bytes());
    }
    out
}
/// What a coordinator's own proxy (Z-Stack firmware) forwards to the sink endpoint for a
/// frame it heard: a notification for an unprotected frame or a level 2 frame whose MIC
/// it checked, nothing for a wrong MIC. Like a naive proxy it forwards replays, which the
/// sink must refuse.
pub fn own_proxy(direct: &Direct, sequence: u8) -> Option<Vec<u8>> {
    let valid = direct.level == 0
        || (direct.payload.is_empty() && press(direct.counter, direct.command).mic == direct.mic);
    valid.then(|| notification(direct, sequence, 0x0000))
}
/// GP Notification (A.3.3.4.1) of a checked level 2 frame from a proxy, or a GP
/// Commissioning Notification (A.3.3.4.3) of an unprotected one.
fn notification(direct: &Direct, sequence: u8, proxy: u16) -> Vec<u8> {
    let commissioning = direct.level == 0;
    let options: u16 = if commissioning {
        0x800
    } else {
        (u16::from(direct.level) << 6) | (u16::from(direct.key_type) << 8) | 0x4000
    };
    let mut z = vec![0x11, sequence, if commissioning { 0x04 } else { 0x00 }];
    z.extend(options.to_le_bytes());
    z.extend(SOURCE.to_le_bytes());
    z.extend(direct.counter.to_le_bytes());
    z.push(direct.command);
    z.push(direct.payload.len() as u8);
    z.extend(&direct.payload);
    z.extend(proxy.to_le_bytes());
    // Link: RSSI -64 dBm ((−64 + 110) / 2 = 23), good link quality (0b10).
    z.push(23 | 0x80);
    z
}
fn audit(path: Option<&std::path::Path>, value: Value) -> Result<()> {
    if let Some(path) = path {
        use std::io::Write;
        writeln!(
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)?,
            "{value}"
        )?;
    }
    Ok(())
}
impl Fixture {
    /// The GPD's answer to a Green Power cluster frame the sink broadcast.
    pub fn broadcast(
        &mut self,
        zcl: &[u8],
        path: Option<&std::path::Path>,
    ) -> Result<Vec<Delivery>> {
        // Cluster-specific, server to client, default response disabled.
        if zcl.len() < 4 || zcl[0] != 0x19 {
            bail!("invalid Green Power broadcast frame");
        }
        let (command, p) = (zcl[2], &zcl[3..]);
        match command {
            // GP Proxy Commissioning Mode.
            0x02 => {
                let enter = p[0] & 1 == 1;
                audit(
                    path,
                    json!({"commissioning_mode":enter,"options":p[0],
                    "window":(p.len() >= 3).then(|| u16::from_le_bytes([p[1], p[2]]))}),
                )?;
                if enter {
                    let frame = Direct {
                        level: 0,
                        key_type: 0,
                        counter: 7,
                        command: 0xe0,
                        payload: commissioning(),
                        mic: 0,
                    };
                    let tunneled = notification(&frame, 1, PROXY);
                    return Ok(vec![Delivery::Direct(frame), Delivery::Tunneled(tunneled)]);
                }
                if !self.paired {
                    return Ok(vec![]);
                }
                // First presses: the proxy tunnels the first one, which the coordinator
                // also hears; then a wrong MIC and a replay of the first press.
                if self.counter == 0 {
                    audit(path, json!({"presses":"first"}))?;
                    self.counter = 104;
                    let first = press(101, 16);
                    let mut wrong = press(103, 17);
                    wrong.mic ^= 1;
                    return Ok(vec![
                        Delivery::Tunneled(notification(&first, 2, PROXY)),
                        Delivery::Direct(first),
                        Delivery::Tunneled(notification(&press(102, 20), 3, PROXY)),
                        Delivery::Direct(wrong),
                        Delivery::Direct(press(101, 16)),
                        Delivery::Direct(press(104, 34)),
                    ]);
                }
                // One more press, then a replay of the previous one.
                audit(path, json!({"presses":self.counter + 1}))?;
                let previous = self.counter;
                self.counter += 1;
                let command = if self.counter % 2 == 1 { 18 } else { 19 };
                Ok(vec![
                    Delivery::Direct(press(self.counter, command)),
                    Delivery::Direct(press(previous, if previous % 2 == 1 { 18 } else { 34 })),
                ])
            }
            // GP Pairing.
            0x01 => {
                let options = u32::from_le_bytes([p[0], p[1], p[2], 0]);
                let source = u32::from_le_bytes(p[3..7].try_into()?);
                if source != SOURCE {
                    bail!("pairing for an unknown GPD");
                }
                if options & 0x10 != 0 {
                    self.paired = false;
                    audit(path, json!({"pairing":"remove","length":p.len()}))?;
                    return Ok(vec![]);
                }
                let mode = (options >> 5) & 3;
                let mut q = &p[7..];
                let sink = (mode == 0 || mode == 3).then(|| {
                    let s = (
                        u64::from_le_bytes(q[..8].try_into().unwrap()),
                        u16::from_le_bytes([q[8], q[9]]),
                    );
                    q = &q[10..];
                    s
                });
                let device = q[0];
                q = &q[1..];
                let counter = (options & 0x4000 != 0).then(|| {
                    let c = u32::from_le_bytes(q[..4].try_into().unwrap());
                    q = &q[4..];
                    c
                });
                let key = (options & 0x8000 != 0).then(|| q[..16].to_vec());
                audit(
                    path,
                    json!({"pairing":"add","mode":mode,"sink_short":sink.map(|s| s.1),
                    "device_id":device,"level":(options >> 9) & 3,"key_type":(options >> 11) & 7,
                    "counter":counter,"key_matches":key.as_deref() == Some(&KEY[..])}),
                )?;
                self.paired = true;
                Ok(vec![])
            }
            _ => {
                audit(path, json!({"command":command}))?;
                Ok(vec![])
            }
        }
    }
}
