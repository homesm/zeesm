//! An independently written Green Power sink on an emulated router, for testing the
//! coordinator as a Green Power proxy (Green Power Basic 1.1.2, A.3.5.2.3, A.3.9.1). The
//! router pairs GPDs it cannot hear itself (their frames reach only the coordinator) and
//! records every Green Power cluster frame the coordinator sends it, so a test can check the
//! coordinator's GP Notifications, GP Commissioning Notifications and GP Proxy Table
//! Responses.
//!
//! Its GPDs: `SWITCH`, protected at level 2 with an individual key and paired in lightweight
//! unicast to the router; `TOGGLE`, unprotected with incremental MAC sequence numbers and
//! paired in derived groupcast; `NEWCOMER`, which commissions while the router holds the
//! coordinator in commissioning mode.
use aes::Aes128;
use anyhow::{Context, Result, bail};
use ccm::{
    AeadInPlace, Ccm, KeyInit,
    consts::{U4, U13},
};
use serde_json::{Value, json};

type Cipher = Ccm<Aes128, U4, U13>;
pub const SWITCH: u32 = 0x0170_00b2;
pub const TOGGLE: u32 = 0x0170_00c3;
pub const NEWCOMER: u32 = 0x0170_00d4;
/// A published test key (GP Basic A.1.5.4.1), not a secret.
pub const KEY: [u8; 16] = [
    0xc0, 0xc1, 0xc2, 0xc3, 0xc4, 0xc5, 0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xcb, 0xcc, 0xcd, 0xce, 0xcf,
];
/// The switch's frame counter when it is paired.
pub const PAIRED_COUNTER: u32 = 200;

/// The alias (and derived groupcast GroupID) of a SrcID, written from A.3.6.3.3.1.
pub fn alias(source: u32) -> u16 {
    let lsb = (source & 0xffff) as u16;
    let valid = |a: u16| a != 0x0000 && a < 0xfff8;
    if valid(lsb) {
        lsb
    } else if valid(lsb ^ (source >> 16) as u16) {
        lsb ^ (source >> 16) as u16
    } else if lsb == 0 {
        0x0007
    } else {
        lsb - 8
    }
}

/// A GPDF on the air: MAC sequence number and the NWK frame from the GP stub.
pub struct Gpdf {
    pub sequence: u8,
    pub frame: Vec<u8>,
}

fn nonce(source: u32, counter: u32) -> [u8; 13] {
    let mut n = [0u8; 13];
    n[..4].copy_from_slice(&source.to_le_bytes());
    n[4..8].copy_from_slice(&source.to_le_bytes());
    n[8..12].copy_from_slice(&counter.to_le_bytes());
    n[12] = 5;
    n
}
/// A level 2 frame of the switch with its MIC (individual key: SecurityKey 1), or a wrong
/// MIC.
pub fn press(counter: u32, command: u8, valid: bool) -> Gpdf {
    let mut frame = vec![0x8c, (2 << 3) | 0x20];
    frame.extend(SWITCH.to_le_bytes());
    frame.extend(counter.to_le_bytes());
    frame.push(command);
    let tag = Cipher::new(&KEY.into())
        .encrypt_in_place_detached(&nonce(SWITCH, counter).into(), &frame, &mut [])
        .unwrap();
    let mut mic: [u8; 4] = tag.into();
    if !valid {
        mic[0] ^= 0x01;
    }
    frame.extend(mic);
    Gpdf {
        sequence: counter as u8,
        frame,
    }
}
/// An unprotected frame of the toggle switch with its MAC sequence number.
pub fn toggle(sequence: u8) -> Gpdf {
    let mut frame = vec![0x0c];
    frame.extend(TOGGLE.to_le_bytes());
    frame.push(0x22);
    Gpdf { sequence, frame }
}
/// The newcomer's unprotected Commissioning GPDF: on/off switch, no key.
pub fn commissioning() -> Gpdf {
    let mut frame = vec![0x0c];
    frame.extend(NEWCOMER.to_le_bytes());
    frame.extend([0xe0, 0x02, 0x00]);
    Gpdf {
        sequence: 0x31,
        frame,
    }
}

fn server_to_client(sequence: u8, command: u8, payload: &[u8]) -> Vec<u8> {
    // Cluster-specific, server to client, default response disabled.
    let mut z = vec![0x19, sequence, command];
    z.extend_from_slice(payload);
    z
}
/// GP Pairing adding the switch in lightweight unicast to this router: level 2, individual
/// key (type 0b100), its counter and its key.
pub fn pair_switch(sink: u64, short: u16) -> Vec<u8> {
    let options: u32 = (1 << 3) | (0b11 << 5) | (2 << 9) | (0b100 << 11) | (1 << 14) | (1 << 15);
    let mut p = options.to_le_bytes()[..3].to_vec();
    p.extend(SWITCH.to_le_bytes());
    p.extend(sink.to_le_bytes());
    p.extend(short.to_le_bytes());
    p.push(0x02);
    p.extend(PAIRED_COUNTER.to_le_bytes());
    p.extend(KEY);
    server_to_client(1, 0x01, &p)
}
/// GP Pairing adding the toggle switch in derived groupcast, MAC sequence capable, radius 5.
pub fn pair_toggle() -> Vec<u8> {
    let options: u32 = (1 << 3) | (0b01 << 5) | (1 << 8) | (1 << 14) | (1 << 17);
    let mut p = options.to_le_bytes()[..3].to_vec();
    p.extend(TOGGLE.to_le_bytes());
    p.extend(alias(TOGGLE).to_le_bytes());
    p.push(0x02);
    p.extend(0u32.to_le_bytes());
    p.push(5);
    server_to_client(2, 0x01, &p)
}
/// GP Pairing in full unicast, which a Basic proxy does not support.
pub fn pair_full_unicast(sink: u64, short: u16) -> Vec<u8> {
    // AddSink; CommunicationMode 0b00 is full unicast.
    let options: u32 = 1 << 3;
    let mut p = options.to_le_bytes()[..3].to_vec();
    p.extend(NEWCOMER.to_le_bytes());
    p.extend(sink.to_le_bytes());
    p.extend(short.to_le_bytes());
    p.push(0x02);
    server_to_client(3, 0x01, &p)
}
/// GP Pairing pairing the newcomer after commissioning, which ends commissioning mode.
pub fn pair_newcomer(sink: u64, short: u16) -> Vec<u8> {
    let options: u32 = (1 << 3) | (0b11 << 5);
    let mut p = options.to_le_bytes()[..3].to_vec();
    p.extend(NEWCOMER.to_le_bytes());
    p.extend(sink.to_le_bytes());
    p.extend(short.to_le_bytes());
    p.push(0x02);
    server_to_client(4, 0x01, &p)
}
/// GP Pairing removing the switch from the network.
pub fn remove_switch() -> Vec<u8> {
    let options: u32 = (1 << 4) | (0b11 << 5);
    let mut p = options.to_le_bytes()[..3].to_vec();
    p.extend(SWITCH.to_le_bytes());
    server_to_client(5, 0x01, &p)
}
/// GP Proxy Commissioning Mode: enter for 30 s, exit on the first pairing, notifications in
/// unicast to this router.
pub fn commissioning_mode() -> Vec<u8> {
    let options = 0x01 | 0x02 | 0x04 | 0x20;
    let mut p = vec![options];
    p.extend(30u16.to_le_bytes());
    server_to_client(6, 0x02, &p)
}
/// GP Proxy Table Request for the entries from index 0.
pub fn proxy_table_request() -> Vec<u8> {
    server_to_client(7, 0x0b, &[0b01 << 3, 0])
}

/// How a frame reached the sink's Green Power endpoint: NWK source address, sequence number
/// and radius, APS counter, and the APS group of a groupcast.
pub struct Received {
    pub source: u16,
    pub sequence: u8,
    pub radius: u8,
    pub counter: u8,
    pub group: Option<u16>,
}
/// What the coordinator sent this router on the Green Power endpoint, as a JSON audit line;
/// `None` for the commands sinks send proxies (server to client), which this sink ignores.
pub fn record(zcl: &[u8], received: &Received) -> Result<Option<Value>> {
    if zcl.len() < 3 {
        bail!("short Green Power frame");
    }
    let (control, command, p) = (zcl[0], zcl[2], &zcl[3..]);
    if control & 0x08 != 0 {
        return Ok(None);
    }
    let base = json!({"nwk_source":received.source,"nwk_sequence":received.sequence,
        "radius":received.radius,"aps_counter":received.counter,"group":received.group});
    let merge = |extra: Value| {
        let mut v = base.clone();
        v.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        v
    };
    // General commands: a Default Response.
    if control & 0x03 == 0 {
        if command == 0x0b && p.len() == 2 {
            return Ok(Some(merge(json!({"default_response":p[0],"status":p[1]}))));
        }
        bail!("unexpected general command {command:#04x}");
    }
    match command {
        0x00 | 0x04 => {
            let commissioning = command == 0x04;
            if p.len() < 12 {
                bail!("short notification");
            }
            let options = u16::from_le_bytes([p[0], p[1]]);
            let gpd = u32::from_le_bytes(p[2..6].try_into()?);
            let gpd_counter = u32::from_le_bytes(p[6..10].try_into()?);
            let gpd_command = p[10];
            let length = p[11];
            let mut at = 12;
            let payload = if length == 0xff {
                vec![]
            } else {
                let end = at + usize::from(length);
                let payload = p.get(at..end).context("truncated payload")?.to_vec();
                at = end;
                payload
            };
            let info = if commissioning {
                options & 1 << 11 != 0
            } else {
                options & 1 << 14 != 0
            };
            let (proxy, link) = if info {
                let proxy = u16::from_le_bytes(p.get(at..at + 2).context("no proxy")?.try_into()?);
                let link = *p.get(at + 2).context("no link")?;
                at += 3;
                (Some(proxy), Some(link))
            } else {
                (None, None)
            };
            let failed = commissioning && options & 1 << 9 != 0;
            let mic = if failed {
                Some(u32::from_le_bytes(
                    p.get(at..at + 4).context("no MIC")?.try_into()?,
                ))
            } else {
                None
            };
            Ok(Some(merge(json!({
                "notification": if commissioning { "commissioning" } else { "data" },
                "options": options, "gpd": gpd, "gpd_counter": gpd_counter,
                "gpd_command": gpd_command, "payload": payload, "proxy": proxy, "link": link,
                "security_failed": failed, "mic": mic,
            }))))
        }
        0x0b => {
            if p.len() < 4 {
                bail!("short proxy table response");
            }
            let entries = &p[4..];
            // The first entry: options, then the GPD's SrcID.
            let first = (p[3] > 0 && entries.len() >= 6)
                .then(|| u32::from_le_bytes([entries[2], entries[3], entries[4], entries[5]]));
            Ok(Some(merge(
                json!({"proxy_table":p[0],"total":p[1],"start":p[2],"count":p[3],
                "first_gpd":first,"entry_bytes":entries.len()}),
            )))
        }
        other => bail!("unexpected Green Power command {other:#04x}"),
    }
}
/// Append one audit line.
pub fn append(path: &std::path::Path, line: &Value) -> Result<()> {
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    writeln!(file, "{line}")?;
    Ok(())
}
